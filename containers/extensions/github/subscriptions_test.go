package main

import (
	"context"
	"fmt"
	"net/http"
	"net/http/httptest"
	"net/url"
	"strings"
	"sync"
	"testing"

	extsdk "github.com/clintjedwards/gofer/sdk/go/extensions"
	"github.com/google/go-cmp/cmp"
	"github.com/google/go-github/v58/github"
)

func subscriptionRequest(id, events string) extsdk.SubscriptionRequest {
	return extsdk.SubscriptionRequest{
		NamespaceId:            "default",
		PipelineId:             "simple",
		PipelineSubscriptionId: id,
		PipelineSubscriptionParams: map[string]string{
			ParameterEvents:     events,
			ParameterRepository: "clintjedwards/gofer",
		},
	}
}

func TestParseSubscription(t *testing.T) {
	request := subscriptionRequest("ci", " push , pull_request ")
	request.PipelineSubscriptionParams[ParameterBranches] = "main,release/*"
	request.PipelineSubscriptionParams[ParameterReportChecks] = "false"

	sub, err := parseSubscription(request)
	if err != nil {
		t.Fatal(err)
	}

	if _, push := sub.events["push"]; !push || len(sub.events) != 2 {
		t.Errorf("expected push and pull_request, got %v", sub.events)
	}
	if diff := cmp.Diff([]string{"main", "release/*"}, sub.branches); diff != "" {
		t.Errorf("mismatch (-want +got):\n%s", diff)
	}
	if diff := cmp.Diff(map[string]struct{}{"opened": {}, "synchronize": {}, "reopened": {}},
		sub.pullRequestActions); diff != "" {
		t.Errorf("expected the default pull request actions (-want +got):\n%s", diff)
	}
	if sub.reportChecks {
		t.Error("expected report_checks=false to turn checks off")
	}

	rejected := map[string]map[string]string{
		"no events":                                  {ParameterEvents: ""},
		"an event it can't start":                    {ParameterEvents: "issues"},
		"the old event name":                         {ParameterEvents: "pull_request_with_check"},
		"an unknown setting":                         {"branch": "main"},
		"the old event setting":                      {"event_filter": "push"},
		"a misspelled action":                        {ParameterPullRequestActions: "openned"},
		"actions for an event it isn't listening to": {ParameterReleaseActions: "published"},
		"a bad pattern":                              {ParameterPaths: "src/[a"},
		"a repository with no owner":                 {ParameterRepository: "gofer"},
		"a bad boolean":                              {ParameterReportChecks: "sometimes"},
	}

	for name, settings := range rejected {
		request := subscriptionRequest("ci", "push,pull_request")
		for key, value := range settings {
			request.PipelineSubscriptionParams[key] = value
		}

		if _, err := parseSubscription(request); err == nil {
			t.Errorf("expected %s to be rejected", name)
		}
	}
}

func TestPatternsMatch(t *testing.T) {
	tests := []struct {
		patterns string
		name     string
		want     bool
	}{
		{"main", "main", true},
		{"main", "mainline", false},
		{"release/*", "release/1.0", true},
		{"release/*", "release/1.0/hotfix", false},
		{"src/**", "src/api/main.go", true},
		{"**/*.md", "docs/README.md", true},
		{"**/*.md", "README.md", true},
		{"docs/**,!docs/drafts/**", "docs/guide.md", true},
		{"docs/**,!docs/drafts/**", "docs/drafts/new.md", false},
		{"!docs/**", "src/main.go", true},
		{"!docs/**", "docs/guide.md", false},
		{"!docs/**,docs/important.md", "docs/important.md", true},
	}

	for _, tt := range tests {
		if got := patternsMatch(splitList(tt.patterns), tt.name); got != tt.want {
			t.Errorf("%q against %q: expected %v, got %v", tt.patterns, tt.name, tt.want, got)
		}
	}
}

func TestSubscriptionMatches(t *testing.T) {
	subscribe := func(settings map[string]string) pipelineSubscription {
		request := subscriptionRequest("ci", "push,pull_request,release")
		for key, value := range settings {
			request.PipelineSubscriptionParams[key] = value
		}

		sub, err := parseSubscription(request)
		if err != nil {
			t.Fatal(err)
		}
		return sub
	}

	everything := subscribe(nil)
	branchesOnly := subscribe(map[string]string{ParameterBranches: "main"})
	tagsOnly := subscribe(map[string]string{ParameterTags: "v*"})

	push := &webhookEvent{kind: "push", repository: "clintjedwards/gofer", branch: "main"}
	pushToFeature := &webhookEvent{kind: "push", repository: "clintjedwards/gofer", branch: "my-feature"}
	tagPush := &webhookEvent{kind: "push", repository: "clintjedwards/gofer", tag: "v1.0.0"}
	pullRequestIntoMain := &webhookEvent{kind: "pull_request", action: "opened", repository: "clintjedwards/gofer",
		branch: "main"}
	labeled := &webhookEvent{kind: "pull_request", action: "labeled", repository: "clintjedwards/gofer",
		branch: "main"}
	published := &webhookEvent{kind: "release", action: "published", repository: "clintjedwards/gofer"}
	otherRepo := &webhookEvent{kind: "push", repository: "someone/else", branch: "main"}
	differentCase := &webhookEvent{kind: "push", repository: "ClintJEdwards/Gofer", branch: "main"}

	tests := []struct {
		name  string
		sub   pipelineSubscription
		event *webhookEvent
		want  bool
	}{
		{"every push", everything, pushToFeature, true},
		{"tag push with no filters", everything, tagPush, true},
		{"default pull request action", everything, pullRequestIntoMain, true},
		{"pull request action not listed", everything, labeled, false},
		{"default release action", everything, published, true},
		{"another repository", everything, otherRepo, false},
		{"repository names ignore case", everything, differentCase, true},
		{"push to a listed branch", branchesOnly, push, true},
		{"push to another branch", branchesOnly, pushToFeature, false},
		{"tag push when only branches are listed", branchesOnly, tagPush, false},
		{"pull request into a listed branch", branchesOnly, pullRequestIntoMain, true},
		{"releases ignore branches", branchesOnly, published, true},
		{"listed tag", tagsOnly, tagPush, true},
		{"branch push when only tags are listed", tagsOnly, push, false},
	}

	for _, tt := range tests {
		if got := tt.sub.matches(tt.event); got != tt.want {
			t.Errorf("%s: expected %v, got %v", tt.name, tt.want, got)
		}
	}
}

func TestFilterByPaths(t *testing.T) {
	withPaths := pipelineSubscription{extensionLabel: "docs", paths: []string{"docs/**"}}
	withoutPaths := pipelineSubscription{extensionLabel: "all"}

	labels := func(subs []pipelineSubscription) []string {
		ids := []string{}
		for _, sub := range subs {
			ids = append(ids, sub.extensionLabel)
		}
		return ids
	}

	e := &extension{}
	subs := []pipelineSubscription{withPaths, withoutPaths}

	push := &webhookEvent{kind: "push", changed: &changedFiles{files: []string{"src/main.go"}, complete: true}}
	if diff := cmp.Diff([]string{"all"}, labels(e.filterByPaths(subs, push))); diff != "" {
		t.Errorf("expected a push outside docs to skip the docs subscription (-want +got):\n%s", diff)
	}

	// The payload doesn't list every change, so the run can't be ruled out.
	incomplete := &webhookEvent{kind: "push", changed: &changedFiles{files: []string{}, complete: false}}
	if diff := cmp.Diff([]string{"docs", "all"}, labels(e.filterByPaths(subs, incomplete))); diff != "" {
		t.Errorf("expected an incomplete push to run everything (-want +got):\n%s", diff)
	}

	// Pull requests list their files from Github, once however many subscriptions need them.
	calls := 0
	var mu sync.Mutex
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		mu.Lock()
		calls++
		mu.Unlock()

		if !strings.HasSuffix(r.URL.Path, "/repos/clintjedwards/gofer/pulls/12/files") {
			t.Errorf("unexpected Github request %s", r.URL.Path)
		}

		if r.URL.Query().Get("page") == "2" {
			fmt.Fprint(w, `[{"filename":"README.md"}]`)
			return
		}

		// A rename counts under its old name too, so moving a file out of docs still counts as changing docs.
		w.Header().Set("Link", fmt.Sprintf(`<%s%s?page=2>; rel="next"`, "http://"+r.Host, r.URL.Path))
		fmt.Fprint(w, `[{"filename":"guide.md","previous_filename":"docs/guide.md"}]`)
	}))
	defer server.Close()

	client := github.NewClient(nil)
	client.BaseURL, _ = url.Parse(server.URL + "/")
	e.clients = map[int64]*github.Client{1: client}

	pullRequest := &webhookEvent{
		kind:              "pull_request",
		pullRequestNumber: 12,
		target:            checkTarget{installationID: 1, owner: "clintjedwards", repo: "gofer"},
	}

	twoWithPaths := []pipelineSubscription{withPaths, withPaths, withoutPaths}
	got := labels(e.filterByPaths(twoWithPaths, pullRequest))
	if diff := cmp.Diff([]string{"docs", "docs", "all"}, got); diff != "" {
		t.Errorf("mismatch (-want +got):\n%s", diff)
	}

	if calls != 2 {
		t.Errorf("expected the files to be listed once, across two pages; got %d calls", calls)
	}
	if diff := cmp.Diff([]string{"guide.md", "docs/guide.md", "README.md"}, pullRequest.changed.files); diff != "" {
		t.Errorf("mismatch (-want +got):\n%s", diff)
	}
}

func TestSubscribeAndUnsubscribe(t *testing.T) {
	e := &extension{subscriptions: map[string][]pipelineSubscription{}}

	for _, request := range []extsdk.SubscriptionRequest{
		subscriptionRequest("ci", "push"),
		subscriptionRequest("ci", "push"),
		subscriptionRequest("lint", "push"),
	} {
		if err := e.Subscribe(context.Background(), request); err != nil {
			t.Fatal(err.Message)
		}
	}

	push := &webhookEvent{kind: "push", repository: "clintjedwards/gofer", branch: "main"}
	labels := func() []string {
		ids := []string{}
		for _, sub := range e.matchSubscriptions(push) {
			ids = append(ids, sub.extensionLabel)
		}
		return ids
	}

	// Subscribing to "ci" a second time replaces it rather than starting two runs per push.
	if diff := cmp.Diff([]string{"ci", "lint"}, labels()); diff != "" {
		t.Errorf("mismatch (-want +got):\n%s", diff)
	}

	unsubscribe := extsdk.UnsubscriptionRequest{
		NamespaceId: "default", PipelineId: "simple", PipelineSubscriptionId: "ci",
	}
	if err := e.Unsubscribe(context.Background(), unsubscribe); err != nil {
		t.Fatal(err.Message)
	}
	if diff := cmp.Diff([]string{"lint"}, labels()); diff != "" {
		t.Errorf("mismatch after unsubscribing (-want +got):\n%s", diff)
	}

	// Unsubscribing something the extension doesn't have isn't an error.
	if err := e.Unsubscribe(context.Background(), unsubscribe); err != nil {
		t.Errorf("expected unsubscribing twice to succeed, got %s", err.Message)
	}

	unsubscribe.PipelineSubscriptionId = "lint"
	_ = e.Unsubscribe(context.Background(), unsubscribe)
	if len(e.subscriptions) != 0 {
		t.Errorf("expected nothing left once every subscription is gone, got %v", e.subscriptions)
	}
}

// Webhooks are handled while Gofer adds and removes subscriptions. Run with -race to catch unlocked access.
func TestSubscriptionsConcurrently(t *testing.T) {
	e := &extension{subscriptions: map[string][]pipelineSubscription{}}
	push := &webhookEvent{kind: "push", repository: "clintjedwards/gofer", branch: "main"}

	var wg sync.WaitGroup
	for i := range 20 {
		id := fmt.Sprintf("sub-%d", i)

		wg.Go(func() {
			_ = e.Subscribe(context.Background(), subscriptionRequest(id, "push"))
			_ = e.Unsubscribe(context.Background(), extsdk.UnsubscriptionRequest{
				NamespaceId: "default", PipelineId: "simple", PipelineSubscriptionId: id,
			})
		})
		wg.Go(func() {
			for _, sub := range e.matchSubscriptions(push) {
				_ = sub.extensionLabel
			}
			repo := &github.Repository{FullName: github.String("clintjedwards/gofer")}
			check := &github.CheckRun{
				App:        &github.App{},
				Name:       github.String(id),
				ExternalID: github.String("default/simple/1"),
			}
			_, _, _ = e.checkSubscription(repo, check)
			_ = e.Debug(context.Background())
		})
	}
	wg.Wait()
}
