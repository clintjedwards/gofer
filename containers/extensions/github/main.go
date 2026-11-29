// Github Extension for Gofer
// This Extension takes in webhook requests of actions that have happened in Github and performs certain actions
// based on those requests(like start a particular job).
// The extension also reports back it's status to Github for certain actions with the checks API.
package main

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"maps"
	"net/http"
	"slices"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/bradleyfalzon/ghinstallation/v2"
	sdk "github.com/clintjedwards/gofer/sdk/go"
	extsdk "github.com/clintjedwards/gofer/sdk/go/extensions"
	"github.com/google/go-github/v58/github"
	"github.com/rs/zerolog/log"
)

// Extension configuration.
// These are general settings needed for github apps:
// https://docs.github.com/en/developers/apps/getting-started-with-apps/setting-up-your-development-environment-to-create-a-github-app#step-3-save-your-private-key-and-app-id
const (
	configAppID            = "app_id"
	configAppKey           = "app_key"
	configAppWebhookSecret = "app_webhook_secret"
	configGoferURL         = "gofer_url"
	configCheckPollSeconds = "check_poll_interval_seconds"
)

// Pipeline configuration parameters.
const (
	// ParameterEventFilter is the event/action combination the pipeline will be triggered upon. It's presented in the form: <event>/<action>,<action2>...
	// For events that do not have actions or if you simply want to trigger on any action, just putting the <event> will suffice.
	// To be clear if you don't include actions on an event that has multiple, Gofer will be triggered on any action.
	// You can find a list of events and their actions here(Actions listed as 'activity type'): https://docs.github.com/en/actions/using-workflows/events-that-trigger-workflows.
	ParameterEventFilter = "event_filter"

	// ParameterRepository is the repository the pipeline will be alerted for.
	// The format is <organization>/<repository>
	// 	Ex: clintjedwards/gofer
	ParameterRepository = "repository"
)

var eventSet = map[string]struct{}{
	"branch_protection_rule": {},
	"check_run":              {},
	"check_suite":            {},
	"create":                 {},
	"delete":                 {},
	"deployment":             {},
	"deployment_status":      {},
	"discussion":             {},
	"discussion_comment":     {},
	"fork":                   {},
	"gollum":                 {},
	"issue_comment":          {},
	"issues":                 {},
	"label":                  {},
	"merge_group":            {},
	"milestone":              {},
	"page_build":             {},
	"project":                {},
	"project_card":           {},
	"project_column":         {},
	"public":                 {},
	"pull_request":           {},
	// with_check is a special event that is not within Github it tells Gofer to report back via the checks API the result
	// of the pull request. This event will trigger on 'pull_request' events from Github.
	"pull_request_with_check":     {},
	"pull_request_comment":        {},
	"pull_request_review":         {},
	"pull_request_review_comment": {},
	"pull_request_target":         {},
	"push":                        {},
	"registry_package":            {},
	"release":                     {},
	"repository_dispatch":         {},
	"schedule":                    {},
	"status":                      {},
	"watch":                       {},
	"workflow_call":               {},
	"workflow_dispatch":           {},
	"workflow_run":                {},
}

// pipelineSubscription represents info about a particular pipeline subscription. Used to pass the correct event
// back to the appropriate pipeline.
type pipelineSubscription struct {
	// The event filter string that the user registered the pipeline with.
	eventFilter    string
	event          string
	actions        map[string]struct{} // If actions is empty, will trigger at any given action.
	repository     string
	extensionLabel string
	pipeline       string
	namespace      string
}

type extension struct {
	webhookSecret string // Github app webhook secret

	// Where people reach Gofer's web UI, for linking check runs to their run. Empty means check runs get no link.
	goferURL string

	// How often to check on a run that's being reported as a check.
	checkPollInterval time.Duration

	// The Github app's ID, for telling the app's own checks apart from other apps'.
	appID int64

	// Authenticates as the app itself. Calls about a repository have to be made as the installation that covers it,
	// and each webhook names its installation, so per installation clients are built from this as events arrive.
	appTransport *ghinstallation.AppsTransport

	// Installation clients by installation ID. They're kept because each one caches its installation token, which
	// is good for an hour; making a new client per event would mint a new token every time.
	clientsMu sync.Mutex
	clients   map[int64]*github.Client

	// A mapping of event type to pipeline subscription. A single subscription could possibly
	// be listening for multiple repositories.
	// Map layout is map[event_type]map[repository][]subscriptions
	subscriptions map[string]map[string][]pipelineSubscription

	config extsdk.ExtensionSystemConfig
}

func newExtension() *extension {
	appIDStr := extsdk.GetConfigFromEnv(configAppID)
	app, err := strconv.Atoi(appIDStr)
	if err != nil {
		log.Fatal().Err(err).Str(configAppID, appIDStr).Msg("malformed github app id")
	}

	key := []byte(extsdk.GetConfigFromEnv(configAppKey))
	if len(key) == 0 {
		log.Fatal().Str("env_var", configAppKey).Msg("could not find required env var")
	}

	webhookSecret := extsdk.GetConfigFromEnv(configAppWebhookSecret)
	if webhookSecret == "" {
		log.Fatal().Err(err).Str("env_var", configAppWebhookSecret).Msg("could not find required env var")
	}

	appTransport, err := ghinstallation.NewAppsTransport(http.DefaultTransport, int64(app), key)
	if err != nil {
		log.Fatal().Err(err).Msg("could not init Github client; is the app key a valid PEM private key?")
	}

	checkApp(appTransport)

	pollStr := extsdk.GetConfigFromEnv(configCheckPollSeconds)
	pollSeconds, err := strconv.Atoi(pollStr)
	if err != nil || pollSeconds < 1 {
		log.Fatal().Str(configCheckPollSeconds, pollStr).
			Msg("check poll interval must be a whole number of seconds, 1 or more")
	}

	config, err := extsdk.GetExtensionSystemConfig()
	if err != nil {
		log.Fatal().Err(err).Msg("could not parse system configuration")
	}

	extension := &extension{
		webhookSecret:     webhookSecret,
		goferURL:          strings.TrimRight(extsdk.GetConfigFromEnv(configGoferURL), "/"),
		checkPollInterval: time.Duration(pollSeconds) * time.Second,
		appID:             int64(app),
		appTransport:      appTransport,
		clients:           map[int64]*github.Client{},
		config:            config,
		subscriptions:     map[string]map[string][]pipelineSubscription{},
	}

	subscriptions, err := sdk.ListExtensionSubscriptions(config.ID, config.GoferHost, config.Secret, sdk.GoferAPIVersion0)
	if err != nil {
		log.Fatal().Err(err).Msg("Could not query subscriptions from Gofer host")
	}
	// TODO: Eventually we should make this more intelligent to prevent thundering herd problems. But for right now
	// this should suffice.
	for _, subscription := range subscriptions {
		// We just call the internal subscribe function here since it does all the validation we'd have to redo either
		// way.
		err := extension.Subscribe(context.Background(), extsdk.SubscriptionRequest{
			NamespaceId:                subscription.NamespaceId,
			PipelineId:                 subscription.PipelineId,
			PipelineSubscriptionId:     subscription.SubscriptionId,
			PipelineSubscriptionParams: subscription.Settings,
		})
		if err != nil {
			log.Fatal().Str("err", err.Message).Msg("Could not restore subscription")
		}
	}

	return extension
}

// The event filter contains potentially two parts an event and an action. We'll need to parse the filter to
// figure out these bespoke parts for later use when narrowing down which to call.
func parseEventFilter(filterStr string) (event string, actions []string) {
	event, actionStr, found := strings.Cut(filterStr, "/")

	actions = []string{}

	if !found {
		return event, actions
	}

	actionList := strings.Split(actionStr, ",")
	for _, action := range actionList {
		action := action
		if action == "" {
			continue
		}

		action = strings.ToLower(action)
		actions = append(actions, action)
	}

	return event, actions
}

func (e *extension) Health(_ context.Context) *extsdk.HttpError {
	return nil
}

// checkApp asks Github who the app is, so a wrong app ID or key stops the extension from starting and shows up in
// `gofer extension list`, instead of surfacing much later when the first check run fails.
//
// It also warns about permissions and events the app is missing. Github doesn't send an app events it isn't
// subscribed to and doesn't tell anyone it skipped them, so without this a pipeline just never runs. For example, an
// app without the "Contents" permission can't subscribe to push events, so a pipeline subscribed to `push` waits
// forever with nothing in any log.
func checkApp(appTransport *ghinstallation.AppsTransport) {
	client := github.NewClient(&http.Client{Transport: appTransport})

	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	app, resp, err := client.Apps.Get(ctx, "")
	if err != nil {
		// Only a 401 or 404 means the ID or key is wrong. Anything else, like a network error, a Github outage, or
		// being rate limited (which Github answers with a 403 or 429), will pass on its own, and refusing to start
		// over it would leave pipelines without the extension until someone restarts it.
		if resp == nil || (resp.StatusCode != http.StatusUnauthorized && resp.StatusCode != http.StatusNotFound) {
			log.Warn().Err(err).Msg("could not check the app ID and key with Github; starting anyway")
			return
		}

		log.Fatal().Err(err).Int("status_code", resp.StatusCode).Msg("Github rejected the app ID and private " +
			"key; make sure app_id is the ID of the app the key was generated for")
	}

	log.Info().Str("app", app.GetSlug()).Str("url", app.GetHTMLURL()).Msg("authenticated with Github as app")

	for _, warning := range missingAppSetup(app) {
		log.Warn().Msg(warning)
	}
}

// missingAppSetup describes each permission and event the extension needs that the app doesn't have.
func missingAppSetup(app *github.App) []string {
	warnings := []string{}

	permissions := app.GetPermissions()
	required := []struct {
		name   string
		has    string
		needs  string
		effect string
	}{
		{"Checks", permissions.GetChecks(), "write", "runs won't be reported as checks"},
		{"Contents", permissions.GetContents(), "read", "Github can't send push or release events"},
		{"Pull requests", permissions.GetPullRequests(), "read", "Github can't send pull request events"},
	}

	for _, permission := range required {
		// Write access includes read.
		if permission.has == permission.needs || permission.has == "write" {
			continue
		}

		has := permission.has
		if has == "" {
			has = "none"
		}

		warnings = append(warnings, fmt.Sprintf("Github app needs %s access to %q (it has %s); %s",
			permission.needs, permission.name, has, permission.effect))
	}

	subscribed := map[string]struct{}{}
	for _, event := range app.Events {
		subscribed[event] = struct{}{}
	}

	for _, event := range slices.Sorted(maps.Keys(handlers)) {
		// Gofer's own event; Github sends it as pull_request.
		if event == "pull_request_with_check" {
			continue
		}

		if _, exists := subscribed[event]; !exists {
			warnings = append(warnings, fmt.Sprintf("Github app isn't subscribed to %q events, so pipelines "+
				"subscribed to them won't run; add it under the app's \"Subscribe to events\" settings", event))
		}
	}

	return warnings
}

// fromSameRepository reports whether a pull request's branch lives in the repository it's opened against.
//
// Pull requests from forks have to be kept out because the webhook comes from the base repository, so it matches that
// repository's subscriptions even though the code is someone else's. On a public repository anyone can open one, and
// the pipeline would then build and run their code with the pipeline's secrets, since Github lets the base repository
// fetch a pull request's commits through refs/pull/<number>/head. Pushing a branch to the repository itself takes write
// access, so pull requests from its own branches are from people who could already change the code.
//
// Repositories are compared by ID so a renamed repository still matches itself. Github sends no head repository when
// the fork has since been deleted, which counts as a fork.
func fromSameRepository(event *github.PullRequestEvent) bool {
	headID := event.GetPullRequest().GetHead().GetRepo().GetID()
	baseID := event.GetPullRequest().GetBase().GetRepo().GetID()

	return headID != 0 && headID == baseID
}

// releaseCommit returns the commit a release's tag points to. A draft release's tag isn't created until the release
// is published, so drafts have no commit and get an empty string.
func (e *extension) releaseCommit(event *github.ReleaseEvent) (string, error) {
	if event.GetRelease().GetDraft() {
		return "", nil
	}

	installationID := event.GetInstallation().GetID()
	if installationID == 0 {
		return "", fmt.Errorf("the webhook didn't say which app installation it came from")
	}

	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	// The commits endpoint follows annotated tags through to their commit; the tag's own ref would point at the tag
	// object instead. It takes tags as tags/<name>.
	// https://docs.github.com/en/rest/commits/commits#get-a-commit
	sha, _, err := e.installationClient(installationID).Repositories.GetCommitSHA1(ctx,
		event.GetRepo().GetOwner().GetLogin(), event.GetRepo().GetName(),
		"tags/"+event.GetRelease().GetTagName(), "")
	if err != nil {
		return "", err
	}

	return sha, nil
}

// installationClient returns a client that acts as the given installation of the app, making one the first time
// an installation is seen.
func (e *extension) installationClient(installationID int64) *github.Client {
	e.clientsMu.Lock()
	defer e.clientsMu.Unlock()

	if client, exists := e.clients[installationID]; exists {
		return client
	}

	transport := ghinstallation.NewFromAppsTransport(e.appTransport, installationID)
	client := github.NewClient(&http.Client{Transport: transport})
	e.clients[installationID] = client
	return client
}

// matchSubscriptions returns all subscriptions with the proper event/repo/action combination.
// Action could be an empty string; if so just the event will be matched.
func (e *extension) matchSubscriptions(event, repo, action string) []pipelineSubscription {
	repoMap := map[string][]pipelineSubscription{}

	// 'pull_request' is a special case since the event type is a specially created one by Gofer.
	// Since 'pull_request_with_check' also operates on
	if event == "pull_request" {
		pullRequestWithCheckRepos := e.subscriptions["pull_request_with_check"]
		pullRequestRepos := e.subscriptions["pull_request"]

		for key, value := range pullRequestWithCheckRepos {
			repoMap[key] = value
		}

		for key, value := range pullRequestRepos {
			repoMap[key] = value
		}
	} else {
		repoMapTemp, exists := e.subscriptions[event]
		if !exists {
			return []pipelineSubscription{}
		}

		repoMap = repoMapTemp
	}

	subscriptions, exists := repoMap[repo]
	if !exists {
		return []pipelineSubscription{}
	}

	if action == "" {
		return subscriptions
	}

	matchedSubscriptions := []pipelineSubscription{}

	for _, subscription := range subscriptions {
		// If the special 'any' action exists that means we match for any action given
		_, exists := subscription.actions["any"]
		if exists {
			matchedSubscriptions = append(matchedSubscriptions, subscription)
			continue
		}

		// Else we just simply check for the normal action
		action = strings.ToLower(action)
		_, exists = subscription.actions[action]
		if exists {
			matchedSubscriptions = append(matchedSubscriptions, subscription)
		}
	}

	return matchedSubscriptions
}

func (e *extension) Subscribe(_ context.Context, request extsdk.SubscriptionRequest) *extsdk.HttpError {
	eventStr, exists := request.PipelineSubscriptionParams[ParameterEventFilter]
	if !exists {
		return &extsdk.HttpError{
			Message: fmt.Sprintf("could not find required pipeline subscription parameter %q; received params: %+v",
				ParameterEventFilter, request.PipelineSubscriptionParams),
			StatusCode: http.StatusBadRequest,
		}
	}

	event, actions := parseEventFilter(eventStr)

	_, exists = eventSet[event]
	if !exists {
		return &extsdk.HttpError{
			Message:    fmt.Sprintf("event %q unknown; event names can be gleaned from github documentation:  https://docs.github.com/en/actions/using-workflows/events-that-trigger-workflows", ParameterEventFilter),
			StatusCode: http.StatusBadRequest,
		}
	}

	repo, exists := request.PipelineSubscriptionParams[ParameterRepository]
	if !exists {
		return &extsdk.HttpError{
			Message:    fmt.Sprintf("could not find required configuration parameter %q", ParameterRepository),
			StatusCode: http.StatusBadRequest,
		}
	}

	event = strings.TrimSpace(event)
	_, exists = e.subscriptions[event]
	if !exists {
		e.subscriptions[event] = map[string][]pipelineSubscription{
			repo: {},
		}
	}

	actionMap := map[string]struct{}{}

	for _, action := range actions {
		normalizedAction := strings.ToLower(action)
		actionMap[normalizedAction] = struct{}{}
	}

	// If the action map is empty we want to instead use a special indicator that we should match any action for the event.
	if len(actionMap) == 0 {
		actionMap["any"] = struct{}{}
	}

	e.subscriptions[event][repo] = append(e.subscriptions[event][repo], pipelineSubscription{
		eventFilter:    eventStr,
		event:          event,
		actions:        actionMap,
		repository:     repo,
		extensionLabel: request.PipelineSubscriptionId,
		pipeline:       request.PipelineId,
		namespace:      request.NamespaceId,
	})

	log.Debug().Str("extension_label", request.PipelineSubscriptionId).Str("pipeline_id", request.PipelineId).
		Str("namespace_id", request.NamespaceId).Msg("subscribed pipeline")
	return nil
}

func (e *extension) Unsubscribe(_ context.Context, request extsdk.UnsubscriptionRequest) *extsdk.HttpError {
	for event, repoMap := range e.subscriptions {
		for repo, subscriptions := range repoMap {
			for index, sub := range subscriptions {
				if sub.extensionLabel == request.PipelineSubscriptionId &&
					sub.namespace == request.NamespaceId &&
					sub.pipeline == request.PipelineId {
					e.subscriptions[event][repo] = append(subscriptions[:index], subscriptions[index+1:]...)
					return nil
				}
			}
		}
	}

	log.Debug().Str("extension_label", request.PipelineSubscriptionId).Str("pipeline_id", request.PipelineId).
		Str("namespace_id", request.NamespaceId).Msg("unsubscribed pipeline")
	return nil
}

var documentation = extsdk.Documentation{
	Body: "You can find more information on this extension at the official Gofer docs site: https://gofer.clintjedwards.com/docs/ref/extensions/provided/github.html",
	PipelineSubscriptionParams: []extsdk.Parameter{
		{
			Key: ParameterEventFilter,
			Documentation: "The event/action combination the pipeline will be triggered upon. It's presented in" +
				" the form: <event>/<action>,<action2>... For events that do not have actions or if you simply want to trigger on any" +
				" action, just putting the <event> wil suffice. To be clear if you don't include actions on an event that has multiple," +
				" Gofer will be triggered on any action. you can find a list of events and their actions here(Actions listed as 'activity type'):" +
				" https://docs.github.com/en/actions/using-workflows/events-that-trigger-workflows.",
			Required: true,
		},
		{
			Key: ParameterRepository,
			Documentation: "The repository the pipeline will be alerted for. The format is <organization>/<repository>" +
				" Ex: clintjedwards/gofer",
			Required: true,
		},
	},
	ConfigParams: []extsdk.Parameter{
		{
			Key:           configAppID,
			Documentation: "The Github app's ID, shown on the app's settings page.",
			Required:      true,
		},
		{
			Key: configAppKey,
			Documentation: "The Github app's private key in PEM format, exactly as Github gives it to you." +
				" See: https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/managing-private-keys-for-github-apps",
			Required: true,
			Secret:   true,
		},
		{
			Key: configAppWebhookSecret,
			Documentation: "The webhook secret set on the Github app. Gofer uses it to verify that webhooks really came" +
				" from Github. It should be a long, random string.",
			Required: true,
			Secret:   true,
		},
		{
			Key: configGoferURL,
			Documentation: "Where people reach Gofer's web UI, like https://gofer.example.com. When set, each check" +
				" run links to its run's page in Gofer. When not, check runs have no link.",
			Required: false,
		},
		{
			Key: configCheckPollSeconds,
			Documentation: "How often, in seconds, the extension checks on a run to keep its Github check up to date." +
				" Checking only calls Gofer; Github is only called when something about the check changed, so this" +
				" doesn't affect Github's rate limits.",
			Required: false,
			Default:  "5",
		},
	},
}

func (e *extension) Debug(_ context.Context) extsdk.DebugResponse {
	registeredMap := map[string]struct{}{}
	for _, repoMap := range e.subscriptions {
		for _, subList := range repoMap {
			for _, sub := range subList {
				registeredMap[fmt.Sprintf("%s/%s", sub.namespace, sub.pipeline)] = struct{}{}
			}
		}
	}

	registeredList := []string{}
	for key := range registeredMap {
		registeredList = append(registeredList, key)
	}

	config, _ := extsdk.GetExtensionSystemConfig()

	debug := struct {
		RegisteredPipelines []string `json:"registered_pipelines"`
		Config              extsdk.ExtensionSystemConfig
	}{
		RegisteredPipelines: registeredList,
		Config:              config,
	}

	data, jsonErr := json.Marshal(debug)
	if jsonErr != nil {
		log.Error().Err(jsonErr).Msg("Could not serialize response for debug endpoint")
	}

	return extsdk.DebugResponse{
		Info: string(data),
	}
}

func (e *extension) Shutdown(_ context.Context) {}

func (e *extension) ExternalEvent(_ context.Context, request extsdk.ExternalEventRequest) *extsdk.HttpError {
	log.Debug().Msg("processing new webhook event")

	// Reconstruct the http.Request object
	req, err := http.NewRequest("POST", "https://github.com", bytes.NewReader(request.Body))
	if err != nil {
		return &extsdk.HttpError{
			StatusCode: http.StatusBadRequest,
			Message:    fmt.Sprintf("Could not serialize external request: %v", err),
		}
	}

	for key, value := range request.Headers {
		req.Header.Set(key, value)
	}

	rawPayload, err := github.ValidatePayload(req, []byte(e.webhookSecret))
	if err != nil {
		return &extsdk.HttpError{
			StatusCode: http.StatusBadRequest,
			Message:    fmt.Sprintf("Could not validate external request payload; this may be an auth error: %v", err),
		}
	}

	parsedPayload, err := github.ParseWebHook(github.WebHookType(req), rawPayload)
	if err != nil {
		return &extsdk.HttpError{
			StatusCode: http.StatusBadRequest,
			Message:    fmt.Sprintf("Could not parse external request payload: %v", err),
		}
	}

	// Github sends a ping when a webhook is created, and again whenever someone redelivers it from the app's
	// settings, which makes it the easy way to check that webhooks reach the extension.
	if ping, ok := parsedPayload.(*github.PingEvent); ok {
		log.Info().Int64("hook_id", ping.GetHookID()).Str("zen", ping.GetZen()).
			Msg("received ping from Github; webhooks are reaching the extension")
		return nil
	}

	// These are about checks the extension reported, like someone pressing re-run, rather than something to start
	// runs for.
	switch event := parsedPayload.(type) {
	case *github.CheckRunEvent:
		return e.handleCheckRunEvent(event)
	case *github.CheckSuiteEvent:
		return e.handleCheckSuiteEvent(event)
	}

	if event, ok := parsedPayload.(*github.PullRequestEvent); ok && !fromSameRepository(event) {
		log.Info().Str("repository", event.GetRepo().GetFullName()).Int("pull_request", event.GetNumber()).
			Str("head_repository", event.GetPullRequest().GetHead().GetRepo().GetFullName()).
			Msg("ignoring pull request from a fork; only pull requests from branches in the repository start runs")
		return nil
	}

	// Deleting a branch or tag is sent as a push with no commits, so there's nothing to build.
	if event, ok := parsedPayload.(*github.PushEvent); ok && event.GetDeleted() {
		log.Debug().Str("repository", event.GetRepo().GetFullName()).Str("ref", event.GetRef()).
			Msg("ignoring push that deleted a ref")
		return nil
	}

	handler, exists := handlers[github.WebHookType(req)]
	if !exists {
		// We don't return this as an error, because it is not an error on the Github side.
		// Instead we just log that we've received it and we move along.
		log.Debug().Str("event", github.WebHookType(req)).Msg("event type not supported")
		return nil
	}

	repo, action, metadata, err := handler(parsedPayload)
	if err != nil {
		return &extsdk.HttpError{
			StatusCode: http.StatusBadRequest,
			Message:    fmt.Sprintf("Could not process external request: %v", err),
		}
	}

	subscriptions := e.matchSubscriptions(github.WebHookType(req), repo, action)
	if len(subscriptions) == 0 {
		return nil
	}

	if event, ok := parsedPayload.(*github.ReleaseEvent); ok {
		sha, err := e.releaseCommit(event)
		if err != nil {
			// Building a release from the wrong commit is worse than not building it. Failing the delivery shows it
			// as failed on the app's Advanced page, where it can be redelivered once Github is reachable again.
			log.Error().Err(err).Str("repository", repo).Str("tag", event.GetRelease().GetTagName()).
				Msg("could not look up the commit for a release; not starting runs for it")
			return &extsdk.HttpError{
				StatusCode: http.StatusBadGateway,
				Message:    fmt.Sprintf("Could not look up the commit for release tag: %v", err),
			}
		}

		metadata["GOFER_EXTENSION_GITHUB_SHA"] = sha
	}

	for _, sub := range subscriptions {
		log := log.With().Str("namespace_id", sub.namespace).Str("pipeline_id", sub.pipeline).
			Str("pipeline_subscription_id", sub.extensionLabel).Logger()

		runID, err := e.startRun(sub, metadata)
		if err != nil {
			log.Error().Err(err).Msg("could not start new run")
			continue
		}

		log.Debug().Uint64("run_id", runID).Msg("started new run for github webhook")

		// Special case for pipeline subscriptions that are 'pull_request_with_check' since they need special reporting.
		if sub.event == "pull_request_with_check" {
			// We don't check for ok here because it is already checked by the handlers func.
			event := parsedPayload.(*github.PullRequestEvent)

			go e.reportRunToGithubAPI(sub, pullRequestCheckTarget(event), runID)
		}
	}

	return nil
}

// startRun starts a run of the subscription's pipeline and returns its ID.
func (e *extension) startRun(sub pipelineSubscription, variables map[string]string) (uint64, error) {
	client, err := sdk.NewClientWithHeaders(e.config.GoferHost, e.config.Secret, sdk.GoferAPIVersion0)
	if err != nil {
		return 0, err
	}

	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	started := struct {
		Run struct {
			RunID uint64 `json:"run_id"`
		} `json:"run"`
	}{}

	resp, err := client.StartRun(ctx, sub.namespace, sub.pipeline, sdk.StartRunRequest{Variables: variables})
	if err := decodeGoferResponse(resp, err, &started); err != nil {
		return 0, err
	}

	return started.Run.RunID, nil
}

func main() {
	extsdk.Run(documentation, func() extsdk.ExtensionServiceInterface {
		return newExtension()
	})
}
