package main

import (
	"context"
	"fmt"
	"net/http"
	"net/http/httptest"
	"slices"
	"sync"
	"testing"

	extsdk "github.com/clintjedwards/gofer/sdk/go/extensions"
)

func TestRunSupersedeKey(t *testing.T) {
	pullRequest := map[string]string{
		"GOFER_EXTENSION_GITHUB_SUBSCRIPTION":       "ci",
		"GOFER_EXTENSION_GITHUB_REPOSITORY":         "clintjedwards/gofer",
		"GOFER_EXTENSION_GITHUB_EVENT":              "pull_request",
		"GOFER_EXTENSION_GITHUB_PULLREQUEST_NUMBER": "12",
		"GOFER_EXTENSION_GITHUB_BRANCH":             "my-feature",
	}

	key, ok := runSupersedeKey(pullRequest)
	if !ok || key.target != "12" {
		t.Errorf("expected a pull request to be keyed by its number, got %+v (ok: %v)", key, ok)
	}

	push := map[string]string{
		"GOFER_EXTENSION_GITHUB_SUBSCRIPTION": "ci",
		"GOFER_EXTENSION_GITHUB_REPOSITORY":   "clintjedwards/gofer",
		"GOFER_EXTENSION_GITHUB_EVENT":        "push",
		"GOFER_EXTENSION_GITHUB_BRANCH":       "my-feature",
	}

	// A pull request and a push to its branch are different subscriptions' business, so they don't replace each other.
	if pushKey, ok := runSupersedeKey(push); !ok || pushKey == key {
		t.Errorf("expected a push to have its own key, got %+v (ok: %v)", pushKey, ok)
	}

	noKey := map[string]map[string]string{
		"a push to a tag": {
			"GOFER_EXTENSION_GITHUB_SUBSCRIPTION": "ci",
			"GOFER_EXTENSION_GITHUB_REPOSITORY":   "clintjedwards/gofer",
			"GOFER_EXTENSION_GITHUB_EVENT":        "push",
			"GOFER_EXTENSION_GITHUB_BRANCH":       "",
		},
		"a release": {
			"GOFER_EXTENSION_GITHUB_SUBSCRIPTION": "ci",
			"GOFER_EXTENSION_GITHUB_REPOSITORY":   "clintjedwards/gofer",
			"GOFER_EXTENSION_GITHUB_EVENT":        "release",
		},
		"a run from before the subscription was recorded": {
			"GOFER_EXTENSION_GITHUB_REPOSITORY":         "clintjedwards/gofer",
			"GOFER_EXTENSION_GITHUB_EVENT":              "pull_request",
			"GOFER_EXTENSION_GITHUB_PULLREQUEST_NUMBER": "12",
		},
	}

	for name, variables := range noKey {
		if key, ok := runSupersedeKey(variables); ok {
			t.Errorf("expected %s to have no key, got %+v", name, key)
		}
	}
}

func TestCancelsSuperseded(t *testing.T) {
	yes, no := true, false

	tests := []struct {
		setting *bool
		event   string
		want    bool
	}{
		{nil, "pull_request", true},
		{nil, "push", false},
		{&yes, "push", true},
		{&no, "pull_request", false},
	}

	for _, tt := range tests {
		sub := pipelineSubscription{cancelSuperseded: tt.setting}
		if got := sub.cancelsSuperseded(tt.event); got != tt.want {
			t.Errorf("setting %v, event %s: expected %v, got %v", tt.setting, tt.event, tt.want, got)
		}
	}
}

func TestSubscribeCancelSuperseded(t *testing.T) {
	subscribe := func(value string) (*extension, *extsdk.HttpError) {
		e := &extension{subscriptions: map[string][]pipelineSubscription{}}
		request := subscriptionRequest("ci", "push")
		request.PipelineSubscriptionParams[ParameterCancelSuperseded] = value
		return e, e.Subscribe(context.Background(), request)
	}

	e, err := subscribe("true")
	if err != nil {
		t.Fatal(err.Message)
	}
	if sub := e.subscriptions["clintjedwards/gofer"][0]; !sub.cancelsSuperseded("push") {
		t.Error("expected the setting to turn cancelling on for pushes")
	}

	if _, err := subscribe("sometimes"); err == nil {
		t.Error("expected a value that isn't true or false to be rejected")
	}
}

func TestCancelSupersededRuns(t *testing.T) {
	runVariables := func(subscription, number string) string {
		return fmt.Sprintf(`[
			{"key":"GOFER_EXTENSION_GITHUB_SUBSCRIPTION","value":%q,"source":"run_options"},
			{"key":"GOFER_EXTENSION_GITHUB_REPOSITORY","value":"clintjedwards/gofer","source":"run_options"},
			{"key":"GOFER_EXTENSION_GITHUB_EVENT","value":"pull_request","source":"run_options"},
			{"key":"GOFER_EXTENSION_GITHUB_PULLREQUEST_NUMBER","value":%q,"source":"run_options"}]`,
			subscription, number)
	}

	// Only run 7 should be cancelled: 9 is newer than the new run, 8 already finished, 6 is another pull request, and
	// 5 came from another subscription.
	runs := fmt.Sprintf(`{"runs":[
		{"run_id":9,"state":"running","variables":%s},
		{"run_id":8,"state":"complete","variables":%s},
		{"run_id":7,"state":"running","variables":%s},
		{"run_id":6,"state":"running","variables":%s},
		{"run_id":5,"state":"pending","variables":%s}]}`,
		runVariables("ci", "12"), runVariables("ci", "12"), runVariables("ci", "12"), runVariables("ci", "13"),
		runVariables("lint", "12"))

	var mu sync.Mutex
	cancelled := []string{}

	store := &fakeObjectStore{}
	store.put(t, trackedCheck{Namespace: "default", Pipeline: "simple", Subscription: "ci", RunID: 7})

	gofer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if store.serve(w, r) {
			return
		}

		switch {
		case r.Method == http.MethodGet && r.URL.Path == "/api/namespaces/default/pipelines/simple/runs":
			if r.URL.Query().Get("reverse") != "true" {
				t.Errorf("expected the newest runs first, got query %q", r.URL.RawQuery)
			}
			fmt.Fprint(w, runs)
		case r.Method == http.MethodDelete:
			mu.Lock()
			cancelled = append(cancelled, r.URL.Path)
			mu.Unlock()
			w.WriteHeader(http.StatusNoContent)
		default:
			t.Errorf("unexpected Gofer request %s %s", r.Method, r.URL.Path)
			w.WriteHeader(http.StatusNotFound)
		}
	}))
	defer gofer.Close()

	e := &extension{}
	e.config.GoferHost = gofer.URL
	e.config.ID = "github"

	sub := testSub
	sub.reportChecks = true

	e.cancelSupersededRuns(sub, 8, map[string]string{
		"GOFER_EXTENSION_GITHUB_SUBSCRIPTION":       "ci",
		"GOFER_EXTENSION_GITHUB_REPOSITORY":         "clintjedwards/gofer",
		"GOFER_EXTENSION_GITHUB_EVENT":              "pull_request",
		"GOFER_EXTENSION_GITHUB_PULLREQUEST_NUMBER": "12",
	})

	if !slices.Equal(cancelled, []string{"/api/namespaces/default/pipelines/simple/runs/7"}) {
		t.Errorf("expected only run 7 to be cancelled, got %v", cancelled)
	}

	// Kept with the check rather than in memory, so it's still known if the extension restarts before run 7 ends.
	check, exists, err := e.loadTrackedCheck("default", "simple", 7)
	if err != nil || !exists || check.SupersededBy != 8 {
		t.Errorf("expected run 7's check to know run 8 replaced it, got %+v (exists: %v, err: %v)", check, exists, err)
	}
}
