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
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/bradleyfalzon/ghinstallation/v2"
	sdk "github.com/clintjedwards/gofer/sdk/go"
	extsdk "github.com/clintjedwards/gofer/sdk/go/extensions"
	"github.com/google/go-github/v93/github"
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

	// Acts as the app itself rather than one of its installations, which is what making installation tokens takes.
	appClient *github.Client

	// Installation clients by installation ID. They're kept because each one caches its installation token, which
	// is good for an hour; making a new client per event would mint a new token every time.
	clientsMu sync.Mutex
	clients   map[int64]*github.Client

	// Subscriptions by repository, as filed by repoKey.
	//
	// Gofer can add and remove subscriptions while webhooks are being handled, so it's only touched while holding
	// subscriptionsMu.
	subscriptionsMu sync.RWMutex
	subscriptions   map[string][]pipelineSubscription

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
		log.Fatal().Str("env_var", configAppWebhookSecret).Msg("could not find required env var")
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
		appClient:         newGithubClient(appTransport),
		clients:           map[int64]*github.Client{},
		config:            config,
		subscriptions:     map[string][]pipelineSubscription{},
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
		// One subscription the extension no longer accepts, like one made before a setting was renamed, shouldn't
		// stop every other pipeline from running.
		if err != nil {
			log.Error().Str("namespace_id", subscription.NamespaceId).Str("pipeline_id", subscription.PipelineId).
				Str("pipeline_subscription_id", subscription.SubscriptionId).Str("err", err.Message).
				Msg("skipping subscription whose settings aren't valid; it won't start runs until it's removed and " +
					"subscribed again with valid settings")
		}
	}

	go extension.resumeTrackedChecks()

	return extension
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
	client := newGithubClient(appTransport)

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

	for _, event := range supportedEvents {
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

// newGithubClient makes a Github API client that authenticates with the given transport, like the app's own or one
// of its installations'.
func newGithubClient(transport http.RoundTripper) *github.Client {
	client, err := github.NewClient(github.WithTransport(transport))
	if err != nil {
		// NewClient only fails on an option it can't use, and a transport is always usable, so this would mean
		// go-github changed what it checks.
		panic(fmt.Sprintf("could not make Github client: %v", err))
	}

	return client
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
	client := newGithubClient(transport)
	e.clients[installationID] = client
	return client
}

var documentation = extsdk.Documentation{
	Body: "You can find more information on this extension at the official Gofer docs site: https://gofer.clintjedwards.com/docs/ref/extensions/provided/github/index.html",
	PipelineSubscriptionParams: []extsdk.Parameter{
		{
			Key:           ParameterRepository,
			Documentation: "The repository to start runs for, like clintjedwards/gofer.",
			Required:      true,
		},
		{
			Key: ParameterEvents,
			Documentation: "Which events start runs, as a comma separated list of push, pull_request, and release." +
				" Pull requests from forks never start runs.",
			Required: true,
		},
		{
			Key: ParameterBranches,
			Documentation: "Only start runs for pushes to these branches, and pull requests opened against them, as" +
				" a comma separated list of patterns like main,release/*. Setting only this means pushes of tags" +
				" don't start runs. Left unset, every branch does.",
		},
		{
			Key: ParameterTags,
			Documentation: "Only start runs for pushes of these tags, as a comma separated list of patterns like v*." +
				" Setting only this means pushes to branches don't start runs. Left unset, every tag does.",
		},
		{
			Key: ParameterPaths,
			Documentation: "Only start runs for pushes and pull requests that change a file matching these, as a" +
				" comma separated list of patterns like src/**,!src/docs/**. A pattern starting with ! excludes" +
				" files instead. Releases ignore this. Left unset, any change does.",
		},
		{
			Key: ParameterPullRequestActions,
			Documentation: "Which pull request actions start runs, as a comma separated list like opened,labeled." +
				" Defaults to the ones that change the pull request's code.",
			Default: strings.Join(defaultPullRequestActions, ","),
		},
		{
			Key:           ParameterReleaseActions,
			Documentation: "Which release actions start runs, as a comma separated list like published,edited.",
			Default:       strings.Join(defaultReleaseActions, ","),
		},
		{
			Key: ParameterReportChecks,
			Documentation: "Whether each run is reported to Github as a check on the commit it ran for, which" +
				" shows on pull requests and in the commit history. Set to true or false.",
			Default: "true",
		},
		{
			Key: ParameterCancelSuperseded,
			Documentation: "Whether a new run cancels this subscription's unfinished runs for the same pull" +
				" request or branch, like the run for a pull request's previous commit. Set to true or false." +
				" Left unset, pull requests cancel them and pushes don't, since a push to a branch like main" +
				" might be deploying.",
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
	e.subscriptionsMu.RLock()
	for _, subList := range e.subscriptions {
		for _, sub := range subList {
			registeredMap[fmt.Sprintf("%s/%s", sub.namespace, sub.pipeline)] = struct{}{}
		}
	}
	e.subscriptionsMu.RUnlock()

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

	var event *webhookEvent
	switch payload := parsedPayload.(type) {
	case *github.PushEvent:
		event = pushEvent(payload)
	case *github.PullRequestEvent:
		event = pullRequestEvent(payload)
	case *github.ReleaseEvent:
		event = releaseEvent(payload)
	default:
		// Not an error on Github's side, since the app can be subscribed to events the extension doesn't use.
		log.Debug().Str("event", github.WebHookType(req)).Msg("event type not supported")
		return nil
	}

	subscriptions := e.filterByPaths(e.matchSubscriptions(event), event)
	if len(subscriptions) == 0 {
		return nil
	}

	// One token covers every run the event starts, since they're all for the same repository.
	secretVariables := e.runSecretVariables(event.target.installationID, event.repositoryID)

	if release, ok := parsedPayload.(*github.ReleaseEvent); ok {
		sha, err := e.releaseCommit(release)
		if err != nil {
			// Building a release from the wrong commit is worse than not building it. Failing the delivery shows it
			// as failed on the app's Advanced page, where it can be redelivered once Github is reachable again.
			log.Error().Err(err).Str("repository", event.repository).Str("tag", release.GetRelease().GetTagName()).
				Msg("could not look up the commit for a release; not starting runs for it")
			return &extsdk.HttpError{
				StatusCode: http.StatusBadGateway,
				Message:    fmt.Sprintf("Could not look up the commit for release tag: %v", err),
			}
		}

		event.variables["GOFER_EXTENSION_GITHUB_SHA"] = sha
		event.target.headSHA = sha
	}

	for _, sub := range subscriptions {
		log := log.With().Str("namespace_id", sub.namespace).Str("pipeline_id", sub.pipeline).
			Str("pipeline_subscription_id", sub.extensionLabel).Logger()

		// Each subscription's run says which subscription started it, which is also how a later run finds the ones
		// it replaces.
		variables := maps.Clone(event.variables)
		variables["GOFER_EXTENSION_GITHUB_SUBSCRIPTION"] = sub.extensionLabel

		runID, err := e.startRun(sub, variables, secretVariables)
		if err != nil {
			log.Error().Err(err).Msg("could not start new run")
			continue
		}

		log.Debug().Uint64("run_id", runID).Msg("started new run for github webhook")

		if sub.cancelsSuperseded(event.kind) {
			go e.cancelSupersededRuns(sub, runID, variables)
		}

		// A draft release has no commit to put a check on.
		if sub.reportChecks && event.target.headSHA != "" {
			go e.reportRunToGithubAPI(sub, event.target, runID)
		}
	}

	return nil
}

// startRun starts a run of the subscription's pipeline and returns its ID. Secret variables reach the run's tasks
// like any other, but Gofer never stores or shows their values.
func (e *extension) startRun(sub pipelineSubscription, variables, secretVariables map[string]string) (uint64,
	error,
) {
	client, err := e.goferClient()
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

	resp, err := client.StartRun(ctx, sub.namespace, sub.pipeline, sdk.StartRunRequest{
		Variables:       variables,
		SecretVariables: &secretVariables,
	})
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
