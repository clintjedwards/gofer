package main

// Reports Gofer runs to Github as check runs on the commit they ran for, kept up to date from queued until the run
// finishes.

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"time"
	"unicode/utf8"

	sdk "github.com/clintjedwards/gofer/sdk/go"
	extsdk "github.com/clintjedwards/gofer/sdk/go/extensions"
	"github.com/coder/websocket"
	"github.com/google/go-github/v58/github"
	"github.com/rs/zerolog/log"
)

const (
	// How many lines from the end of a failed task's output go in its check.
	logTailLines = 50

	// How many failed tasks get their output included. Each one is a separate request to Gofer, and past a handful
	// the check is too long to read anyway.
	maxFailedTaskLogs = 10

	// Github caps a check run's output text at 65535 characters. This leaves room for the headings around each log.
	// https://docs.github.com/en/rest/checks/runs#update-a-check-run
	maxCheckTextBytes = 60000

	// How long to wait for a task's output. Right as a run finishes, its last task's log can still be being written,
	// and Gofer's log stream waits for the end of it.
	logTailTimeout = 10 * time.Second

	// How many times in a row updating a check can fail before the extension gives up on it.
	maxCheckUpdateFailures = 10
)

// The parts of Gofer's runs and task executions that checks need. The SDK's generated types model states and
// statuses as unions that take a call per possible value to read, so these decode them as plain strings instead.
type goferRun struct {
	State   string `json:"state"`
	Status  string `json:"status"`
	Started uint64 `json:"started"`
	Ended   uint64 `json:"ended"`
}

type goferTaskExecution struct {
	TaskID       string `json:"task_id"`
	State        string `json:"state"`
	Status       string `json:"status"`
	Started      uint64 `json:"started"`
	Ended        uint64 `json:"ended"`
	ExitCode     *uint8 `json:"exit_code"`
	StatusReason *struct {
		Description string `json:"description"`
	} `json:"status_reason"`
}

// goferAPIError is a response from Gofer that wasn't a success.
type goferAPIError struct {
	StatusCode int
	Body       string
}

func (e *goferAPIError) Error() string {
	return fmt.Sprintf("Gofer returned %d: %s", e.StatusCode, e.Body)
}

// decodeGoferResponse reads a Gofer API response into v and closes its body.
func decodeGoferResponse(resp *http.Response, err error, v any) error {
	if err != nil {
		return err
	}
	defer resp.Body.Close()

	if resp.StatusCode < 200 || resp.StatusCode > 299 {
		body, _ := io.ReadAll(io.LimitReader(resp.Body, 1024))
		return &goferAPIError{StatusCode: resp.StatusCode, Body: strings.TrimSpace(string(body))}
	}

	if v == nil {
		return nil
	}

	return json.NewDecoder(resp.Body).Decode(v)
}

// checkTarget is the commit a check is reported on, and the app installation that can write to its repository.
type checkTarget struct {
	installationID int64
	owner          string
	repo           string
	headSHA        string
}

// The identifier Github sends back when someone presses the check's cancel button.
const cancelActionID = "cancel"

// checkActions are the buttons a check shows. Github puts a re-run button on finished checks by itself, so the only
// one the extension adds is cancel, while the run is still going.
func checkActions(status string) []*github.CheckRunAction {
	if status == "completed" {
		return []*github.CheckRunAction{}
	}

	// Github caps the label and identifier at 20 characters and the description at 40.
	return []*github.CheckRunAction{{
		Label:       "Cancel run",
		Description: "Stop this run in Gofer",
		Identifier:  cancelActionID,
	}}
}

// checkRunUpdate is an update to a check run that always sends its actions. go-github leaves an empty list of
// actions out of the request, but sending an empty list is the only way to take a button off a check, and a cancel
// button left on a finished check would do nothing when pressed. This field is the one encoding/json uses, since it's
// less deeply nested than the one it shadows.
type checkRunUpdate struct {
	github.UpdateCheckRunOptions
	Actions []*github.CheckRunAction `json:"actions"`
}

func updateCheckRun(client *github.Client, target checkTarget, checkRunID int64, update checkRunUpdate) error {
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	path := fmt.Sprintf("repos/%s/%s/check-runs/%d", target.owner, target.repo, checkRunID)
	req, err := client.NewRequest(http.MethodPatch, path, update)
	if err != nil {
		return err
	}

	_, err = client.Do(ctx, req, nil)
	return err
}

// checkUpdate is what a check run shows. Its fields are all comparable, so the reporter can tell when nothing has
// changed and skip calling Github.
type checkUpdate struct {
	status     string // queued, in_progress, or completed.
	conclusion string // Only set once completed.
	title      string
	summary    string
}

// checkExternalID is stored on each check run so webhooks about the check, like someone clicking re-run, can be
// traced back to the run without the extension keeping track of it.
func checkExternalID(sub pipelineSubscription, runID uint64) string {
	return fmt.Sprintf("%s/%s/%d", sub.namespace, sub.pipeline, runID)
}

// parseCheckExternalID reads back what checkExternalID wrote.
func parseCheckExternalID(id string) (namespace, pipeline string, runID uint64, err error) {
	parts := strings.Split(id, "/")
	if len(parts) == 3 && parts[0] != "" && parts[1] != "" {
		if runID, err := strconv.ParseUint(parts[2], 10, 64); err == nil {
			return parts[0], parts[1], runID, nil
		}
	}

	return "", "", 0, fmt.Errorf("external ID %q isn't one this extension sets", id)
}

// runURL is the run's page in Gofer's web UI. Github shows it as the check's "Details" link. It's nil when the
// operator hasn't set gofer_url, since the address the extension reaches Gofer at is on the container network and
// nobody on Github can open it.
func (e *extension) runURL(sub pipelineSubscription, runID uint64) *string {
	if e.goferURL == "" {
		return nil
	}

	query := url.Values{
		"namespace": {sub.namespace},
		"pipeline":  {sub.pipeline},
		"run":       {strconv.FormatUint(runID, 10)},
	}
	return github.String(fmt.Sprintf("%s/run.html?%s", e.goferURL, query.Encode()))
}

// reportRunToGithubAPI creates a check run on a commit for a Gofer run, then follows the run until it finishes.
func (e *extension) reportRunToGithubAPI(sub pipelineSubscription, target checkTarget, runID uint64) {
	log := log.With().Str("namespace_id", sub.namespace).Str("pipeline_id", sub.pipeline).
		Str("pipeline_subscription_id", sub.extensionLabel).Uint64("run_id", runID).Logger()

	// Github includes the installation in every webhook it sends to an app, so this is only missing if the webhook
	// was set up on the repository by hand instead of on the app.
	if target.installationID == 0 {
		log.Error().Msg("could not report run to Github; the webhook didn't say which app installation it came " +
			"from. Make sure the webhook is the one set on the Github app, not one added to the repository")
		return
	}

	queued := buildCheckUpdate(sub, runID, goferRun{State: "pending"}, nil)

	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	checkRun, _, err := e.installationClient(target.installationID).Checks.CreateCheckRun(ctx, target.owner,
		target.repo, github.CreateCheckRunOptions{
			Name:       sub.extensionLabel,
			HeadSHA:    target.headSHA,
			DetailsURL: e.runURL(sub, runID),
			ExternalID: github.String(checkExternalID(sub, runID)),
			Status:     github.String(queued.status),
			Output: &github.CheckRunOutput{
				Title:   github.String(queued.title),
				Summary: github.String(queued.summary),
			},
			Actions: checkActions(queued.status),
		})
	cancel()
	if err != nil {
		log.Error().Err(err).Msg("could not create check run")
		return
	}

	check := trackedCheck{
		Namespace:      sub.namespace,
		Pipeline:       sub.pipeline,
		Subscription:   sub.extensionLabel,
		RunID:          runID,
		CheckRunID:     checkRun.GetID(),
		InstallationID: target.installationID,
		Owner:          target.owner,
		Repo:           target.repo,
		HeadSHA:        target.headSHA,
	}

	if err := e.saveTrackedCheck(check); err != nil {
		log.Warn().Err(err).Msg("could not save the check to the extension's object store; if the extension " +
			"restarts before the run finishes, the check will stay in progress")
	}

	e.followCheck(check)
}

// followCheck keeps a check run up to date with its Gofer run until the run finishes, then stops tracking it. It
// checks on the run every check_poll_interval_seconds but only calls Github when what the check shows has changed,
// which is a handful of times per run, so how often it checks doesn't count against Github's rate limits.
func (e *extension) followCheck(check trackedCheck) {
	sub := check.subscription()
	target := check.target()
	runID := check.RunID

	log := log.With().Str("namespace_id", sub.namespace).Str("pipeline_id", sub.pipeline).
		Str("pipeline_subscription_id", sub.extensionLabel).Uint64("run_id", runID).Logger()

	// Every way this ends, finished or given up on, is one a restart shouldn't pick back up.
	defer func() {
		if err := e.deleteTrackedCheck(check); err != nil {
			log.Warn().Err(err).Msg("could not remove a finished check from the extension's object store")
		}
	}()

	client := e.installationClient(target.installationID)

	goferClient, err := e.goferClient()
	if err != nil {
		log.Error().Err(err).Msg("could not establish Gofer client")
		return
	}

	// What the check was created with. A check picked back up after a restart may have moved on since, which just
	// means the first poll sends an update that changes nothing.
	last := buildCheckUpdate(sub, runID, goferRun{State: "pending"}, nil)

	ticker := time.NewTicker(e.checkPollInterval)
	defer ticker.Stop()

	// Once the run is over, the final update is worked out once and kept, so a failed call to Github retries the
	// same thing instead of fetching every failed task's output again.
	var final *checkUpdate
	finalText := ""
	completedAt := time.Now()
	failures := 0

	for range ticker.C {
		update := last
		if final != nil {
			update = *final
		} else {
			run, tasks, err := fetchRun(goferClient, sub, runID)
			var apiErr *goferAPIError

			switch {
			case errors.As(err, &apiErr) && apiErr.StatusCode == http.StatusNotFound:
				// The run was deleted, probably along with its pipeline. A check left in progress forever would
				// keep a pull request that requires it from ever merging, so it has to be finished somehow.
				update = checkUpdate{
					status:     "completed",
					conclusion: "cancelled",
					title:      fmt.Sprintf("Run #%d no longer exists", runID),
					summary:    "Gofer no longer has this run; its pipeline may have been deleted.",
				}
				final = &update
			case err != nil:
				log.Error().Err(err).Msg("could not check on run; trying again")
				continue
			default:
				update = buildCheckUpdate(sub, runID, run, tasks)

				if run.State == "complete" {
					// Read again rather than using what this started with, since the run that replaced this one
					// started after it.
					if run.Status == "cancelled" {
						if saved, exists, err := e.loadTrackedCheck(sub.namespace, sub.pipeline, runID); err == nil &&
							exists && saved.SupersededBy != 0 {
							update.title = fmt.Sprintf("Run #%d was cancelled; run #%d replaced it", runID,
								saved.SupersededBy)
						}
					}

					finalText = e.failedTaskLogs(sub, runID, tasks)
					completedAt = time.UnixMilli(int64(run.Ended))
					final = &update
				} else if update == last {
					continue
				}
			}
		}

		opts := checkRunUpdate{
			UpdateCheckRunOptions: github.UpdateCheckRunOptions{
				Name:   sub.extensionLabel,
				Status: github.String(update.status),
				Output: &github.CheckRunOutput{
					Title:   github.String(update.title),
					Summary: github.String(update.summary),
				},
			},
			Actions: checkActions(update.status),
		}

		if final != nil {
			opts.Conclusion = github.String(update.conclusion)
			opts.CompletedAt = &github.Timestamp{Time: completedAt}
			if finalText != "" {
				opts.Output.Text = github.String(finalText)
			}
		}

		if err := updateCheckRun(client, target, check.CheckRunID, opts); err != nil {
			failures++
			if failures >= maxCheckUpdateFailures {
				log.Error().Err(err).Int("attempts", failures).Msg("could not update check run; giving up on it")
				return
			}

			log.Warn().Err(err).Msg("could not update check run; trying again")
			continue
		}

		failures = 0
		last = update

		if final != nil {
			return
		}
	}
}

// handleCheckRunEvent handles the buttons on checks the extension reported. Github only sends these for check runs
// the app created itself, and only shows the buttons to people with write access to the repository.
func (e *extension) handleCheckRunEvent(event *github.CheckRunEvent) *extsdk.HttpError {
	switch event.GetAction() {
	case "rerequested":
		return e.rerunCheck(event.GetInstallation().GetID(), event.GetRepo(), event.GetCheckRun(),
			event.GetSender().GetLogin())
	case "requested_action":
		if event.RequestedAction == nil || event.RequestedAction.Identifier != cancelActionID {
			return nil
		}

		return e.cancelCheck(event.GetRepo(), event.GetCheckRun(), event.GetSender().GetLogin())
	default:
		// Github also sends an event whenever a check is created or finishes, including the extension's own.
		return nil
	}
}

// handleCheckSuiteEvent handles "Re-run all checks", which Github sends for the whole suite of checks on a commit
// rather than for each check, so the extension finds its own checks in the suite and re-runs each of them.
func (e *extension) handleCheckSuiteEvent(event *github.CheckSuiteEvent) *extsdk.HttpError {
	if event.GetAction() != "rerequested" {
		return nil
	}

	installationID := event.GetInstallation().GetID()
	client := e.installationClient(installationID)

	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	// By default Github only lists the latest check with each name, which is the one to re-run. Each one is a
	// subscription, so a page of 100 covers any reasonable number of them.
	results, _, err := client.Checks.ListCheckRunsCheckSuite(ctx, event.GetRepo().GetOwner().GetLogin(),
		event.GetRepo().GetName(), event.GetCheckSuite().GetID(), &github.ListCheckRunsOptions{
			AppID:       github.Int64(e.appID),
			ListOptions: github.ListOptions{PerPage: 100},
		})
	if err != nil {
		log.Error().Err(err).Msg("could not list the checks to re-run")
		return &extsdk.HttpError{
			StatusCode: http.StatusBadGateway,
			Message:    fmt.Sprintf("Could not list the checks to re-run: %v", err),
		}
	}

	for _, checkRun := range results.CheckRuns {
		// Each check is its own pipeline, so one that can't be re-run shouldn't stop the others.
		_ = e.rerunCheck(installationID, event.GetRepo(), checkRun, event.GetSender().GetLogin())
	}

	return nil
}

// checkSubscription finds the run and subscription a check was reported for, from the check's external ID.
//
// The subscription has to still exist, and be for the repository the check is in, before anything acts on a check.
// Otherwise a check left over from a subscription that's since been removed could still start runs of its pipeline.
func (e *extension) checkSubscription(repo *github.Repository, checkRun *github.CheckRun) (pipelineSubscription,
	uint64, error,
) {
	// Github only sends these for the app's own checks; this makes sure of it before trusting the external ID.
	if checkRun.GetApp().GetID() != e.appID {
		return pipelineSubscription{}, 0, fmt.Errorf("check %q wasn't created by this app", checkRun.GetName())
	}

	namespace, pipeline, runID, err := parseCheckExternalID(checkRun.GetExternalID())
	if err != nil {
		return pipelineSubscription{}, 0, fmt.Errorf("check %q: %w", checkRun.GetName(), err)
	}

	e.subscriptionsMu.RLock()
	defer e.subscriptionsMu.RUnlock()

	for _, sub := range e.subscriptions[repoKey(repo.GetFullName())] {
		if sub.namespace == namespace && sub.pipeline == pipeline && sub.extensionLabel == checkRun.GetName() {
			return sub, runID, nil
		}
	}

	return pipelineSubscription{}, 0, fmt.Errorf("pipeline %s/%s no longer has subscription %q for %s",
		namespace, pipeline, checkRun.GetName(), repo.GetFullName())
}

// rerunCheck starts a new run with the same variables as the check's run, on the same commit, and reports it as a
// new check. Github shows the newest check with a name on the commit, so it takes the old one's place.
func (e *extension) rerunCheck(installationID int64, repo *github.Repository, checkRun *github.CheckRun,
	requestedBy string,
) *extsdk.HttpError {
	sub, oldRunID, err := e.checkSubscription(repo, checkRun)
	if err != nil {
		log.Warn().Err(err).Msg("not re-running check")
		return nil
	}

	log := log.With().Str("namespace_id", sub.namespace).Str("pipeline_id", sub.pipeline).
		Str("pipeline_subscription_id", sub.extensionLabel).Uint64("rerun_of", oldRunID).
		Str("requested_by", requestedBy).Logger()

	variables, err := e.runVariables(sub, oldRunID)
	if err != nil {
		log.Error().Err(err).Msg("could not get the variables of the run to re-run")
		return &extsdk.HttpError{StatusCode: http.StatusBadGateway, Message: err.Error()}
	}

	// The old run's token is gone, and would have expired by now anyway, so the new run gets its own.
	runID, err := e.startRun(sub, variables, e.runSecretVariables(installationID, repo.GetID()))
	if err != nil {
		log.Error().Err(err).Msg("could not start a new run for a re-run check")
		return &extsdk.HttpError{StatusCode: http.StatusBadGateway, Message: err.Error()}
	}

	log.Info().Uint64("run_id", runID).Msg("re-running check")

	go e.reportRunToGithubAPI(sub, checkTarget{
		installationID: installationID,
		owner:          repo.GetOwner().GetLogin(),
		repo:           repo.GetName(),
		headSHA:        checkRun.GetHeadSHA(),
	}, runID)

	return nil
}

// runVariables returns the variables a run was started with. These are the ones the extension passed when it
// started it, like GOFER_EXTENSION_GITHUB_SHA; Gofer's own variables are set again for every run. References to the
// run's secret variables are left out, since those values are gone once a run ends; whatever re-runs it passes in
// new ones.
func (e *extension) runVariables(sub pipelineSubscription, runID uint64) (map[string]string, error) {
	client, err := e.goferClient()
	if err != nil {
		return nil, err
	}

	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	run := struct {
		Run struct {
			Variables []struct {
				Key    string `json:"key"`
				Value  string `json:"value"`
				Source string `json:"source"`
			} `json:"variables"`
		} `json:"run"`
	}{}

	resp, err := client.GetRun(ctx, sub.namespace, sub.pipeline, runID)
	if err := decodeGoferResponse(resp, err, &run); err != nil {
		return nil, fmt.Errorf("could not get run %d: %w", runID, err)
	}

	variables := map[string]string{}
	for _, variable := range run.Run.Variables {
		if variable.Source == "run_options" && !isRunSecretReference(variable.Value) {
			variables[variable.Key] = variable.Value
		}
	}

	return variables, nil
}

// cancelCheck cancels the run a check was reported for. The check itself is left alone; the extension is still
// following the run and marks the check cancelled once Gofer has stopped it.
func (e *extension) cancelCheck(repo *github.Repository, checkRun *github.CheckRun,
	requestedBy string,
) *extsdk.HttpError {
	sub, runID, err := e.checkSubscription(repo, checkRun)
	if err != nil {
		log.Warn().Err(err).Msg("not cancelling run")
		return nil
	}

	log := log.With().Str("namespace_id", sub.namespace).Str("pipeline_id", sub.pipeline).
		Str("pipeline_subscription_id", sub.extensionLabel).Uint64("run_id", runID).
		Str("requested_by", requestedBy).Logger()

	client, err := e.goferClient()
	if err != nil {
		log.Error().Err(err).Msg("could not establish Gofer client")
		return &extsdk.HttpError{StatusCode: http.StatusInternalServerError, Message: err.Error()}
	}

	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	resp, err := client.CancelRun(ctx, sub.namespace, sub.pipeline, runID)
	if err := decodeGoferResponse(resp, err, nil); err != nil {
		log.Error().Err(err).Msg("could not cancel run")
		return &extsdk.HttpError{StatusCode: http.StatusBadGateway, Message: err.Error()}
	}

	log.Info().Msg("cancelled run from its Github check")
	return nil
}

// fetchRun gets the run and its task executions from Gofer, with the tasks sorted by ID. Keeping them in the same
// order matters; otherwise the task table could reorder itself between checks and look like it changed.
func fetchRun(client *sdk.Client, sub pipelineSubscription, runID uint64) (goferRun, []goferTaskExecution, error) {
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	run := struct {
		Run goferRun `json:"run"`
	}{}
	resp, err := client.GetRun(ctx, sub.namespace, sub.pipeline, runID)
	if err := decodeGoferResponse(resp, err, &run); err != nil {
		return goferRun{}, nil, fmt.Errorf("could not get run: %w", err)
	}

	executions := struct {
		TaskExecutions []goferTaskExecution `json:"task_executions"`
	}{}
	resp, err = client.ListTaskExecutions(ctx, sub.namespace, sub.pipeline, runID, nil)
	if err := decodeGoferResponse(resp, err, &executions); err != nil {
		return goferRun{}, nil, fmt.Errorf("could not list the run's tasks: %w", err)
	}

	slices.SortFunc(executions.TaskExecutions, func(a, b goferTaskExecution) int {
		return strings.Compare(a.TaskID, b.TaskID)
	})

	return run.Run, executions.TaskExecutions, nil
}

// buildCheckUpdate works out what the check should show for where the run is now.
func buildCheckUpdate(sub pipelineSubscription, runID uint64, run goferRun,
	tasks []goferTaskExecution,
) checkUpdate {
	finished := 0
	failed := []string{}
	for _, task := range tasks {
		if task.State == "complete" {
			finished++
		}
		if task.Status == "failed" {
			failed = append(failed, task.TaskID)
		}
	}

	update := checkUpdate{summary: checkSummary(sub, runID, run, tasks)}

	switch run.State {
	case "complete":
		update.status = "completed"
		update.conclusion = checkConclusion(run.Status)

		switch run.Status {
		case "successful":
			update.title = fmt.Sprintf("Run #%d passed in %s", runID, formatDuration(run.Started, run.Ended))
		case "failed":
			update.title = fmt.Sprintf("Run #%d failed", runID)
			if len(failed) > 0 {
				update.title += ": " + listTaskIDs(failed)
			}
		case "cancelled":
			update.title = fmt.Sprintf("Run #%d was cancelled", runID)
		case "skipped":
			update.title = fmt.Sprintf("Run #%d was skipped", runID)
		default:
			update.title = fmt.Sprintf("Run #%d finished without a result", runID)
		}
	case "running":
		update.status = "in_progress"
		update.title = fmt.Sprintf("Run #%d is running: %d of %d tasks done", runID, finished, len(tasks))
	default:
		update.status = "queued"
		update.title = fmt.Sprintf("Run #%d is queued", runID)
	}

	return update
}

// checkConclusion maps a run's status to the conclusion Github shows. Github counts "neutral" and "skipped" as
// passing, which would let a pull request merge without its required check ever really passing, so a skipped run or
// one with no known result is reported as cancelled.
func checkConclusion(status string) string {
	switch status {
	case "successful":
		return "success"
	case "failed":
		return "failure"
	default:
		return "cancelled"
	}
}

// listTaskIDs names the first few tasks, like "test, lint and 3 more". It goes in the check's title, which Github
// shows next to the check on the pull request, so it has to stay short.
func listTaskIDs(ids []string) string {
	const shown = 3
	if len(ids) <= shown {
		return strings.Join(ids, ", ")
	}

	return fmt.Sprintf("%s and %d more", strings.Join(ids[:shown], ", "), len(ids)-shown)
}

func checkSummary(sub pipelineSubscription, runID uint64, run goferRun, tasks []goferTaskExecution) string {
	var b strings.Builder

	fmt.Fprintf(&b, "Run #%d of pipeline `%s` in namespace `%s`, started by subscription `%s`.\n\n",
		runID, sub.pipeline, sub.namespace, sub.extensionLabel)

	if len(tasks) > 0 {
		b.WriteString("| Task | Status | Time |\n| --- | --- | --- |\n")
		for _, task := range tasks {
			fmt.Fprintf(&b, "| `%s` | %s | %s |\n", task.TaskID, taskStatus(task), taskTime(task))
		}
		b.WriteString("\n")
	}

	command := "get"
	if run.Status == "failed" {
		command = "debug"
	}
	fmt.Fprintf(&b, "More details: `gofer run %s %s %d --namespace %s`\n", command, sub.pipeline, runID, sub.namespace)

	return b.String()
}

func taskStatus(task goferTaskExecution) string {
	switch task.State {
	case "complete":
	case "running":
		return "🔄 Running"
	case "processing":
		return "🔄 Preparing"
	default:
		return "⏳ Waiting"
	}

	switch task.Status {
	case "successful":
		return "✅ Passed"
	case "failed":
		if task.ExitCode != nil {
			return fmt.Sprintf("❌ Failed (exit code %d)", *task.ExitCode)
		}
		return "❌ Failed"
	case "cancelled":
		return "⏹️ Cancelled"
	case "skipped":
		return "⏭️ Skipped"
	default:
		return "❔ Unknown"
	}
}

// taskTime is how long a finished task ran. Tasks still going show nothing, since a time that counts up would change
// the check on every poll.
func taskTime(task goferTaskExecution) string {
	if task.State != "complete" || task.Started == 0 {
		return ""
	}

	return formatDuration(task.Started, task.Ended)
}

// formatDuration writes the time between two epoch millisecond timestamps the short way, like "3m 4s".
func formatDuration(startMillis, endMillis uint64) string {
	if endMillis < startMillis {
		return ""
	}

	d := time.Duration(endMillis-startMillis) * time.Millisecond
	switch {
	case d < time.Second:
		return fmt.Sprintf("%dms", d.Milliseconds())
	case d < time.Minute:
		return fmt.Sprintf("%ds", int(d.Seconds()))
	case d < time.Hour:
		return fmt.Sprintf("%dm %ds", int(d.Minutes()), int(d.Seconds())%60)
	default:
		return fmt.Sprintf("%dh %dm", int(d.Hours()), int(d.Minutes())%60)
	}
}

// failedTaskLogs is the check's text: the end of each failed task's output, so people can see what went wrong
// without leaving Github.
func (e *extension) failedTaskLogs(sub pipelineSubscription, runID uint64, tasks []goferTaskExecution) string {
	failed := []goferTaskExecution{}
	for _, task := range tasks {
		if task.Status == "failed" {
			failed = append(failed, task)
		}
	}

	if len(failed) == 0 {
		return ""
	}

	shown := failed[:min(len(failed), maxFailedTaskLogs)]
	budget := maxCheckTextBytes / len(shown)

	var b strings.Builder
	for _, task := range shown {
		var section strings.Builder

		fmt.Fprintf(&section, "### `%s` failed", task.TaskID)
		if task.ExitCode != nil {
			fmt.Fprintf(&section, " with exit code %d", *task.ExitCode)
		}
		section.WriteString("\n\n")

		if task.StatusReason != nil && task.StatusReason.Description != "" {
			fmt.Fprintf(&section, "%s\n\n", truncateStart(task.StatusReason.Description, budget/4))
		}

		lines, err := e.taskLogTail(sub, runID, task.TaskID, logTailLines)
		switch {
		case err != nil:
			fmt.Fprintf(&section, "Couldn't get this task's output: %v\n\n", err)
		case len(lines) == 0:
			section.WriteString("It didn't write any output.\n\n")
		default:
			fmt.Fprintf(&section, "The end of its output:\n\n")
			section.WriteString(codeBlock(fitLines(lines, budget-section.Len()-20)))
		}

		b.WriteString(section.String())
	}

	if len(failed) > len(shown) {
		fmt.Fprintf(&b, "%d more tasks failed. `gofer run debug %s %d --namespace %s` shows all of them.\n",
			len(failed)-len(shown), sub.pipeline, runID, sub.namespace)
	}

	return b.String()
}

// taskLogTail returns up to the last n lines of a finished task's output, with terminal colors removed.
//
// Gofer only serves logs over a websocket, which sends one line per message and closes once it reaches the marker
// Gofer writes at the end of every log. Right as a run finishes, the last task's log can still be being written, so
// whatever arrived before the timeout is used.
func (e *extension) taskLogTail(sub pipelineSubscription, runID uint64, taskID string, n int) ([]string, error) {
	ctx, cancel := context.WithTimeout(context.Background(), logTailTimeout)
	defer cancel()

	// Gofer counts the end of log marker as one of the lines, so this asks for one more.
	logsURL := fmt.Sprintf("%s/api/namespaces/%s/pipelines/%s/runs/%d/tasks/%s/logs?tail=%d",
		strings.TrimRight(e.config.GoferHost, "/"), url.PathEscape(sub.namespace), url.PathEscape(sub.pipeline),
		runID, url.PathEscape(taskID), n+1)

	headers := http.Header{}
	headers.Set("Authorization", "Bearer "+e.config.Secret)
	headers.Set("gofer-api-version", string(sdk.GoferAPIVersion0))

	conn, _, err := websocket.Dial(ctx, logsURL, &websocket.DialOptions{HTTPHeader: headers})
	if err != nil {
		return nil, err
	}
	defer conn.CloseNow()

	// The default limit is 32KB per message, and a single line of output can be longer than that.
	conn.SetReadLimit(1 << 20)

	lines := []string{}
	for {
		_, message, err := conn.Read(ctx)
		if err != nil {
			if websocket.CloseStatus(err) == websocket.StatusNormalClosure {
				break
			}

			if ctx.Err() != nil && len(lines) > 0 {
				break
			}

			var closeErr websocket.CloseError
			if errors.As(err, &closeErr) && closeErr.Reason != "" {
				return nil, errors.New(closeErr.Reason)
			}

			return nil, err
		}

		lines = append(lines, cleanLogLine(string(message)))
	}

	if len(lines) > n {
		lines = lines[len(lines)-n:]
	}

	return lines, nil
}

// Matches terminal escape codes like colors and cursor movement, which Github would show as junk.
var terminalEscape = regexp.MustCompile(`\x1b\[[0-9;?]*[ -/]*[@-~]`)

// cleanLogLine makes a line of output readable outside a terminal. Besides colors, progress bars redraw a line by
// writing a carriage return and starting over, so only what comes after the last one is what was left on screen.
func cleanLogLine(line string) string {
	line = strings.TrimRight(line, "\r\n")
	if index := strings.LastIndex(line, "\r"); index != -1 {
		line = line[index+1:]
	}

	return terminalEscape.ReplaceAllString(line, "")
}

// fitLines keeps the last lines that fit within maxBytes, since the end of the output is usually where the error is.
func fitLines(lines []string, maxBytes int) []string {
	total := 0
	for i := len(lines) - 1; i >= 0; i-- {
		total += len(lines[i]) + 1
		if total > maxBytes {
			if i == len(lines)-1 {
				return []string{truncateStart(lines[i], maxBytes)}
			}
			return lines[i+1:]
		}
	}

	return lines
}

// truncateStart cuts the start off s so it fits within maxBytes, without splitting a character.
func truncateStart(s string, maxBytes int) string {
	if len(s) <= maxBytes {
		return s
	}
	if maxBytes <= 0 {
		return ""
	}

	start := len(s) - maxBytes
	for start < len(s) && !utf8.RuneStart(s[start]) {
		start++
	}

	return s[start:]
}

// codeBlock fences lines as a Markdown code block. The fence is made longer than any run of backticks in the lines,
// since output that contains ``` would otherwise end the block early and the rest would render as Markdown.
func codeBlock(lines []string) string {
	content := strings.Join(lines, "\n")

	fence := "```"
	for strings.Contains(content, fence) {
		fence += "`"
	}

	return fence + "text\n" + content + "\n" + fence + "\n\n"
}
