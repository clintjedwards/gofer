# Variables

The extension starts runs on `push`, `pull_request`, and `release` events, and passes details about the event to every
task in the run as environment variables. Most of them come straight from
[the event's webhook payload](https://docs.github.com/en/webhooks/webhook-events-and-payloads).

Pushes that delete a branch or tag don't start runs, since there's nothing to build.

## Variables for every event

These are set the same way whichever event started the run, so a pipeline that runs on more than one event can check
out its code without caring which one it was:

```bash
git fetch --depth 1 "$GOFER_EXTENSION_GITHUB_CLONE_URL" "$GOFER_EXTENSION_GITHUB_SHA"
git checkout FETCH_HEAD
```

Private repositories need credentials to clone. Every run gets `GOFER_EXTENSION_GITHUB_TOKEN`, a token that can
read that one repository and nothing else, so cloning one takes no setup. Hand it to git through a credential helper
rather than the URL, so it never gets saved in the checkout's config:

```bash
export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=credential.helper
export GIT_CONFIG_VALUE_0='!f() { echo username=x-access-token; echo "password=$GOFER_EXTENSION_GITHUB_TOKEN"; }; f'
git fetch --depth 1 "$GOFER_EXTENSION_GITHUB_CLONE_URL" "$GOFER_EXTENSION_GITHUB_SHA"
git checkout FETCH_HEAD
```

[Working with Git repositories](../../../../guide/patterns/working_with_git_repositories.md) goes further, like sharing
one checkout between a run's tasks.

The token is a [secret run variable](../../../pipeline_configuration/tasks.html#secret-run-variables), so Gofer
never stores it, and the run shows `run_secret{{GOFER_EXTENSION_GITHUB_TOKEN}}` in its place. Github makes it when
the event arrives, and Github's tokens only last an hour, so a task that starts more than an hour after that, like
one in a run that waited in the queue, gets an expired one. Re-running a check gets a new token. If Github won't give
the extension a token, the run still starts without one and the extension logs why; public repositories don't need
it.

For pipelines that can start late, a
[deploy key](https://docs.github.com/en/authentication/connecting-to-github-with-ssh/managing-deploy-keys#deploy-keys)
doesn't expire: add the public half to the repository as a read-only deploy key, store the private half as a
pipeline secret, and give the task a variable that
[pulls from that secret](../../../pipeline_configuration/tasks.html#using-secrets-and-objects-in-variables), like
`DEPLOY_KEY = pipeline_secret{{github-deploy-key}}`. Then clone over SSH:

```bash
printf '%s\n' "$DEPLOY_KEY" > /tmp/deploy_key && chmod 600 /tmp/deploy_key
export GIT_SSH_COMMAND="ssh -i /tmp/deploy_key -o StrictHostKeyChecking=accept-new"
git fetch --depth 1 "git@github.com:$GOFER_EXTENSION_GITHUB_REPOSITORY.git" "$GOFER_EXTENSION_GITHUB_SHA"
git checkout FETCH_HEAD
```

| Variable                            | Description                                                                          |
| ----------------------------------- | ------------------------------------------------------------------------------------ |
| `GOFER_EXTENSION_GITHUB_EVENT`      | `push`, `pull_request`, or `release`.                                                |
| `GOFER_EXTENSION_GITHUB_ACTION`     | The event's action, like `opened` or `published`. Empty for pushes.                  |
| `GOFER_EXTENSION_GITHUB_REPOSITORY` | The repository, like `clintjedwards/gofer`.                                           |
| `GOFER_EXTENSION_GITHUB_CLONE_URL`  | The repository's HTTPS clone URL.                                                    |
| `GOFER_EXTENSION_GITHUB_SHA`        | The commit to build. See below for what it is for each event.                       |
| `GOFER_EXTENSION_GITHUB_REF`        | The full ref, like `refs/heads/main` or `refs/tags/v1.0.0`.                          |
| `GOFER_EXTENSION_GITHUB_BRANCH`     | The branch name, like `main`. Empty when the ref is a tag.                           |
| `GOFER_EXTENSION_GITHUB_SUBSCRIPTION` | The pipeline subscription that started the run, like `run-tests`.                  |
| `GOFER_EXTENSION_GITHUB_TOKEN` | A token that can read the repository for an hour. Shown as `run_secret{{GOFER_EXTENSION_GITHUB_TOKEN}}`. |

What the commit and ref are for each event:

- **push**: The newest commit pushed, and the branch or tag pushed to.
- **pull_request**: The newest commit on the pull request's branch, and that branch. Branches can move after the event
  is sent, so build from `GOFER_EXTENSION_GITHUB_SHA` rather than the branch to test exactly what the event was for.
- **release**: The commit the release's tag points to, and the tag. The commit is looked up from Github when the event
  arrives; if that fails no runs start, and the delivery shows as failed on the app's Advanced settings page, where it
  can be redelivered. Draft releases have no tag yet, so their commit is empty.

## Variables for each event

| Event        | Variables                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| ------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| pull_request | `GOFER_EXTENSION_GITHUB_PULLREQUEST_NUMBER`<br/>`GOFER_EXTENSION_GITHUB_PULLREQUEST_BASE_REF`<br/>`GOFER_EXTENSION_GITHUB_PULLREQUEST_HEAD_REF`<br/>`GOFER_EXTENSION_GITHUB_PULLREQUEST_HEAD_SHA`<br/>`GOFER_EXTENSION_GITHUB_PULLREQUEST_AUTHOR_USERNAME`<br/>`GOFER_EXTENSION_GITHUB_PULLREQUEST_AUTHOR_EMAIL`<br/>`GOFER_EXTENSION_GITHUB_PULLREQUEST_AUTHOR_NAME`                                                                                                                                                                          |
| push         | `GOFER_EXTENSION_GITHUB_HEAD_COMMIT_ID`<br/>`GOFER_EXTENSION_GITHUB_HEAD_COMMIT_AUTHOR_NAME`<br/>`GOFER_EXTENSION_GITHUB_HEAD_COMMIT_AUTHOR_EMAIL`<br/>`GOFER_EXTENSION_GITHUB_HEAD_COMMIT_AUTHOR_USERNAME`<br/>`GOFER_EXTENSION_GITHUB_HEAD_COMMIT_COMMITTER_NAME`<br/>`GOFER_EXTENSION_GITHUB_HEAD_COMMIT_COMMITTER_EMAIL`<br/>`GOFER_EXTENSION_GITHUB_HEAD_COMMIT_COMMITTER_USERNAME`                                                        |
| release      | `GOFER_EXTENSION_GITHUB_RELEASE_TAG_NAME`<br/>`GOFER_EXTENSION_GITHUB_RELEASE_TARGET_COMMITISH`<br/>`GOFER_EXTENSION_GITHUB_RELEASE_AUTHOR_LOGIN`<br/>`GOFER_EXTENSION_GITHUB_RELEASE_CREATED_AT`<br/>`GOFER_EXTENSION_GITHUB_RELEASE_PUBLISHED_AT`                                                                                                                                                                                          |
