package main

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"net/url"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/coder/websocket"
	"github.com/google/go-cmp/cmp"
	"github.com/google/go-github/v58/github"
)

var testSub = pipelineSubscription{namespace: "default", pipeline: "simple", extensionLabel: "ci"}

func TestBuildCheckUpdate(t *testing.T) {
	exitCode := uint8(2)

	tasks := []goferTaskExecution{
		{TaskID: "build", State: "complete", Status: "successful", Started: 1000, Ended: 63000},
		{TaskID: "lint", State: "running", Status: "unknown", Started: 2000},
		{TaskID: "test", State: "waiting", Status: "unknown"},
	}

	failedTasks := []goferTaskExecution{
		{TaskID: "build", State: "complete", Status: "successful", Started: 1000, Ended: 63000},
		{TaskID: "lint", State: "complete", Status: "failed", Started: 2000, Ended: 3000, ExitCode: &exitCode},
		{TaskID: "test", State: "complete", Status: "skipped"},
	}

	tests := []struct {
		name           string
		run            goferRun
		tasks          []goferTaskExecution
		wantStatus     string
		wantConclusion string
		wantTitle      string
	}{
		{
			name:       "Queued",
			run:        goferRun{State: "pending"},
			wantStatus: "queued",
			wantTitle:  "Run #7 is queued",
		},
		{
			name:       "Running",
			run:        goferRun{State: "running"},
			tasks:      tasks,
			wantStatus: "in_progress",
			wantTitle:  "Run #7 is running: 1 of 3 tasks done",
		},
		{
			name:           "Passed",
			run:            goferRun{State: "complete", Status: "successful", Started: 1000, Ended: 185000},
			wantStatus:     "completed",
			wantConclusion: "success",
			wantTitle:      "Run #7 passed in 3m 4s",
		},
		{
			name:           "Failed",
			run:            goferRun{State: "complete", Status: "failed"},
			tasks:          failedTasks,
			wantStatus:     "completed",
			wantConclusion: "failure",
			wantTitle:      "Run #7 failed: lint",
		},
		{
			// Github would count a skipped check as passing.
			name:           "Skipped",
			run:            goferRun{State: "complete", Status: "skipped"},
			wantStatus:     "completed",
			wantConclusion: "cancelled",
			wantTitle:      "Run #7 was skipped",
		},
	}

	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			got := buildCheckUpdate(testSub, 7, tt.run, tt.tasks)

			if got.status != tt.wantStatus || got.conclusion != tt.wantConclusion || got.title != tt.wantTitle {
				t.Errorf("got status %q, conclusion %q, title %q; want %q, %q, %q", got.status, got.conclusion,
					got.title, tt.wantStatus, tt.wantConclusion, tt.wantTitle)
			}
		})
	}
}

func TestCheckSummary(t *testing.T) {
	exitCode := uint8(2)
	tasks := []goferTaskExecution{
		{TaskID: "build", State: "complete", Status: "successful", Started: 1000, Ended: 63000},
		{TaskID: "lint", State: "complete", Status: "failed", Started: 2000, Ended: 3000, ExitCode: &exitCode},
		{TaskID: "test", State: "running", Status: "unknown", Started: 2000},
	}

	got := checkSummary(testSub, 7, goferRun{State: "complete", Status: "failed"}, tasks)
	want := "Run #7 of pipeline `simple` in namespace `default`, started by subscription `ci`.\n\n" +
		"| Task | Status | Time |\n| --- | --- | --- |\n" +
		"| `build` | ✅ Passed | 1m 2s |\n" +
		"| `lint` | ❌ Failed (exit code 2) | 1s |\n" +
		"| `test` | 🔄 Running |  |\n\n" +
		"More details: `gofer run debug simple 7 --namespace default`\n"

	if diff := cmp.Diff(want, got); diff != "" {
		t.Errorf("mismatch (-want +got):\n%s", diff)
	}
}

// The reporter only calls Github when the update changes, so a run that's still going has to produce the same
// update on every check until one of its tasks moves on.
func TestBuildCheckUpdateIsStable(t *testing.T) {
	run := goferRun{State: "running", Started: 1000}
	tasks := []goferTaskExecution{{TaskID: "build", State: "running", Status: "unknown", Started: 1000}}

	first := buildCheckUpdate(testSub, 7, run, tasks)
	second := buildCheckUpdate(testSub, 7, run, tasks)
	if first != second {
		t.Error("expected the same run to give the same update")
	}
}

func TestTaskLogTail(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if !strings.HasPrefix(r.URL.Path, "/api/namespaces/default/pipelines/simple/runs/7/tasks/") {
			t.Errorf("unexpected path %q", r.URL.Path)
		}
		if got := r.URL.Query().Get("tail"); got != "3" {
			t.Errorf("expected tail of 3 to make room for the end of log marker, got %q", got)
		}
		if got := r.Header.Get("Authorization"); got != "Bearer secret" {
			t.Errorf("unexpected Authorization header %q", got)
		}
		if got := r.Header.Get("gofer-api-version"); got != "v0" {
			t.Errorf("unexpected gofer-api-version header %q", got)
		}

		conn, err := websocket.Accept(w, r, nil)
		if err != nil {
			t.Error(err)
			return
		}

		if r.URL.Path == "/api/namespaces/default/pipelines/simple/runs/7/tasks/removed/logs" {
			conn.Close(websocket.StatusPolicyViolation, "logs removed")
			return
		}

		for _, line := range []string{"one\n", "\x1b[31mtwo\x1b[0m\n", "50%\r100%\n"} {
			if err := conn.Write(context.Background(), websocket.MessageText, []byte(line)); err != nil {
				t.Error(err)
				return
			}
		}
		conn.Close(websocket.StatusNormalClosure, "out of events")
	}))
	defer server.Close()

	e := &extension{}
	e.config.GoferHost = server.URL
	e.config.Secret = "secret"

	lines, err := e.taskLogTail(testSub, 7, "lint", 2)
	if err != nil {
		t.Fatal(err)
	}

	if diff := cmp.Diff([]string{"two", "100%"}, lines); diff != "" {
		t.Errorf("mismatch (-want +got):\n%s", diff)
	}

	// An error from Gofer comes back as the reason it closed the stream with.
	_, err = e.taskLogTail(testSub, 7, "removed", 2)
	if err == nil || !strings.Contains(err.Error(), "logs removed") {
		t.Errorf("expected the close reason as the error, got %v", err)
	}
}

func TestReportRunToGithubAPI(t *testing.T) {
	// Each check on the run gets the next of these. The second one repeats the first, so it shouldn't reach Github.
	polls := []struct {
		run   string
		tasks string
	}{
		{`{"state":"running","status":"unknown","started":1000}`,
			`[{"task_id":"test","state":"running","status":"unknown","started":1000}]`},
		{`{"state":"running","status":"unknown","started":1000}`,
			`[{"task_id":"test","state":"running","status":"unknown","started":1000}]`},
		{`{"state":"complete","status":"failed","started":1000,"ended":5000}`,
			`[{"task_id":"test","state":"complete","status":"failed","started":1000,"ended":5000,"exit_code":1}]`},
	}

	var mu sync.Mutex
	poll := 0

	store := &fakeObjectStore{}

	gofer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if store.serve(w, r) {
			return
		}

		mu.Lock()
		defer mu.Unlock()

		current := polls[min(poll, len(polls)-1)]

		switch {
		case strings.HasSuffix(r.URL.Path, "/runs/7"):
			fmt.Fprintf(w, `{"run":%s}`, current.run)
		case strings.HasSuffix(r.URL.Path, "/runs/7/tasks"):
			fmt.Fprintf(w, `{"task_executions":%s}`, current.tasks)
			poll++
		case strings.HasSuffix(r.URL.Path, "/tasks/test/logs"):
			conn, err := websocket.Accept(w, r, nil)
			if err != nil {
				t.Error(err)
				return
			}
			_ = conn.Write(context.Background(), websocket.MessageText, []byte("assertion failed\n"))
			conn.Close(websocket.StatusNormalClosure, "out of events")
		default:
			t.Errorf("unexpected Gofer request %s", r.URL.Path)
			w.WriteHeader(http.StatusNotFound)
		}
	}))
	defer gofer.Close()

	var updates []map[string]any
	githubServer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		body := map[string]any{}
		_ = json.NewDecoder(r.Body).Decode(&body)

		mu.Lock()
		updates = append(updates, body)
		mu.Unlock()

		fmt.Fprint(w, `{"id":99}`)
	}))
	defer githubServer.Close()

	githubClient := github.NewClient(nil)
	githubClient.BaseURL, _ = url.Parse(githubServer.URL + "/")

	e := &extension{
		checkPollInterval: time.Millisecond,
		clients:           map[int64]*github.Client{1: githubClient},
	}
	e.config.GoferHost = gofer.URL
	e.config.ID = "github"

	target := checkTarget{installationID: 1, owner: "clintjedwards", repo: "gofer", headSHA: "abc123"}
	e.reportRunToGithubAPI(testSub, target, 7)

	// The check is saved while it's being followed, so a restart can pick it up, and removed once it's finished.
	key := trackedCheckKey("default", "simple", 7)
	if !slices.Contains(store.written, key) || store.has(key) {
		t.Errorf("expected %s to be saved and then removed; written: %v", key, store.written)
	}

	if len(updates) != 3 {
		t.Fatalf("expected Github to get a create and two updates, got %d calls: %v", len(updates), updates)
	}

	if updates[0]["status"] != "queued" || updates[0]["external_id"] != "default/simple/7" ||
		updates[0]["head_sha"] != "abc123" {
		t.Errorf("unexpected create: %v", updates[0])
	}

	actionIDs := func(update map[string]any) []string {
		ids := []string{}
		actions, _ := update["actions"].([]any)
		for _, action := range actions {
			action, _ := action.(map[string]any)
			id, _ := action["identifier"].(string)
			ids = append(ids, id)
		}
		return ids
	}

	if diff := cmp.Diff([]string{cancelActionID}, actionIDs(updates[0])); diff != "" {
		t.Errorf("expected a queued check to have a cancel button (-want +got):\n%s", diff)
	}

	if updates[1]["status"] != "in_progress" {
		t.Errorf("expected the first update to mark the check in progress, got %v", updates[1])
	}

	final := updates[2]
	output, _ := final["output"].(map[string]any)
	text, _ := output["text"].(string)
	if final["status"] != "completed" || final["conclusion"] != "failure" ||
		!strings.Contains(text, "assertion failed") {
		t.Errorf("expected a failed check with the task's output, got %v", final)
	}

	// The cancel button only goes away if the update sends an empty list, rather than leaving the field out.
	if actions, sent := final["actions"]; !sent || len(actionIDs(final)) != 0 {
		t.Errorf("expected the final update to clear the buttons, got actions %v (sent: %v)", actions, sent)
	}
}

func TestParseCheckExternalID(t *testing.T) {
	namespace, pipeline, runID, err := parseCheckExternalID(checkExternalID(testSub, 7))
	if err != nil || namespace != "default" || pipeline != "simple" || runID != 7 {
		t.Errorf("expected default/simple/7, got %s/%s/%d (err: %v)", namespace, pipeline, runID, err)
	}

	for _, id := range []string{"", "default/simple", "default/simple/x", "/simple/7", "a/b/c/7"} {
		if _, _, _, err := parseCheckExternalID(id); err == nil {
			t.Errorf("expected %q to be rejected", id)
		}
	}
}

func TestCheckSubscription(t *testing.T) {
	e := &extension{
		appID:         42,
		subscriptions: map[string][]pipelineSubscription{"clintjedwards/gofer": {testSub}},
	}

	repo := &github.Repository{FullName: github.String("clintjedwards/gofer")}
	otherRepo := &github.Repository{FullName: github.String("someone/else")}
	check := func(appID int64, name, externalID string) *github.CheckRun {
		return &github.CheckRun{
			App:        &github.App{ID: github.Int64(appID)},
			Name:       github.String(name),
			ExternalID: github.String(externalID),
		}
	}

	sub, runID, err := e.checkSubscription(repo, check(42, "ci", "default/simple/7"))
	if err != nil || sub.extensionLabel != "ci" || sub.pipeline != "simple" || runID != 7 {
		t.Errorf("expected the subscription and run 7, got %+v, %d (err: %v)", sub, runID, err)
	}

	rejected := map[string]struct {
		repo  *github.Repository
		check *github.CheckRun
	}{
		"another app's check":        {repo, check(1, "ci", "default/simple/7")},
		"a subscription that's gone": {repo, check(42, "old", "default/simple/7")},
		"another pipeline":           {repo, check(42, "ci", "default/other/7")},
		"another repository":         {otherRepo, check(42, "ci", "default/simple/7")},
	}

	for name, tt := range rejected {
		if _, _, err := e.checkSubscription(tt.repo, tt.check); err == nil {
			t.Errorf("expected %s to be rejected", name)
		}
	}
}

func TestRunVariablesAndCancel(t *testing.T) {
	cancelled := false

	gofer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/api/namespaces/default/pipelines/simple/runs/7" {
			t.Errorf("unexpected Gofer request %s %s", r.Method, r.URL.Path)
			w.WriteHeader(http.StatusNotFound)
			return
		}

		switch r.Method {
		case http.MethodGet:
			fmt.Fprint(w, `{"run":{"variables":[
				{"key":"GOFER_EXTENSION_GITHUB_SHA","value":"abc123","source":"run_options"},
				{"key":"GOFER_EXTENSION_GITHUB_TOKEN","value":"run_secret{{GOFER_EXTENSION_GITHUB_TOKEN}}",
					"source":"run_options"},
				{"key":"FROM_CONFIG","value":"x","source":"pipeline_config"}]}}`)
		case http.MethodDelete:
			cancelled = true
			w.WriteHeader(http.StatusNoContent)
		}
	}))
	defer gofer.Close()

	e := &extension{
		appID:         42,
		subscriptions: map[string][]pipelineSubscription{"clintjedwards/gofer": {testSub}},
	}
	e.config.GoferHost = gofer.URL

	// Only what the extension passed in carries over to the re-run; Gofer sets the rest again itself. The old run's
	// secret variables are gone, so the reference to its token doesn't carry over either.
	variables, err := e.runVariables(testSub, 7)
	if err != nil {
		t.Fatal(err)
	}
	if diff := cmp.Diff(map[string]string{"GOFER_EXTENSION_GITHUB_SHA": "abc123"}, variables); diff != "" {
		t.Errorf("mismatch (-want +got):\n%s", diff)
	}

	repo := &github.Repository{FullName: github.String("clintjedwards/gofer")}
	checkRun := &github.CheckRun{
		App:        &github.App{ID: github.Int64(42)},
		Name:       github.String("ci"),
		ExternalID: github.String("default/simple/7"),
	}

	if err := e.cancelCheck(repo, checkRun, "clintjedwards"); err != nil {
		t.Fatal(err.Message)
	}
	if !cancelled {
		t.Error("expected the run to be cancelled")
	}
}

func TestFitLines(t *testing.T) {
	lines := []string{"aaaa", "bbbb", "cccc"}

	if diff := cmp.Diff([]string{"bbbb", "cccc"}, fitLines(lines, 10)); diff != "" {
		t.Errorf("mismatch (-want +got):\n%s", diff)
	}

	// A single line that's too long keeps its end.
	if diff := cmp.Diff([]string{"cc"}, fitLines(lines, 2)); diff != "" {
		t.Errorf("mismatch (-want +got):\n%s", diff)
	}

	if got := truncateStart("héllo", 4); got != "llo" {
		t.Errorf("expected truncating not to split a character, got %q", got)
	}
}

func TestCodeBlock(t *testing.T) {
	got := codeBlock([]string{"before", "```", "after"})
	want := "````text\nbefore\n```\nafter\n````\n\n"

	if got != want {
		t.Errorf("expected %q, got %q", want, got)
	}
}

func TestFormatDuration(t *testing.T) {
	tests := map[uint64]string{
		450:       "450ms",
		12_000:    "12s",
		184_000:   "3m 4s",
		3_720_000: "1h 2m",
	}

	for millis, want := range tests {
		if got := formatDuration(0, millis); got != want {
			t.Errorf("formatDuration(0, %d) = %q, want %q", millis, got, want)
		}
	}
}
