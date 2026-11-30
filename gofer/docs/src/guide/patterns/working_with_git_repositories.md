# Working with Git Repositories

Unlike some CI platforms, Gofer isn't built around source code repositories, so your pipelines fetch the code
themselves. The SDKs come with a checkout task that does it the way this page recommends, so most pipelines only need
one line for it:

```go
pipeline.Task(sdk.CheckoutTask("checkout", "https://github.com/my-org/my-repo.git"))

pipeline.Task(sdk.NewTask("test", "golang:1.25").
    DependsOn("checkout", sdk.RequiredParentStatusSuccess).
    Script(`cd /gofer/run/repo && go test ./...`))
```

In Rust it's `Task::checkout("checkout", "https://github.com/my-org/my-repo.git")`.

The checkout task fetches one commit into `/gofer/run/repo` (`sdk.CheckoutPath`, or `CHECKOUT_PATH` in Rust), in the
folder every task in a run shares. The tasks that depend on it all see the same tree, your git host only gets hit once
per run, and only the checkout task needs git or the repository's credentials. It builds:

- **The commit that started the run**, for runs the [Github extension](#with-the-github-extension) starts.
- **`main` for any other run**, or whatever it's given with
  `gofer pipeline run my-pipeline -v COMMIT=<branch, tag or commit>`. Set `COMMIT` on the task with `Variables` to
  change the default.

It's a normal task, so `Variables`, `Timeout`, and the rest work on it too. Public repositories need nothing else.
Private ones need credentials, which come from the Github extension or from you.

## With the Github extension

[Set up the extension](../../ref/extensions/provided/github/setup.md) and
[subscribe the pipeline](../../ref/extensions/provided/github/subscriptions.md) to the repository. That's all the
checkout task needs: every run the extension starts has the commit to build and a token that can read the repository,
among [other variables](../../ref/extensions/provided/github/variables.md).

The token is a [secret run variable](../../ref/pipeline_configuration/tasks.md#secret-run-variables), so Gofer never
stores it or shows it. The checkout task hands it to git through a credential helper rather than the URL, since a
token in a remote's URL gets saved in `.git/config`, where every later task that reads the checkout could see it.

A run you start by hand of a private repository needs a token too. Pass one as `GIT_TOKEN`, which asks for it without
echoing it: `gofer pipeline run my-pipeline --secret-variable GIT_TOKEN`. A
[fine-grained token](https://docs.github.com/en/authentication/keeping-your-account-and-data-secure/managing-your-personal-access-tokens)
limited to the one repository is the safest kind to use.

Two things about the extension's token to keep in mind:

- **It lasts an hour.** Github makes it when the event arrives, so a run that waits in the queue for longer than that
  can't clone with it. Use a [deploy key](#without-the-github-extension) for pipelines that start late.
- **It only opens this repository.** Submodules or private dependencies in other repositories need their own access,
  like a deploy key or a fine-grained token that covers just those, passed as a secret.

## Without the Github extension

**Use a read-only deploy key per repository, stored as a pipeline secret.** Deploy keys are scoped to a single repo,
so a leaked key only exposes that repo, and unlike the extension's token they don't expire.

```bash
ssh-keygen -t ed25519 -N "" -f ./deploy_key       # Add deploy_key.pub to the repo as a read-only deploy key.
gofer secret pipeline put my-pipeline deploy_key < ./deploy_key
rm ./deploy_key
```

**Pin the host's SSH keys instead of turning off host checking.** Without the check, anyone who can intercept the
connection can feed your task whatever code they like. Grab the host's keys once, check their fingerprints against the
ones the host publishes (Github lists theirs in its docs under "Github's SSH key fingerprints"), and store them as a
pipeline object:

```bash
ssh-keyscan -t ed25519,ecdsa,rsa github.com > ./github_known_hosts
ssh-keygen -lf ./github_known_hosts      # Compare these against the published fingerprints before going on.
gofer pipeline object put known_hosts ./github_known_hosts --pipeline my-pipeline
```

Then give the checkout task both, with the repository's SSH URL. It won't use a deploy key without `KNOWN_HOSTS`.

```go
pipeline.Task(sdk.CheckoutTask("checkout", "git@github.com:my-org/my-repo.git").
    Variables(map[string]string{
        "DEPLOY_KEY":  sdk.PipelineSecret("deploy_key"),
        "KNOWN_HOSTS": sdk.PipelineObject("known_hosts"),
    }))
```

If the host ever rotates its keys, clones fail with a host key error until you redo the `ssh-keyscan` step. That's the
check working.

**To share a key across pipelines**, store it as a global secret limited to the namespaces that need it, as in
[prefer pipeline secrets over global ones](./secrets_and_access.md#prefer-pipeline-secrets-over-global-ones), and use
`sdk.GlobalSecret("team_a_deploy_key")` in place of `sdk.PipelineSecret`. Keep shared keys read-only, since every
pipeline in those namespaces can read them.

**A deploy key only opens one repo.** Submodules or private dependencies in other repos need their own access, like
a second deploy key, or a fine-grained token that covers just those repos.

**HTTPS with a token of your own works too**, and skips the SSH setup. Store a
[fine-grained token](https://docs.github.com/en/authentication/keeping-your-account-and-data-secure/managing-your-personal-access-tokens)
limited to the one repository as a pipeline secret, and give it to the checkout task as `GIT_TOKEN`, like
`Variables(map[string]string{"GIT_TOKEN": sdk.PipelineSecret("github_token")})`. The checkout task sends it the way
Github expects; another host might need a checkout of your own. Personal access tokens are tied to someone's account,
so they break when that person leaves, and they often reach more repositories than the pipeline needs unless you limit
them.

## Getting the code

The checkout task covers most pipelines. These are the ways to get the code into a run, starting with what the
checkout task does. Only move down the list when it's actually too slow.

**1. Fetch one commit and share it.** This is the checkout task. It's fast enough for most repositories and it's the
most correct option: you build exactly the commit that triggered the run, not whatever the branch points to by the
time the task starts.

For large repos, a checkout of your own can download less. This is the checkout task's token handling, to start from;
for a deploy key, copy the SSH setup from
[the SDK's checkout script](https://github.com/clintjedwards/gofer/blob/main/sdk/go/config/checkout.go):

```go
// Runs the Github extension didn't start fall back to the repository's own URL, and to main or whatever is passed
// with `gofer pipeline run my-pipeline -v COMMIT=<branch, tag or commit>`.
const setupGit = `
set -eu
export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=credential.helper
export GIT_CONFIG_VALUE_0='!f() { echo username=x-access-token; echo "password=$GOFER_EXTENSION_GITHUB_TOKEN"; }; f'

REPO_URL="${GOFER_EXTENSION_GITHUB_CLONE_URL:-https://github.com/my-org/my-repo.git}"
COMMIT="${GOFER_EXTENSION_GITHUB_SHA:-${COMMIT:-main}}"
`
```

Then `--filter=blob:none` downloads file contents only as they're needed, and `git sparse-checkout` checks out only
the directories the run uses:

```go
pipeline.Task(sdk.NewTask("checkout", "alpine:3.22").
    Run("apk add --no-cache git").
    Script(setupGit + `
        git init -q /gofer/run/repo && cd /gofer/run/repo
        git fetch -q --depth 1 --filter=blob:none "$REPO_URL" "$COMMIT"
        git sparse-checkout set services/api libs/shared
        git checkout -q FETCH_HEAD
    `))
```

Fetching a commit by its hash works on Github and Gitlab; some self-hosted git servers need
`uploadpack.allowReachableSHA1InWant` turned on first. The
[run folder example pipeline](https://github.com/clintjedwards/gofer/tree/main/examplePipelines/go/run_folder) does a
sparse checkout end to end, with a dependency cache shared between tasks.

**2. Cache the repository across runs.** Keep the repo as a pipeline object. Each run downloads it, fetches only
what changed, then uploads it again. The `gofer` CLI every task has packs a directory into a tarball on `put` and
unpacks it with `get --extract`, and `InjectAPIToken(true)` gives the task what the CLI needs to reach Gofer:

```go
pipeline.Task(sdk.NewTask("checkout", "alpine:3.22").
    Run("apk add --no-cache git").
    InjectAPIToken(true).
    Script(setupGit + `
        if ! gofer pipeline object get repo-cache --extract /gofer/run/repo; then
            echo "no cached copy of the repo, cloning from scratch"
            rm -rf /gofer/run/repo
            git init -q /gofer/run/repo
        fi

        git -C /gofer/run/repo fetch -q "$REPO_URL" "$COMMIT"
        git -C /gofer/run/repo checkout -q --force FETCH_HEAD
        gofer pipeline object put repo-cache /gofer/run/repo --force
    `))
```

A few things to know:

- `--force` is what lets the upload replace the old copy.
- If two runs update the cache at the same time, the last one wins. That's fine for a cache, but don't keep anything
  there you can't rebuild.
  [`Parallelism(1)`](./designing_pipelines.md#limit-pipelines-that-cant-overlap) avoids it entirely.
- Pipeline objects past `pipeline_object_limit` get deleted, oldest first, which is why the task above falls back to
  a fresh clone when the cache is missing.
- The cache grows with the repo's history, since nothing ever gets pruned. If it gets too big, delete it with
  `gofer pipeline object delete repo-cache --pipeline my-pipeline` and the next run starts over.
- The cache never holds the repository's credentials, since `setupGit` doesn't save them in the repo's config.

**3. Copy it into the image.** For code that sits next to your pipeline config and only needs updating when you run
`gofer up`, like shared scripts or tooling,
[`Copy`](../../ref/pipeline_configuration/tasks.md#copying-files-and-running-commands) puts it in the task's image and
skips the download entirely. The image has the files as they were at that `gofer up`, so this doesn't fit code a run is
meant to test.

```go
pipeline.Task(sdk.NewTask("deploy", "alpine:3.22").
    Copy("./scripts", "/scripts").
    Script(`/scripts/deploy.sh`))
```

**4. Run a git caching proxy.** For very large repos, or many runs close together, a caching proxy near your
container hosts (like [git-cache-http-server](https://github.com/jonasmalacofilho/git-cache-http-server)) serves
clones locally and only goes back to the real host for new commits.

## Things that trip people up

- **Shallow clones have no history or tags.** `git describe`, changelogs, and anything that diffs against the main
  branch fail or give odd answers after the checkout task's `--depth 1` fetch. A checkout of your own can drop
  `--depth 1` and keep `--filter=blob:none`; you get the full history without the file contents, which is still
  quick, and `git fetch -q --tags "$REPO_URL"` brings the tags.
- **Git refuses checkouts made by another user.** If a later task's image runs as someone other than the user that
  cloned the repo, git stops with "detected dubious ownership in repository". Have that task trust the folder first:
  `git config --global --add safe.directory /gofer/run/repo`.
