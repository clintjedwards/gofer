package main

// Gives each run a short-lived Github token, so pipelines can clone private repositories without a deploy key.

import (
	"context"
	"fmt"
	"strings"
	"time"

	"github.com/google/go-github/v58/github"
	"github.com/rs/zerolog/log"
)

// The secret variable each run gets its token in. Gofer only keeps it in memory, and the run's variables show
// `run_secret{{GOFER_EXTENSION_GITHUB_TOKEN}}` instead of the token.
const tokenVariable = "GOFER_EXTENSION_GITHUB_TOKEN"

// installationToken makes a token that can read one repository's contents and nothing else, even though the app
// itself can do more, like write checks. A task that leaks it gives away read access to that repository for at most
// an hour, which is how long Github's installation tokens last.
// https://docs.github.com/en/rest/apps/apps#create-an-installation-access-token-for-an-app
func (e *extension) installationToken(installationID, repositoryID int64) (string, error) {
	if installationID == 0 || repositoryID == 0 {
		return "", fmt.Errorf("the webhook didn't say which app installation or repository it came from")
	}

	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	token, _, err := e.appClient.Apps.CreateInstallationToken(ctx, installationID, &github.InstallationTokenOptions{
		RepositoryIDs: []int64{repositoryID},
		Permissions:   &github.InstallationPermissions{Contents: github.String("read")},
	})
	if err != nil {
		return "", err
	}

	return token.GetToken(), nil
}

// runSecretVariables is the secret variables a run of the repository gets. When Github won't give a token, the run
// still starts without one: pipelines for public repositories don't need it, and a private repository's clone fails
// with an error that says what's wrong, which is better than the run silently never starting.
func (e *extension) runSecretVariables(installationID, repositoryID int64) map[string]string {
	token, err := e.installationToken(installationID, repositoryID)
	if err != nil {
		log := log.With().Int64("installation_id", installationID).Int64("repository_id", repositoryID).Logger()
		log.Error().Err(err).Msgf("could not get a Github token for the run; starting it without %s, so cloning "+
			"a private repository will fail", tokenVariable)
		return map[string]string{}
	}

	return map[string]string{tokenVariable: token}
}

// isRunSecretReference reports whether a run variable is a reference to one of the run's secret variables, like
// run_secret{{GOFER_EXTENSION_GITHUB_TOKEN}}. A new run can't use the old one's, since Gofer drops them when a run
// ends.
func isRunSecretReference(value string) bool {
	return strings.HasPrefix(strings.ToLower(strings.TrimSpace(value)), "run_secret{{")
}
