package main

import (
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"testing"

	"github.com/google/go-cmp/cmp"
	"github.com/google/go-github/v93/github"
)

// testGithubClient is a Github client that talks to a test server instead of Github. The URL needs its trailing
// slash, since go-github resolves every request's path against it.
func testGithubClient(t *testing.T, baseURL string) *github.Client {
	t.Helper()

	client, err := github.NewClient(github.WithURLs(&baseURL, nil))
	if err != nil {
		t.Fatal(err)
	}

	return client
}

func TestInstallationToken(t *testing.T) {
	var request map[string]any

	githubServer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPost || r.URL.Path != "/app/installations/1/access_tokens" {
			t.Errorf("unexpected Github request %s %s", r.Method, r.URL.Path)
		}

		_ = json.NewDecoder(r.Body).Decode(&request)
		w.WriteHeader(http.StatusCreated)
		fmt.Fprint(w, `{"token":"ghs_example"}`)
	}))
	defer githubServer.Close()

	e := &extension{appClient: testGithubClient(t, githubServer.URL+"/")}

	got := e.runSecretVariables(1, 42)
	if diff := cmp.Diff(map[string]string{tokenVariable: "ghs_example"}, got); diff != "" {
		t.Errorf("mismatch (-want +got):\n%s", diff)
	}

	// The token is limited to the one repository and to reading it, whatever else the app can do.
	want := map[string]any{
		"repository_ids": []any{float64(42)},
		"permissions":    map[string]any{"contents": "read"},
	}
	if diff := cmp.Diff(want, request); diff != "" {
		t.Errorf("unexpected token request (-want +got):\n%s", diff)
	}

	// Without an installation there's nothing to ask for, and the run still starts, just without a token.
	if got := e.runSecretVariables(0, 42); len(got) != 0 {
		t.Errorf("expected no secret variables without an installation, got %v", got)
	}
}

func TestStartRunSendsSecretVariables(t *testing.T) {
	var request map[string]map[string]string

	gofer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPost || r.URL.Path != "/api/namespaces/default/pipelines/simple/runs" {
			t.Errorf("unexpected Gofer request %s %s", r.Method, r.URL.Path)
		}

		_ = json.NewDecoder(r.Body).Decode(&request)
		w.WriteHeader(http.StatusCreated)
		fmt.Fprint(w, `{"run":{"run_id":3}}`)
	}))
	defer gofer.Close()

	e := &extension{}
	e.config.GoferHost = gofer.URL

	runID, err := e.startRun(testSub, map[string]string{"GOFER_EXTENSION_GITHUB_SHA": "abc123"},
		map[string]string{tokenVariable: "ghs_example"})
	if err != nil || runID != 3 {
		t.Fatalf("expected run 3, got %d (err: %v)", runID, err)
	}

	want := map[string]map[string]string{
		"variables":        {"GOFER_EXTENSION_GITHUB_SHA": "abc123"},
		"secret_variables": {tokenVariable: "ghs_example"},
	}
	if diff := cmp.Diff(want, request); diff != "" {
		t.Errorf("unexpected start run request (-want +got):\n%s", diff)
	}
}

func TestIsRunSecretReference(t *testing.T) {
	for value, want := range map[string]bool{
		"run_secret{{GOFER_EXTENSION_GITHUB_TOKEN}}": true,
		" Run_Secret{{X}}":                           true,
		"pipeline_secret{{X}}":                       false,
		"abc123":                                     false,
	} {
		if got := isRunSecretReference(value); got != want {
			t.Errorf("%q: expected %v, got %v", value, want, got)
		}
	}
}
