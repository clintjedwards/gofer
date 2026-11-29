package main

// Keeps track of the checks the extension is following in its object store, so a restarted extension picks them
// back up instead of leaving them in progress forever. A check left in progress keeps a pull request that requires
// it from ever merging.

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"strings"
	"time"

	sdk "github.com/clintjedwards/gofer/sdk/go"
	"github.com/rs/zerolog/log"
)

// trackedCheck is a check the extension is following, and everything needed to keep following it.
type trackedCheck struct {
	Namespace      string `json:"namespace"`
	Pipeline       string `json:"pipeline"`
	Subscription   string `json:"subscription"`
	RunID          uint64 `json:"run_id"`
	CheckRunID     int64  `json:"check_run_id"`
	InstallationID int64  `json:"installation_id"`
	Owner          string `json:"owner"`
	Repo           string `json:"repo"`
	HeadSHA        string `json:"head_sha"`

	// The run that replaced this one, when it was cancelled for being superseded. Gofer doesn't record why a run
	// was cancelled, so this is how the check can say so.
	SupersededBy uint64 `json:"superseded_by,omitempty"`
}

func (c trackedCheck) subscription() pipelineSubscription {
	return pipelineSubscription{namespace: c.Namespace, pipeline: c.Pipeline, extensionLabel: c.Subscription}
}

func (c trackedCheck) target() checkTarget {
	return checkTarget{installationID: c.InstallationID, owner: c.Owner, repo: c.Repo, headSHA: c.HeadSHA}
}

// Every tracked check's object key starts with this, so they can be told apart from anything else the extension
// keeps in its object store later.
const trackedCheckPrefix = "check."

// trackedCheckKey is where a run's check is kept. Namespace and pipeline IDs are only letters, numbers and hyphens,
// so the dots between the parts can't be mistaken for part of an ID.
func trackedCheckKey(namespace, pipeline string, runID uint64) string {
	return fmt.Sprintf("%s%s.%s.%d", trackedCheckPrefix, namespace, pipeline, runID)
}

func (e *extension) goferClient() (*sdk.Client, error) {
	return sdk.NewClientWithHeaders(e.config.GoferHost, e.config.Secret, sdk.GoferAPIVersion0)
}

func (e *extension) saveTrackedCheck(check trackedCheck) error {
	client, err := e.goferClient()
	if err != nil {
		return err
	}

	body, err := json.Marshal(check)
	if err != nil {
		return err
	}

	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	resp, err := client.PutExtensionObjectWithBody(ctx, e.config.ID,
		trackedCheckKey(check.Namespace, check.Pipeline, check.RunID), &sdk.PutExtensionObjectParams{Force: true},
		"application/octet-stream", bytes.NewReader(body))
	return decodeGoferResponse(resp, err, nil)
}

// loadTrackedCheck returns a run's tracked check, and false if the extension isn't following one for it.
func (e *extension) loadTrackedCheck(namespace, pipeline string, runID uint64) (trackedCheck, bool, error) {
	return e.loadTrackedCheckByKey(trackedCheckKey(namespace, pipeline, runID))
}

func (e *extension) loadTrackedCheckByKey(key string) (trackedCheck, bool, error) {
	client, err := e.goferClient()
	if err != nil {
		return trackedCheck{}, false, err
	}

	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	check := trackedCheck{}
	resp, err := client.GetExtensionObject(ctx, e.config.ID, key)
	if err := decodeGoferResponse(resp, err, &check); err != nil {
		var apiErr *goferAPIError
		if errors.As(err, &apiErr) && apiErr.StatusCode == http.StatusNotFound {
			return trackedCheck{}, false, nil
		}
		return trackedCheck{}, false, err
	}

	return check, true, nil
}

func (e *extension) deleteTrackedCheck(check trackedCheck) error {
	client, err := e.goferClient()
	if err != nil {
		return err
	}

	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	resp, err := client.DeleteExtensionObject(ctx, e.config.ID,
		trackedCheckKey(check.Namespace, check.Pipeline, check.RunID))
	err = decodeGoferResponse(resp, err, nil)

	// Already gone is what was wanted.
	var apiErr *goferAPIError
	if errors.As(err, &apiErr) && apiErr.StatusCode == http.StatusNotFound {
		return nil
	}

	return err
}

// recordSuperseded notes on a run's check which run replaced it, so the check can say why it was cancelled.
func (e *extension) recordSuperseded(sub pipelineSubscription, oldRunID, newRunID uint64) error {
	check, exists, err := e.loadTrackedCheck(sub.namespace, sub.pipeline, oldRunID)
	if err != nil || !exists {
		return err
	}

	check.SupersededBy = newRunID
	return e.saveTrackedCheck(check)
}

// resumeTrackedChecks goes back to following every check the extension was following before it last stopped. The
// checks don't depend on their subscription still existing; a check left in progress has to be finished either way.
func (e *extension) resumeTrackedChecks() {
	client, err := e.goferClient()
	if err != nil {
		log.Error().Err(err).Msg("could not establish Gofer client to resume following checks")
		return
	}

	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	objects := sdk.ListExtensionObjectsResponse{}
	resp, err := client.ListExtensionObjects(ctx, e.config.ID)
	if err := decodeGoferResponse(resp, err, &objects); err != nil {
		log.Error().Err(err).Msg("could not list the checks to resume following; checks for runs that were going " +
			"when the extension stopped will stay in progress")
		return
	}

	resumed := 0
	for _, object := range objects.Objects {
		if !strings.HasPrefix(object.Key, trackedCheckPrefix) {
			continue
		}

		check, exists, err := e.loadTrackedCheckByKey(object.Key)
		if err != nil {
			log.Error().Err(err).Str("key", object.Key).Msg("could not load a check to resume following it")
			continue
		}
		if !exists {
			continue
		}

		resumed++
		go e.followCheck(check)
	}

	if resumed > 0 {
		log.Info().Int("checks", resumed).Msg("resumed following checks from before the extension restarted")
	}
}
