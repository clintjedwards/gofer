package main

import (
	"fmt"
	"maps"
	"strings"

	"github.com/google/go-github/v58/github"
)

type eventHandler func(payload interface{}) (repo, action string, metadata map[string]string, err error)

var handlers = map[string]eventHandler{
	"pull_request":            handlePullRequestEvent,
	"pull_request_with_check": handlePullRequestEvent,
	"push":                    handlePushEvent,
	"release":                 handleReleaseEvent,
}

// commonVariables are the variables every event sets, so a pipeline can check out its code the same way whichever
// event started it. Without them, a pipeline that runs on both pushes and pull requests has to pick between each
// event's own name for the commit, like GOFER_EXTENSION_GITHUB_HEAD_COMMIT_ID and
// GOFER_EXTENSION_GITHUB_PULLREQUEST_HEAD_SHA.
//
// ref is the full ref, like refs/heads/main or refs/tags/v1.0.0. The branch is only set when the ref is a branch.
func commonVariables(event, action, repository, cloneURL, sha, ref string) map[string]string {
	branch := ""
	if name, isBranch := strings.CutPrefix(ref, "refs/heads/"); isBranch {
		branch = name
	}

	return map[string]string{
		"GOFER_EXTENSION_GITHUB_EVENT":      event,
		"GOFER_EXTENSION_GITHUB_ACTION":     action,
		"GOFER_EXTENSION_GITHUB_REPOSITORY": repository,
		"GOFER_EXTENSION_GITHUB_CLONE_URL":  cloneURL,
		"GOFER_EXTENSION_GITHUB_SHA":        sha,
		"GOFER_EXTENSION_GITHUB_REF":        ref,
		"GOFER_EXTENSION_GITHUB_BRANCH":     branch,
	}
}

func handlePullRequestEvent(payload interface{}) (repo, action string, metadata map[string]string, err error) {
	event, ok := payload.(*github.PullRequestEvent)
	if !ok {
		return "", "", nil, fmt.Errorf("could not cast payload to *github.PullRequestEvent")
	}

	action = event.GetAction()
	pullRequest := event.GetPullRequest()

	// Pull requests from forks never get here, so the head branch is always in this repository.
	metadata = commonVariables("pull_request", action, event.GetRepo().GetFullName(), event.GetRepo().GetCloneURL(),
		pullRequest.GetHead().GetSHA(), "refs/heads/"+pullRequest.GetHead().GetRef())

	maps.Copy(metadata, map[string]string{
		"GOFER_EXTENSION_GITHUB_PULLREQUEST_HEAD_REF":        pullRequest.GetHead().GetRef(),
		"GOFER_EXTENSION_GITHUB_PULLREQUEST_HEAD_SHA":        pullRequest.GetHead().GetSHA(),
		"GOFER_EXTENSION_GITHUB_PULLREQUEST_AUTHOR_USERNAME": pullRequest.GetUser().GetLogin(),
		"GOFER_EXTENSION_GITHUB_PULLREQUEST_AUTHOR_EMAIL":    pullRequest.GetUser().GetEmail(),
		"GOFER_EXTENSION_GITHUB_PULLREQUEST_AUTHOR_NAME":     pullRequest.GetUser().GetName(),
	})

	return event.GetRepo().GetFullName(), action, metadata, nil
}

func handlePushEvent(payload interface{}) (repo, action string, metadata map[string]string, err error) {
	event, ok := payload.(*github.PushEvent)
	if !ok {
		return "", "", nil, fmt.Errorf("could not cast payload to *github.PushEvent")
	}

	action = event.GetAction()
	headCommit := event.GetHeadCommit()

	metadata = commonVariables("push", action, event.GetRepo().GetFullName(), event.GetRepo().GetCloneURL(),
		headCommit.GetID(), event.GetRef())

	maps.Copy(metadata, map[string]string{
		"GOFER_EXTENSION_GITHUB_HEAD_COMMIT_ID":                 headCommit.GetID(),
		"GOFER_EXTENSION_GITHUB_HEAD_COMMIT_AUTHOR_NAME":        headCommit.GetAuthor().GetName(),
		"GOFER_EXTENSION_GITHUB_HEAD_COMMIT_AUTHOR_EMAIL":       headCommit.GetAuthor().GetEmail(),
		"GOFER_EXTENSION_GITHUB_HEAD_COMMIT_AUTHOR_USERNAME":    headCommit.GetAuthor().GetLogin(),
		"GOFER_EXTENSION_GITHUB_HEAD_COMMIT_COMMITTER_NAME":     headCommit.GetCommitter().GetName(),
		"GOFER_EXTENSION_GITHUB_HEAD_COMMIT_COMMITTER_EMAIL":    headCommit.GetCommitter().GetEmail(),
		"GOFER_EXTENSION_GITHUB_HEAD_COMMIT_COMMITTER_USERNAME": headCommit.GetCommitter().GetLogin(),
	})

	return event.GetRepo().GetFullName(), action, metadata, nil
}

// handleReleaseEvent leaves GOFER_EXTENSION_GITHUB_SHA empty, since release payloads only name the tag. The commit
// is looked up separately, and only when a pipeline is subscribed, because it takes a call to Github.
func handleReleaseEvent(payload interface{}) (repo, action string, metadata map[string]string, err error) {
	event, ok := payload.(*github.ReleaseEvent)
	if !ok {
		return "", "", nil, fmt.Errorf("could not cast payload to *github.ReleaseEvent")
	}

	action = event.GetAction()
	release := event.GetRelease()

	metadata = commonVariables("release", action, event.GetRepo().GetFullName(), event.GetRepo().GetCloneURL(),
		"", "refs/tags/"+release.GetTagName())

	maps.Copy(metadata, map[string]string{
		"GOFER_EXTENSION_GITHUB_RELEASE_TAG_NAME":         release.GetTagName(),
		"GOFER_EXTENSION_GITHUB_RELEASE_TARGET_COMMITISH": release.GetTargetCommitish(),
		"GOFER_EXTENSION_GITHUB_RELEASE_AUTHOR_LOGIN":     release.GetAuthor().GetLogin(),
		"GOFER_EXTENSION_GITHUB_RELEASE_CREATED_AT":       release.GetCreatedAt().String(),
		"GOFER_EXTENSION_GITHUB_RELEASE_PUBLISHED_AT":     release.GetPublishedAt().String(),
	})

	return event.GetRepo().GetFullName(), action, metadata, nil
}
