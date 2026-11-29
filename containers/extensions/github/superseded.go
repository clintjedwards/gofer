package main

// Cancels runs that a newer run has made pointless, like the run for a pull request's previous commit once a new
// commit is pushed to it.

import (
	"context"
	"time"

	sdk "github.com/clintjedwards/gofer/sdk/go"
	"github.com/rs/zerolog/log"
)

// How many of the pipeline's newest runs to look through for ones to cancel. Superseded runs are the ones started
// just before the new one, so they're always near the top.
const supersededRunsSearched = 50

// supersedeKey is what two runs have in common when the newer one replaces the older: they came from the same
// subscription, for the same pull request or the same branch. Releases and pushes to tags have no key, since a new
// release or tag doesn't make an older one's run pointless.
type supersedeKey struct {
	subscription string
	repository   string
	event        string
	target       string // The pull request number or branch name.
}

// runSupersedeKey works out a run's key from the variables the extension started it with. Runs started before the
// extension set GOFER_EXTENSION_GITHUB_SUBSCRIPTION don't get one, so they're never cancelled.
func runSupersedeKey(variables map[string]string) (supersedeKey, bool) {
	key := supersedeKey{
		subscription: variables["GOFER_EXTENSION_GITHUB_SUBSCRIPTION"],
		repository:   variables["GOFER_EXTENSION_GITHUB_REPOSITORY"],
		event:        variables["GOFER_EXTENSION_GITHUB_EVENT"],
	}

	switch key.event {
	case "pull_request":
		key.target = variables["GOFER_EXTENSION_GITHUB_PULLREQUEST_NUMBER"]
	case "push":
		key.target = variables["GOFER_EXTENSION_GITHUB_BRANCH"]
	}

	if key.subscription == "" || key.repository == "" || key.target == "" {
		return supersedeKey{}, false
	}

	return key, true
}

// cancelsSuperseded reports whether a new run of the subscription should cancel its older runs for the same pull
// request or branch. Unless the subscription says otherwise, only pull requests do: an older commit on a pull request
// is never going to merge, but a push to a branch like main might be deploying, and stopping a deploy halfway is
// worse than letting it finish.
func (s pipelineSubscription) cancelsSuperseded(event string) bool {
	if s.cancelSuperseded != nil {
		return *s.cancelSuperseded
	}

	return event == "pull_request"
}

// cancelSupersededRuns cancels the subscription's runs that started before runID for the same pull request or branch
// and haven't finished.
//
// Only runs older than the new one are cancelled, so when two pushes land close together, whichever run started last
// is the one that keeps going, however the two calls to this end up ordered.
func (e *extension) cancelSupersededRuns(sub pipelineSubscription, runID uint64, variables map[string]string) {
	key, ok := runSupersedeKey(variables)
	if !ok {
		return
	}

	log := log.With().Str("namespace_id", sub.namespace).Str("pipeline_id", sub.pipeline).
		Str("pipeline_subscription_id", sub.extensionLabel).Uint64("run_id", runID).Logger()

	client, err := sdk.NewClientWithHeaders(e.config.GoferHost, e.config.Secret, sdk.GoferAPIVersion0)
	if err != nil {
		log.Error().Err(err).Msg("could not establish Gofer client")
		return
	}

	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	limit := uint64(supersededRunsSearched)
	reverse := true

	runs := struct {
		Runs []struct {
			RunID     uint64 `json:"run_id"`
			State     string `json:"state"`
			Variables []struct {
				Key    string `json:"key"`
				Value  string `json:"value"`
				Source string `json:"source"`
			} `json:"variables"`
		} `json:"runs"`
	}{}

	resp, err := client.ListRuns(ctx, sub.namespace, sub.pipeline,
		&sdk.ListRunsParams{Limit: &limit, Reverse: &reverse})
	if err := decodeGoferResponse(resp, err, &runs); err != nil {
		log.Error().Err(err).Msg("could not list runs to cancel the ones this run replaces")
		return
	}

	for _, run := range runs.Runs {
		if run.RunID >= runID || run.State == "complete" {
			continue
		}

		runVariables := map[string]string{}
		for _, variable := range run.Variables {
			if variable.Source == "run_options" {
				runVariables[variable.Key] = variable.Value
			}
		}

		if runKey, ok := runSupersedeKey(runVariables); !ok || runKey != key {
			continue
		}

		// Recorded before cancelling, since whatever is following the old run's check could see it finish before
		// the call to cancel it even returns.
		if sub.reportChecks {
			e.recordSuperseded(sub, run.RunID, runID)
		}

		resp, err := client.CancelRun(ctx, sub.namespace, sub.pipeline, run.RunID)
		if err := decodeGoferResponse(resp, err, nil); err != nil {
			e.takeSupersededBy(sub, run.RunID)
			log.Error().Err(err).Uint64("superseded_run_id", run.RunID).Msg("could not cancel superseded run")
			continue
		}

		log.Info().Uint64("superseded_run_id", run.RunID).Str("target", key.target).
			Msg("cancelled run that a newer run replaced")
	}
}

// recordSuperseded remembers which run replaced a cancelled one, so its check can say why it was cancelled.
func (e *extension) recordSuperseded(sub pipelineSubscription, oldRunID, newRunID uint64) {
	e.supersededMu.Lock()
	defer e.supersededMu.Unlock()

	if e.superseded == nil {
		e.superseded = map[string]uint64{}
	}

	e.superseded[checkExternalID(sub, oldRunID)] = newRunID
}

// takeSupersededBy returns the run that replaced runID, if one did, and forgets it.
func (e *extension) takeSupersededBy(sub pipelineSubscription, runID uint64) (uint64, bool) {
	e.supersededMu.Lock()
	defer e.supersededMu.Unlock()

	id := checkExternalID(sub, runID)
	newRunID, exists := e.superseded[id]
	delete(e.superseded, id)

	return newRunID, exists
}
