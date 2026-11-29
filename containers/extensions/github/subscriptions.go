package main

// Pipeline subscriptions: parsing their settings, and working out which ones an event from Github should start runs
// for.

import (
	"context"
	"fmt"
	"maps"
	"net/http"
	"slices"
	"strconv"
	"strings"

	"github.com/bmatcuk/doublestar/v4"
	extsdk "github.com/clintjedwards/gofer/sdk/go/extensions"
	"github.com/rs/zerolog/log"
)

// Pipeline subscription settings.
const (
	// ParameterRepository is the repository the pipeline will be alerted for, like clintjedwards/gofer.
	ParameterRepository = "repository"

	// ParameterEvents is which events start runs: any of push, pull_request and release.
	ParameterEvents = "events"

	// ParameterBranches limits runs to pushes to these branches, and pull requests opened against them.
	ParameterBranches = "branches"

	// ParameterTags limits runs to pushes of these tags.
	ParameterTags = "tags"

	// ParameterPaths limits runs to pushes and pull requests that change a file matching these.
	ParameterPaths = "paths"

	// ParameterPullRequestActions is which pull request actions start runs.
	ParameterPullRequestActions = "pull_request_actions"

	// ParameterReleaseActions is which release actions start runs.
	ParameterReleaseActions = "release_actions"

	// ParameterReportChecks is whether runs are reported to Github as checks on the commit they ran for.
	ParameterReportChecks = "report_checks"

	// ParameterCancelSuperseded is whether a new run cancels the subscription's unfinished runs for the same pull
	// request or branch. Left unset, pull requests cancel them and pushes don't.
	ParameterCancelSuperseded = "cancel_superseded_runs"
)

// The events the extension starts runs for.
var supportedEvents = []string{"pull_request", "push", "release"}

// The actions Github sends with each event that has them. They're checked so a typo in a subscription is an error
// instead of a pipeline that never runs.
// https://docs.github.com/en/webhooks/webhook-events-and-payloads#pull_request
// https://docs.github.com/en/webhooks/webhook-events-and-payloads#release
var (
	pullRequestActions = []string{
		"assigned", "auto_merge_disabled", "auto_merge_enabled", "closed", "converted_to_draft", "demilestoned",
		"dequeued", "edited", "enqueued", "labeled", "locked", "milestoned", "opened", "ready_for_review", "reopened",
		"review_request_removed", "review_requested", "synchronize", "unassigned", "unlabeled", "unlocked",
	}
	releaseActions = []string{"created", "deleted", "edited", "prereleased", "published", "released", "unpublished"}
)

// The actions that start runs when a subscription doesn't list any. For pull requests these are the ones that change
// its code, the same as Github Actions' default. Releases only have a tag to build once they're published.
var (
	defaultPullRequestActions = []string{"opened", "synchronize", "reopened"}
	defaultReleaseActions     = []string{"published"}
)

// pipelineSubscription is a pipeline's subscription to events from a repository, with its settings parsed.
type pipelineSubscription struct {
	extensionLabel string // The subscription's ID; it's also the name of the checks it reports.
	pipeline       string
	namespace      string
	repository     string

	events             map[string]struct{}
	pullRequestActions map[string]struct{}
	releaseActions     map[string]struct{}

	// Patterns; empty means anything matches. See patternsMatch.
	branches []string
	tags     []string
	paths    []string

	reportChecks bool

	// Nil when the subscription doesn't set cancel_superseded_runs; see cancelsSuperseded for the default.
	cancelSuperseded *bool
}

// splitList reads a comma separated setting, ignoring spaces around each item and empty items.
func splitList(value string) []string {
	items := []string{}
	for item := range strings.SplitSeq(value, ",") {
		if item = strings.TrimSpace(item); item != "" {
			items = append(items, item)
		}
	}

	return items
}

// parseChoices reads a comma separated setting whose items have to be from valid, falling back to defaults when it's
// empty.
func parseChoices(key, value string, valid, defaults []string) (map[string]struct{}, error) {
	items := splitList(value)
	if len(items) == 0 {
		items = defaults
	}

	choices := map[string]struct{}{}
	for _, item := range items {
		item = strings.ToLower(item)
		if !slices.Contains(valid, item) {
			return nil, fmt.Errorf("%s: %q isn't one of %s", key, item, strings.Join(valid, ", "))
		}
		choices[item] = struct{}{}
	}

	return choices, nil
}

// parsePatterns reads a comma separated list of patterns, checking each one is valid.
func parsePatterns(key, value string) ([]string, error) {
	patterns := splitList(value)
	for _, pattern := range patterns {
		if !doublestar.ValidatePattern(strings.TrimPrefix(pattern, "!")) {
			return nil, fmt.Errorf("%s: %q isn't a valid pattern", key, pattern)
		}
	}

	return patterns, nil
}

// parseSubscription checks a subscription's settings and turns them into a pipelineSubscription.
func parseSubscription(request extsdk.SubscriptionRequest) (pipelineSubscription, error) {
	settings := request.PipelineSubscriptionParams

	known := []string{}
	for _, param := range documentation.PipelineSubscriptionParams {
		known = append(known, param.Key)
	}

	// Gofer passes settings through without checking them, so a misspelled one would otherwise be quietly ignored,
	// like branch=main running on every branch.
	for _, key := range slices.Sorted(maps.Keys(settings)) {
		if !slices.Contains(known, key) {
			return pipelineSubscription{}, fmt.Errorf("unknown setting %q; settings are %s", key,
				strings.Join(known, ", "))
		}
	}

	sub := pipelineSubscription{
		extensionLabel: request.PipelineSubscriptionId,
		pipeline:       request.PipelineId,
		namespace:      request.NamespaceId,
		repository:     strings.TrimSpace(settings[ParameterRepository]),
		reportChecks:   true,
	}

	if owner, name, found := strings.Cut(sub.repository, "/"); !found || owner == "" || name == "" ||
		strings.Contains(name, "/") {
		return pipelineSubscription{}, fmt.Errorf("%s: must be <owner>/<repository>, like clintjedwards/gofer; got %q",
			ParameterRepository, sub.repository)
	}

	var err error

	if len(splitList(settings[ParameterEvents])) == 0 {
		return pipelineSubscription{}, fmt.Errorf("%s: required; set it to one or more of %s", ParameterEvents,
			strings.Join(supportedEvents, ", "))
	}
	if sub.events, err = parseChoices(ParameterEvents, settings[ParameterEvents], supportedEvents, nil); err != nil {
		return pipelineSubscription{}, err
	}

	if sub.pullRequestActions, err = parseChoices(ParameterPullRequestActions,
		settings[ParameterPullRequestActions], pullRequestActions, defaultPullRequestActions); err != nil {
		return pipelineSubscription{}, err
	}
	if sub.releaseActions, err = parseChoices(ParameterReleaseActions, settings[ParameterReleaseActions],
		releaseActions, defaultReleaseActions); err != nil {
		return pipelineSubscription{}, err
	}

	// Actions for an event the subscription isn't listening to would never do anything, which is almost certainly
	// not what was meant.
	for key, event := range map[string]string{
		ParameterPullRequestActions: "pull_request",
		ParameterReleaseActions:     "release",
	} {
		if _, listening := sub.events[event]; !listening && len(splitList(settings[key])) > 0 {
			return pipelineSubscription{}, fmt.Errorf("%s: set, but %s doesn't include %s", key, ParameterEvents,
				event)
		}
	}

	if sub.branches, err = parsePatterns(ParameterBranches, settings[ParameterBranches]); err != nil {
		return pipelineSubscription{}, err
	}
	if sub.tags, err = parsePatterns(ParameterTags, settings[ParameterTags]); err != nil {
		return pipelineSubscription{}, err
	}
	if sub.paths, err = parsePatterns(ParameterPaths, settings[ParameterPaths]); err != nil {
		return pipelineSubscription{}, err
	}

	if value := strings.TrimSpace(settings[ParameterReportChecks]); value != "" {
		if sub.reportChecks, err = strconv.ParseBool(value); err != nil {
			return pipelineSubscription{}, fmt.Errorf("%s: must be true or false, got %q", ParameterReportChecks,
				value)
		}
	}

	if value := strings.TrimSpace(settings[ParameterCancelSuperseded]); value != "" {
		parsed, err := strconv.ParseBool(value)
		if err != nil {
			return pipelineSubscription{}, fmt.Errorf("%s: must be true or false, got %q", ParameterCancelSuperseded,
				value)
		}
		sub.cancelSuperseded = &parsed
	}

	return sub, nil
}

// patternsMatch reports whether name is matched by patterns. `*` matches anything but a slash and `**` matches
// anything, so `src/*` is only the files directly in src while `src/**` is everything under it.
//
// A pattern starting with `!` excludes what it matches instead. Patterns are checked in order and the last one to
// match decides, so `docs/**,!docs/drafts/**` is everything in docs but drafts. When the first pattern excludes,
// everything not excluded is matched, so `!docs/**` alone means anything outside docs.
func patternsMatch(patterns []string, name string) bool {
	matched := len(patterns) > 0 && strings.HasPrefix(patterns[0], "!")

	for _, pattern := range patterns {
		exclude := strings.HasPrefix(pattern, "!")

		// Patterns were checked when the subscription was made, so this can't fail.
		if ok, _ := doublestar.Match(strings.TrimPrefix(pattern, "!"), name); ok {
			matched = !exclude
		}
	}

	return matched
}

// matches reports whether the event should start a run of the subscription, going by everything except paths. Paths
// can take a call to Github to check, so they're checked separately and only for subscriptions that pass this.
func (s pipelineSubscription) matches(event *webhookEvent) bool {
	if !strings.EqualFold(event.repository, s.repository) {
		return false
	}

	if _, listening := s.events[event.kind]; !listening {
		return false
	}

	switch event.kind {
	case "pull_request":
		_, listed := s.pullRequestActions[event.action]
		return listed && (len(s.branches) == 0 || patternsMatch(s.branches, event.branch))
	case "release":
		_, listed := s.releaseActions[event.action]
		return listed
	case "push":
		// The same as Github Actions: a subscription that only lists branches doesn't run on tags, and one that
		// only lists tags doesn't run on branches.
		if len(s.branches) == 0 && len(s.tags) == 0 {
			return true
		}
		if event.tag != "" {
			return patternsMatch(s.tags, event.tag)
		}
		return patternsMatch(s.branches, event.branch)
	default:
		return false
	}
}

// matchSubscriptions returns the subscriptions the event matches, going by everything except paths.
//
// It returns a copy, since the subscriptions can change while the caller is still starting runs for them.
func (e *extension) matchSubscriptions(event *webhookEvent) []pipelineSubscription {
	e.subscriptionsMu.RLock()
	defer e.subscriptionsMu.RUnlock()

	matched := []pipelineSubscription{}
	for _, sub := range e.subscriptions[repoKey(event.repository)] {
		if sub.matches(event) {
			matched = append(matched, sub)
		}
	}

	return matched
}

// filterByPaths drops the subscriptions with paths that none of the event's changed files match.
//
// When the extension can't tell which files changed, because Github's list might be missing some or couldn't be
// fetched, the run starts anyway. Running when it didn't need to costs a run; not running would leave a change
// untested without anyone knowing. Releases have no changes of their own, so paths don't apply to them.
func (e *extension) filterByPaths(subs []pipelineSubscription, event *webhookEvent) []pipelineSubscription {
	kept := []pipelineSubscription{}

	for _, sub := range subs {
		if len(sub.paths) == 0 || event.kind == "release" {
			kept = append(kept, sub)
			continue
		}

		changed, err := e.changedFiles(event)
		if err != nil {
			log.Warn().Err(err).Str("pipeline_subscription_id", sub.extensionLabel).
				Msg("could not get the files the event changed to check the subscription's paths; running anyway")
			kept = append(kept, sub)
			continue
		}

		if !changed.complete || slices.ContainsFunc(changed.files, func(file string) bool {
			return patternsMatch(sub.paths, file)
		}) {
			kept = append(kept, sub)
		}
	}

	return kept
}

func (e *extension) Subscribe(_ context.Context, request extsdk.SubscriptionRequest) *extsdk.HttpError {
	sub, err := parseSubscription(request)
	if err != nil {
		return &extsdk.HttpError{Message: err.Error(), StatusCode: http.StatusBadRequest}
	}

	e.subscriptionsMu.Lock()
	defer e.subscriptionsMu.Unlock()

	// Subscribing again replaces the subscription rather than adding a second copy, which would start two runs for
	// every event.
	e.removeSubscription(request.NamespaceId, request.PipelineId, request.PipelineSubscriptionId)
	key := repoKey(sub.repository)
	e.subscriptions[key] = append(e.subscriptions[key], sub)

	log.Debug().Str("extension_label", request.PipelineSubscriptionId).Str("pipeline_id", request.PipelineId).
		Str("namespace_id", request.NamespaceId).Msg("subscribed pipeline")
	return nil
}

func (e *extension) Unsubscribe(_ context.Context, request extsdk.UnsubscriptionRequest) *extsdk.HttpError {
	e.subscriptionsMu.Lock()
	removed := e.removeSubscription(request.NamespaceId, request.PipelineId, request.PipelineSubscriptionId)
	e.subscriptionsMu.Unlock()

	log := log.With().Str("extension_label", request.PipelineSubscriptionId).Str("pipeline_id", request.PipelineId).
		Str("namespace_id", request.NamespaceId).Logger()

	// Not an error, since Gofer also unsubscribes ones the extension never had, like a subscription that failed to
	// subscribe in the first place.
	if !removed {
		log.Debug().Msg("nothing to unsubscribe; the extension didn't have this subscription")
		return nil
	}

	log.Debug().Msg("unsubscribed pipeline")
	return nil
}

// repoKey is how subscriptions are filed by repository. Github treats repository names as case insensitive, so a
// subscription to ClintJEdwards/Gofer still gets events for clintjedwards/gofer.
func repoKey(repository string) string {
	return strings.ToLower(repository)
}

// removeSubscription takes a subscription out of the map, and reports whether it was there. The caller has to hold
// subscriptionsMu for writing.
func (e *extension) removeSubscription(namespace, pipeline, subscriptionID string) bool {
	removed := false

	for repo, subscriptions := range e.subscriptions {
		remaining := slices.DeleteFunc(subscriptions, func(sub pipelineSubscription) bool {
			return sub.namespace == namespace && sub.pipeline == pipeline && sub.extensionLabel == subscriptionID
		})

		if len(remaining) == len(subscriptions) {
			continue
		}
		removed = true

		if len(remaining) == 0 {
			delete(e.subscriptions, repo)
		} else {
			e.subscriptions[repo] = remaining
		}
	}

	return removed
}
