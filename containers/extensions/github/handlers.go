package main

import (
	"context"
	"fmt"
	"maps"
	"strconv"
	"strings"
	"time"

	"github.com/google/go-github/v58/github"
)

// webhookEvent is a push, pull request, or release from Github, boiled down to what subscriptions are matched on and
// what runs are started with.
type webhookEvent struct {
	kind       string // push, pull_request, or release.
	action     string // Empty for pushes, which don't have actions.
	repository string // Like clintjedwards/gofer.

	// What a subscription's branches and tags are matched against. A push sets whichever one it pushed to. A pull
	// request sets branch to the branch it's opened against, so branches=main means pull requests into main.
	branch string
	tag    string

	// The commit runs are for, and the app installation that can report checks on it. A release's commit isn't in
	// its payload, so it's filled in once a subscription matches.
	target checkTarget

	// Github's ID for the repository, which the token each run gets is limited to.
	repositoryID int64

	// Set for pull requests, to list their changed files.
	pullRequestNumber int

	// The files the event changed, for subscriptions with paths. Pushes fill it in from their payload; pull requests
	// leave it nil until changedFiles fetches it.
	changed    *changedFiles
	changedErr error

	variables map[string]string
}

// changedFiles is the files a push or pull request changed.
type changedFiles struct {
	files []string

	// False when Github's list might be missing files, in which case paths can't rule a run out.
	complete bool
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

func pullRequestEvent(event *github.PullRequestEvent) *webhookEvent {
	pullRequest := event.GetPullRequest()

	// Pull requests from forks never get here, so the head branch is always in this repository.
	variables := commonVariables("pull_request", event.GetAction(), event.GetRepo().GetFullName(),
		event.GetRepo().GetCloneURL(), pullRequest.GetHead().GetSHA(), "refs/heads/"+pullRequest.GetHead().GetRef())

	maps.Copy(variables, map[string]string{
		"GOFER_EXTENSION_GITHUB_PULLREQUEST_NUMBER":          strconv.Itoa(event.GetNumber()),
		"GOFER_EXTENSION_GITHUB_PULLREQUEST_BASE_REF":        pullRequest.GetBase().GetRef(),
		"GOFER_EXTENSION_GITHUB_PULLREQUEST_HEAD_REF":        pullRequest.GetHead().GetRef(),
		"GOFER_EXTENSION_GITHUB_PULLREQUEST_HEAD_SHA":        pullRequest.GetHead().GetSHA(),
		"GOFER_EXTENSION_GITHUB_PULLREQUEST_AUTHOR_USERNAME": pullRequest.GetUser().GetLogin(),
		"GOFER_EXTENSION_GITHUB_PULLREQUEST_AUTHOR_EMAIL":    pullRequest.GetUser().GetEmail(),
		"GOFER_EXTENSION_GITHUB_PULLREQUEST_AUTHOR_NAME":     pullRequest.GetUser().GetName(),
	})

	return &webhookEvent{
		kind:              "pull_request",
		action:            strings.ToLower(event.GetAction()),
		repository:        event.GetRepo().GetFullName(),
		repositoryID:      event.GetRepo().GetID(),
		branch:            pullRequest.GetBase().GetRef(),
		pullRequestNumber: event.GetNumber(),
		target: checkTarget{
			installationID: event.GetInstallation().GetID(),
			owner:          event.GetRepo().GetOwner().GetLogin(),
			repo:           event.GetRepo().GetName(),
			headSHA:        pullRequest.GetHead().GetSHA(),
		},
		variables: variables,
	}
}

// The most commits Github puts in a push's payload. A push with more than this has changes the payload doesn't
// list. https://docs.github.com/en/webhooks/webhook-events-and-payloads#push
const maxPushPayloadCommits = 2048

func pushEvent(event *github.PushEvent) *webhookEvent {
	headCommit := event.GetHeadCommit()

	variables := commonVariables("push", "", event.GetRepo().GetFullName(), event.GetRepo().GetCloneURL(),
		headCommit.GetID(), event.GetRef())

	maps.Copy(variables, map[string]string{
		"GOFER_EXTENSION_GITHUB_HEAD_COMMIT_ID":                 headCommit.GetID(),
		"GOFER_EXTENSION_GITHUB_HEAD_COMMIT_AUTHOR_NAME":        headCommit.GetAuthor().GetName(),
		"GOFER_EXTENSION_GITHUB_HEAD_COMMIT_AUTHOR_EMAIL":       headCommit.GetAuthor().GetEmail(),
		"GOFER_EXTENSION_GITHUB_HEAD_COMMIT_AUTHOR_USERNAME":    headCommit.GetAuthor().GetLogin(),
		"GOFER_EXTENSION_GITHUB_HEAD_COMMIT_COMMITTER_NAME":     headCommit.GetCommitter().GetName(),
		"GOFER_EXTENSION_GITHUB_HEAD_COMMIT_COMMITTER_EMAIL":    headCommit.GetCommitter().GetEmail(),
		"GOFER_EXTENSION_GITHUB_HEAD_COMMIT_COMMITTER_USERNAME": headCommit.GetCommitter().GetLogin(),
	})

	// The payload lists each commit's files. A push with no commits, like a new branch made from one that already
	// exists, or a branch reset to an older commit, has changes but lists none of them.
	changed := &changedFiles{
		files:    []string{},
		complete: len(event.Commits) > 0 && len(event.Commits) < maxPushPayloadCommits,
	}
	for _, commit := range event.Commits {
		changed.files = append(changed.files, commit.Added...)
		changed.files = append(changed.files, commit.Removed...)
		changed.files = append(changed.files, commit.Modified...)
	}

	tag := ""
	if name, isTag := strings.CutPrefix(event.GetRef(), "refs/tags/"); isTag {
		tag = name
	}

	return &webhookEvent{
		kind:         "push",
		repository:   event.GetRepo().GetFullName(),
		repositoryID: event.GetRepo().GetID(),
		branch:       variables["GOFER_EXTENSION_GITHUB_BRANCH"],
		tag:          tag,
		target: checkTarget{
			installationID: event.GetInstallation().GetID(),
			owner:          event.GetRepo().GetOwner().GetLogin(),
			repo:           event.GetRepo().GetName(),
			headSHA:        headCommit.GetID(),
		},
		changed:   changed,
		variables: variables,
	}
}

// releaseEvent leaves the commit empty, since release payloads only name the tag. It's looked up separately, and
// only when a subscription matches, because it takes a call to Github.
func releaseEvent(event *github.ReleaseEvent) *webhookEvent {
	release := event.GetRelease()

	variables := commonVariables("release", event.GetAction(), event.GetRepo().GetFullName(),
		event.GetRepo().GetCloneURL(), "", "refs/tags/"+release.GetTagName())

	maps.Copy(variables, map[string]string{
		"GOFER_EXTENSION_GITHUB_RELEASE_TAG_NAME":         release.GetTagName(),
		"GOFER_EXTENSION_GITHUB_RELEASE_TARGET_COMMITISH": release.GetTargetCommitish(),
		"GOFER_EXTENSION_GITHUB_RELEASE_AUTHOR_LOGIN":     release.GetAuthor().GetLogin(),
		"GOFER_EXTENSION_GITHUB_RELEASE_CREATED_AT":       release.GetCreatedAt().String(),
		"GOFER_EXTENSION_GITHUB_RELEASE_PUBLISHED_AT":     release.GetPublishedAt().String(),
	})

	return &webhookEvent{
		kind:         "release",
		action:       strings.ToLower(event.GetAction()),
		repository:   event.GetRepo().GetFullName(),
		repositoryID: event.GetRepo().GetID(),
		target: checkTarget{
			installationID: event.GetInstallation().GetID(),
			owner:          event.GetRepo().GetOwner().GetLogin(),
			repo:           event.GetRepo().GetName(),
		},
		variables: variables,
	}
}

// Github stops listing a pull request's files after this many.
// https://docs.github.com/en/rest/pulls/pulls#list-pull-requests-files
const maxPullRequestFiles = 3000

// changedFiles returns the files the event changed, fetching a pull request's from Github the first time it's asked
// for. Renamed files count under both names, so moving a file out of a folder counts as changing that folder.
func (e *extension) changedFiles(event *webhookEvent) (*changedFiles, error) {
	if event.changed != nil || event.changedErr != nil {
		return event.changed, event.changedErr
	}

	if event.kind != "pull_request" || event.target.installationID == 0 {
		event.changedErr = fmt.Errorf("can't list the files changed by this %s", event.kind)
		return nil, event.changedErr
	}

	client := e.installationClient(event.target.installationID)

	ctx, cancel := context.WithTimeout(context.Background(), time.Minute)
	defer cancel()

	changed := &changedFiles{files: []string{}}
	listed := 0
	opts := &github.ListOptions{PerPage: 100}

	for {
		files, resp, err := client.PullRequests.ListFiles(ctx, event.target.owner, event.target.repo,
			event.pullRequestNumber, opts)
		if err != nil {
			event.changedErr = fmt.Errorf("could not list the pull request's files: %w", err)
			return nil, event.changedErr
		}

		for _, file := range files {
			listed++
			changed.files = append(changed.files, file.GetFilename())
			if previous := file.GetPreviousFilename(); previous != "" {
				changed.files = append(changed.files, previous)
			}
		}

		if resp.NextPage == 0 {
			break
		}
		opts.Page = resp.NextPage
	}

	changed.complete = listed < maxPullRequestFiles
	event.changed = changed
	return changed, nil
}
