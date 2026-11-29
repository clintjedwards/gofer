package main

import (
	"encoding/json"
	"fmt"
	"io"
	"maps"
	"net/http"
	"net/http/httptest"
	"net/url"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/google/go-github/v58/github"
)

const testObjectsPath = "/api/extensions/github/objects"

// fakeObjectStore stands in for Gofer's object store for the extension, so tests can see what it keeps.
type fakeObjectStore struct {
	mu      sync.Mutex
	objects map[string][]byte
	written []string // Every key ever written, in order.
}

// serve handles the request if it's for the object store, and reports whether it was.
func (s *fakeObjectStore) serve(w http.ResponseWriter, r *http.Request) bool {
	if !strings.HasPrefix(r.URL.Path, testObjectsPath) {
		return false
	}

	s.mu.Lock()
	defer s.mu.Unlock()

	if s.objects == nil {
		s.objects = map[string][]byte{}
	}

	key := strings.TrimPrefix(strings.TrimPrefix(r.URL.Path, testObjectsPath), "/")

	switch {
	case key == "" && r.Method == http.MethodGet:
		objects := []map[string]string{}
		for _, key := range slices.Sorted(maps.Keys(s.objects)) {
			objects = append(objects, map[string]string{"key": key})
		}
		_ = json.NewEncoder(w).Encode(map[string]any{"objects": objects})
	case r.Method == http.MethodGet:
		value, exists := s.objects[key]
		if !exists {
			w.WriteHeader(http.StatusNotFound)
			return true
		}
		_, _ = w.Write(value)
	case r.Method == http.MethodPost:
		value, _ := io.ReadAll(r.Body)
		s.objects[key] = value
		s.written = append(s.written, key)
		w.WriteHeader(http.StatusCreated)
		fmt.Fprintf(w, `{"object":{"key":%q}}`, key)
	case r.Method == http.MethodDelete:
		delete(s.objects, key)
		w.WriteHeader(http.StatusNoContent)
	}

	return true
}

func (s *fakeObjectStore) put(t *testing.T, check trackedCheck) {
	t.Helper()

	value, err := json.Marshal(check)
	if err != nil {
		t.Fatal(err)
	}

	s.mu.Lock()
	defer s.mu.Unlock()
	if s.objects == nil {
		s.objects = map[string][]byte{}
	}
	s.objects[trackedCheckKey(check.Namespace, check.Pipeline, check.RunID)] = value
}

func (s *fakeObjectStore) has(key string) bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	_, exists := s.objects[key]
	return exists
}

// After a restart, the extension finishes the checks it was following, even though the webhooks that started them
// are long gone.
func TestResumeTrackedChecks(t *testing.T) {
	store := &fakeObjectStore{}

	// Run 7 was cancelled for run 8 while the extension was down.
	store.put(t, trackedCheck{
		Namespace: "default", Pipeline: "simple", Subscription: "ci", RunID: 7, CheckRunID: 55,
		InstallationID: 1, Owner: "clintjedwards", Repo: "gofer", HeadSHA: "abc123", SupersededBy: 8,
	})
	store.mu.Lock()
	store.objects["something-else"] = []byte("not a check")
	store.mu.Unlock()

	gofer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if store.serve(w, r) {
			return
		}

		switch r.URL.Path {
		case "/api/namespaces/default/pipelines/simple/runs/7":
			fmt.Fprint(w, `{"run":{"state":"complete","status":"cancelled","started":1000,"ended":2000}}`)
		case "/api/namespaces/default/pipelines/simple/runs/7/tasks":
			fmt.Fprint(w, `{"task_executions":[]}`)
		default:
			t.Errorf("unexpected Gofer request %s %s", r.Method, r.URL.Path)
			w.WriteHeader(http.StatusNotFound)
		}
	}))
	defer gofer.Close()

	updates := make(chan map[string]any, 10)
	githubServer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPatch || r.URL.Path != "/repos/clintjedwards/gofer/check-runs/55" {
			t.Errorf("unexpected Github request %s %s", r.Method, r.URL.Path)
		}

		body := map[string]any{}
		_ = json.NewDecoder(r.Body).Decode(&body)
		updates <- body
		fmt.Fprint(w, `{"id":55}`)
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

	e.resumeTrackedChecks()

	select {
	case update := <-updates:
		output, _ := update["output"].(map[string]any)
		if update["conclusion"] != "cancelled" || output["title"] != "Run #7 was cancelled; run #8 replaced it" {
			t.Errorf("expected the check to finish as replaced by run 8, got %v", update)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("the resumed check was never updated")
	}

	// The check is removed once it's finished, so the next restart doesn't pick it up again.
	deadline := time.Now().Add(5 * time.Second)
	for store.has(trackedCheckKey("default", "simple", 7)) {
		if time.Now().After(deadline) {
			t.Fatal("expected the finished check to be removed from the object store")
		}
		time.Sleep(time.Millisecond)
	}

	if !store.has("something-else") {
		t.Error("expected objects that aren't checks to be left alone")
	}
}
