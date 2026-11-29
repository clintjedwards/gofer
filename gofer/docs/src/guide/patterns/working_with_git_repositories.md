# Working with Git Repositories

Unlike some CI platforms, Gofer isn't built around source code repositories, so your pipelines clone the code
themselves.

There are two ways to give a pipeline access to a repository:

- **[With the Github extension](#with-the-github-extension)**, for repositories on Github. The extension starts
  runs on pushes and pull requests, tells each run which commit to build, and hands each run a token that can read the
  repository, so there's nothing to set up per repository.
- **[Without it](#without-the-github-extension)**, for other git hosts, or pipelines the extension's token doesn't
  suit. You give the pipeline a deploy key of its own.

Either way, a short `setupGit` script leaves the task with two variables, `REPO_URL` and `COMMIT`, so the ways of
[getting the code](#getting-the-code) after that work the same. Everything here can be turned into libraries or
scripts that your pipelines import, since Gofer is code first.

## With the Github extension

[Set up the extension](../../ref/extensions/provided/github/setup.md) and
[subscribe the pipeline](../../ref/extensions/provided/github/subscriptions.md) to the repository first. Every run
the extension starts then has these, among [others](../../ref/extensions/provided/github/variables.md):

| Variable                           | What it is                                                                        |
| ---------------------------------- | --------------------------------------------------------------------------------- |
| `GOFER_EXTENSION_GITHUB_CLONE_URL` | The repository's HTTPS clone URL.                                                 |
| `GOFER_EXTENSION_GITHUB_SHA`       | The commit to build: the one pushed, or the newest on the pull request.          |
| `GOFER_EXTENSION_GITHUB_TOKEN`     | A token that can read this one repository, and nothing else, for an hour.         |

The token is a [secret run variable](../../ref/pipeline_configuration/tasks.md#secret-run-variables), so Gofer never
stores it or shows it. Public repositories don't need it, but using it anyway does no harm.

Have git use the token through a credential helper rather than putting it in the URL. A token in a remote's URL gets
saved in `.git/config`, where every task that reads the checkout can see it, and git prints URLs in some error
messages. Setting the helper through `GIT_CONFIG_*` applies it to every git command in the script without writing it
anywhere. Installing git with `Run` puts it in the task's image once, so runs don't download it every time:

```go
// Runs started by hand don't have the extension's variables, so this falls back to the repository's own URL, and to
// main or whatever is passed with `gofer pipeline run my-pipeline -v COMMIT=<branch, tag or commit>`.
const setupGit = `
set -eu
export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=credential.helper
export GIT_CONFIG_VALUE_0='!f() { echo username=x-access-token; echo "password=$GOFER_EXTENSION_GITHUB_TOKEN"; }; f'

REPO_URL="${GOFER_EXTENSION_GITHUB_CLONE_URL:-https://github.com/my-org/my-repo.git}"
COMMIT="${GOFER_EXTENSION_GITHUB_SHA:-${COMMIT:-main}}"
`

pipeline.Task(sdk.NewTask("build", "alpine:3.22").
    Run("apk add --no-cache git").
    Script(setupGit + `
        git init -q repo && cd repo
        git fetch -q --depth 1 "$REPO_URL" "$COMMIT"
        git checkout -q FETCH_HEAD
    `))
```

A run you start by hand of a private repository needs a token too. Pass one as a secret variable, which asks for it
without echoing it: `gofer pipeline run my-pipeline --secret-variable GOFER_EXTENSION_GITHUB_TOKEN`. A
[fine-grained token](https://docs.github.com/en/authentication/keeping-your-account-and-data-secure/managing-your-personal-access-tokens)
limited to the one repository is the safest kind to use.

Two things about the token to keep in mind:

- **It lasts an hour.** Github makes it when the event arrives, so a task that starts more than an hour later, like
  one in a run that waited in the queue, can't clone with it. Clone in the run's first task and share the checkout,
  as in [option 2](#getting-the-code), or use a [deploy key](#without-the-github-extension) for pipelines that
  start late.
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

Then hand it to the task as a variable and point git at it:

```go
// Runs started by the Github extension build the commit it names; any other run builds main, or whatever is passed
// with `gofer pipeline run my-pipeline -v COMMIT=<branch, tag or commit>`.
const setupGit = `
set -eu
mkdir -p ~/.ssh
printf '%s\n' "$DEPLOY_KEY" > ~/.ssh/deploy_key   # Secrets are stored without the trailing newline ssh requires.
chmod 600 ~/.ssh/deploy_key
printf '%s\n' "$KNOWN_HOSTS" > ~/.ssh/known_hosts
export GIT_SSH_COMMAND="ssh -i ~/.ssh/deploy_key -o UserKnownHostsFile=$HOME/.ssh/known_hosts"

REPO_URL="git@github.com:my-org/my-repo.git"
COMMIT="${GOFER_EXTENSION_GITHUB_SHA:-${COMMIT:-main}}"
`

// The variables every task that talks to the repo needs.
var gitAccess = map[string]string{
    "DEPLOY_KEY":  sdk.PipelineSecret("deploy_key"),
    "KNOWN_HOSTS": sdk.PipelineObject("known_hosts"),
}

pipeline.Task(sdk.NewTask("build", "alpine:3.22").
    Run("apk add --no-cache git openssh-client").
    Variables(gitAccess).
    Script(setupGit + `
        git init -q repo && cd repo
        git fetch -q --depth 1 "$REPO_URL" "$COMMIT"
        git checkout -q FETCH_HEAD
    `))
```

**Pin the host's SSH keys instead of turning off host checking.** It's tempting to add
`-o StrictHostKeyChecking=no`, but then anyone who can intercept the connection can feed your task whatever code
they like. Grab the host's keys once, check their fingerprints against the ones the host publishes (Github lists
theirs in its docs under "Github's SSH key fingerprints"), and store them as a pipeline object:

```bash
ssh-keyscan -t ed25519,ecdsa,rsa github.com > ./github_known_hosts
ssh-keygen -lf ./github_known_hosts      # Compare these against the published fingerprints before going on.
gofer pipeline object put known_hosts ./github_known_hosts --pipeline my-pipeline
```

If the host ever rotates its keys, clones fail with a host key error until you redo this. That's the check working.

**To share a key across pipelines**, store it as a global secret limited to the namespaces that need it, as in
[prefer pipeline secrets over global ones](./secrets_and_access.md#prefer-pipeline-secrets-over-global-ones), and use
`sdk.GlobalSecret("team_a_deploy_key")` in place of `sdk.PipelineSecret`. Keep shared keys read-only, since every
pipeline in those namespaces can read them.

**The key has to end in a newline.** Gofer trims trailing newlines from secrets and ssh won't read a key without
one, which is why `setupGit` writes it with `printf '%s\n'`. A key that's off shows up as "error in libcrypto" or
"invalid format".

**A deploy key only opens one repo.** Submodules or private dependencies in other repos need their own access, like
a second deploy key, or a fine-grained token that covers just those repos.

**HTTPS with a token of your own works too**, and skips the SSH setup. Store a
[fine-grained token](https://docs.github.com/en/authentication/keeping-your-account-and-data-secure/managing-your-personal-access-tokens)
limited to the one repository as a pipeline secret, and use the extension's `setupGit` from the section above with
`password=$GITHUB_TOKEN` and `"GITHUB_TOKEN": sdk.PipelineSecret("github_token")` in the task's variables. Personal
access tokens are tied to someone's account, so they break when that person leaves, and they often reach more
repositories than the pipeline needs unless you limit them.

## Getting the code

These work with either `setupGit`. The examples are written for the Github extension; without it, the checkout task
also needs `openssh-client` in its `Run` and `Variables(gitAccess)`. Start with the first option and only move down
the list when it's actually too slow.

**1. Fetch just the commit you need.** This is what both examples above do. It's fast enough for most repositories
and it's the most correct option: you build exactly the commit that triggered the run, not whatever the branch points
to by the time the task starts.

For large repos, add `--filter=blob:none` to download file contents only as they're needed, and use
`git sparse-checkout` to check out only the directories the task uses:

```bash
git fetch -q --depth 1 --filter=blob:none "$REPO_URL" "$COMMIT"
git sparse-checkout set services/api libs/shared
git checkout -q FETCH_HEAD
```

Fetching a commit by its hash works on Github and Gitlab; some self-hosted git servers need
`uploadpack.allowReachableSHA1InWant` turned on first.

**2. Clone once per run and share it.** When several tasks need the code, have one task fetch it into the folder every
task in a run shares, like `/gofer/run/repo`, and have the others depend on that task and read it from there, as in
[passing data between tasks](./passing_data_between_tasks.md#files-and-directories). Every task sees the same tree and
your git host only gets hit once per run. Only the checkout task needs git or the repository's credentials.

```go
pipeline.Task(sdk.NewTask("checkout", "alpine:3.22").
    Run("apk add --no-cache git").
    Script(setupGit + `
        git init -q /gofer/run/repo && cd /gofer/run/repo
        git fetch -q --depth 1 "$REPO_URL" "$COMMIT"
        git checkout -q FETCH_HEAD
    `))

pipeline.Task(sdk.NewTask("test", "golang:1.25").
    DependsOn("checkout", sdk.RequiredParentStatusSuccess).
    Script(`cd /gofer/run/repo && go test ./...`))

pipeline.Task(sdk.NewTask("vet", "golang:1.25").
    DependsOn("checkout", sdk.RequiredParentStatusSuccess).
    Script(`cd /gofer/run/repo && go vet ./...`))
```

The [run folder example pipeline](https://github.com/clintjedwards/gofer/tree/main/examplePipelines/go/run_folder)
does this end to end, with a sparse checkout and a dependency cache shared between tasks.

**3. Cache the repository across runs.** Keep the repo as a pipeline object. Each run downloads it, fetches only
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
- The cache never holds the repository's credentials, since neither `setupGit` saves them in the repo's config.

**4. Copy it into the image.** For code that sits next to your pipeline config and only needs updating when you run
`gofer up`, like shared scripts or tooling,
[`Copy`](../../ref/pipeline_configuration/tasks.md#copying-files-and-running-commands) puts it in the task's image and
skips the download entirely. The image has the files as they were at that `gofer up`, so this doesn't fit code a run is
meant to test.

```go
pipeline.Task(sdk.NewTask("deploy", "alpine:3.22").
    Copy("./scripts", "/scripts").
    Script(`/scripts/deploy.sh`))
```

**5. Run a git caching proxy.** For very large repos, or many runs close together, a caching proxy near your
container hosts (like [git-cache-http-server](https://github.com/jonasmalacofilho/git-cache-http-server)) serves
clones locally and only goes back to the real host for new commits.

## Things that trip people up

- **Shallow clones have no history or tags.** `git describe`, changelogs, and anything that diffs against the main
  branch fail or give odd answers after `--depth 1`. Drop `--depth 1` and keep `--filter=blob:none`; you get the
  full history without the file contents, which is still quick, and `git fetch -q --tags "$REPO_URL"` brings the tags.
- **Git refuses checkouts made by another user.** If a later task's image runs as someone other than the user that
  cloned the repo, git stops with "detected dubious ownership in repository". Have that task trust the folder first:
  `git config --global --add safe.directory /gofer/run/repo`.
