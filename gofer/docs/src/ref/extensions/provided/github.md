# Github <small>_Extension_</small>

The Github extension allows Gofer pipelines to be run on
[Github webhook events.](https://docs.github.com/en/developers/webhooks-and-events/webhooks/webhook-events-and-payloads)
This makes it possible to write event driven workloads that depend on an action happening on Github.

See the [events section below](#events) for all supported events and the environment variables they pass to each
pipeline.

<div class="box note">
  <div class="text">
  <strong>Note:</strong>

  <p>Due to the nature of Github's API and webhooks, you'll need to first set up a new Github app to use with Gofer's
  Github extension.</p>
  <i>

  Steps to accomplish this can be found in the [setup section.](#setting-it-up)

  </i>
  </div>
</div>

<div class="box danger">
  <div class="text">
  <strong>Danger:</strong>

  <p>

  The Github extension requires the [external events feature](../../server_configuration/external_events.md) of Gofer in
  order to accept webhooks from Github's servers. This requires your application to take traffic from external,
  potentially unknown sources.

  Visit the [external events page](../../server_configuration/external_events.md) for more information on how to
  configure Gofer's external events endpoint.

  If Github is your only external extension, to increase security consider
  [limiting the IP addresses](https://docs.github.com/en/authentication/keeping-your-account-and-data-secure/about-githubs-ip-addresses)
  that can access Gofer's external events endpoint.
  </p>
  </div>
</div>

## Pipeline Configuration

Lists are comma separated, like `-s "events=push,pull_request"`.

| Key                    | Default                         | Description                                                                                                  |
| ---------------------- | ------------------------------- | ------------------------------------------------------------------------------------------------------------ |
| repository             | Required                        | The repository to start runs for, like `clintjedwards/gofer`.                                                |
| events                 | Required                        | Which events start runs: any of `push`, `pull_request`, and `release`.                                       |
| branches               | every branch                    | Only start runs for pushes to these branches, and pull requests opened against them. See [filtering](#filtering-which-events-start-runs). |
| tags                   | every tag                       | Only start runs for pushes of these tags.                                                                    |
| paths                  | any change                      | Only start runs for pushes and pull requests that change a file matching these.                              |
| pull_request_actions   | `opened,synchronize,reopened`   | Which [pull request actions](https://docs.github.com/en/webhooks/webhook-events-and-payloads#pull_request) start runs. The default is the ones that change the pull request's code. |
| release_actions        | `published`                     | Which [release actions](https://docs.github.com/en/webhooks/webhook-events-and-payloads#release) start runs.  |
| report_checks          | `true`                          | Whether each run is reported to Github as a [check](#checks) on the commit it ran for.                       |
| cancel_superseded_runs | true for pull requests, false for pushes | Whether a new run cancels this subscription's unfinished runs for the same pull request or branch. See [superseded runs](#superseded-runs). |

Settings are checked when you subscribe, so a misspelled setting, event, or action is an error rather than a
pipeline that quietly never runs.

### Example

Run the tests on every pull request into `main`, and on every push to it:

```bash
gofer pipeline subscribe simple github run-tests \
    -s "repository=clintjedwards/experimental" \
    -s "events=push,pull_request" \
    -s "branches=main"
```

### Filtering which events start runs

`branches`, `tags`, and `paths` take patterns, the same kind Github Actions uses. `*` matches anything but a `/`, and
`**` matches anything, so `release/*` is `release/1.0` but not `release/1.0/hotfix`, and `src/**` is every file under
`src`. `**/*.md` is every Markdown file, wherever it is.

A pattern that starts with `!` excludes what it matches. Patterns are checked in order and the last one to match
decides, so `docs/**,!docs/drafts/**` is everything in `docs` except its drafts. If the first pattern excludes, everything
it doesn't exclude matches, so `!docs/**` on its own is any file outside `docs`.

- **branches**: For a push, the branch pushed to. For a pull request, the branch it's opened against, so
  `branches=main` means pull requests into `main`, whatever their own branch is called.
- **tags**: For a push of a tag.
- **paths**: For a push, the files its commits changed. For a pull request, the files it changes, which the extension
  asks Github for when a subscription has `paths`. A renamed file counts under both names, so moving a file out of a
  folder counts as a change to that folder.

Pushes follow the same rule as Github Actions: if a subscription sets `branches` but not `tags`, pushes of tags don't
start runs, and if it sets `tags` but not `branches`, pushes to branches don't. With neither, every push does. Releases
aren't filtered by any of the three; use `release_actions` for those.

When the extension can't tell which files changed, the run starts anyway. That happens when Github's list might be
missing some, like a push of more than 2048 commits or a pull request that changes more than 3000 files, when a push
has no commits of its own, like a new branch made from an existing one, or when asking Github for a pull request's
files fails. Running when it didn't need to costs a run; not running would leave a change untested without anyone
knowing.

### Pull requests from forks

Pull requests only start runs when their branch is in the repository itself. Pull requests from forks are ignored,
and the extension logs that it skipped them.

A pull request from a fork still sends its webhook from your repository, so without this anyone could open one on a
public repository and have your pipeline run their code with your pipeline's secrets. Pushing a branch to the
repository takes write access, so pull requests from its own branches come from people who could already change the
code.

### Superseded runs

When a new run starts for a pull request, usually because it got a new commit, the pull request's unfinished runs are
cancelled, since the older commit is never going to merge and its result no longer matters. Only runs from the same
subscription are cancelled, and only ones that started before the new run, so if two pushes land close together the
newest run is the one that keeps going.

Pushes don't cancel each other unless you turn it on, since a push to a branch like `main` might be deploying, and
stopping a deploy halfway is worse than letting it finish. Set `cancel_superseded_runs` on the subscription to change
either default:

```bash
# Only keep the newest run for each branch pushed to.
gofer pipeline subscribe simple github build-branches \
    -s "repository=clintjedwards/experimental" \
    -s "events=push" \
    -s "cancel_superseded_runs=true"
```

Releases and pushes to tags never cancel other runs. Re-running a check doesn't either, though a later push still
cancels the re-run.

### Checks

Each run is reported to Github as a check on the commit it ran for, named after the subscription. Checks show on pull
requests, next to commits in the repository's history, and on releases' commits. Set `report_checks=false` to turn
them off. A draft release has no commit yet, so it doesn't get one.

A check follows its run from start to finish:

- **Queued** while the run waits to start.
- **In progress** once it starts, with a table of its tasks that fills in as each one finishes, like
  `Run #12 is running: 2 of 5 tasks done`.
- **Done** when the run ends, passing or failing with it. A run that was cancelled or skipped shows as cancelled, since
  Github would count a skipped check as passing and let a pull request that requires it merge. A run cancelled because
  a newer commit [superseded it](#superseded-runs) says which run replaced it.

When a task fails, the check includes the last 50 lines of its output, so you can see what went wrong without leaving
Github. If [`gofer_url`](#extension-configuration) is set, the check's "Details" link opens the run in Gofer.

The extension checks on the run every few seconds (see `check_poll_interval_seconds`), but only calls Github when
something about the check changed, which is a handful of times per run.

Checks have the buttons you'd expect. Github only shows them to people with write access to the repository.

- **Cancel run**, on the check's page while the run is queued or going, cancels the run in Gofer. The check then
  shows as cancelled.
- **Re-run** on a finished check, or **Re-run all checks** for the commit, starts a new run of the same commit with
  the same variables, and reports it as a new check in the old one's place. The subscription has to still exist; a
  check from a subscription that's since been removed can't start runs.

If the extension restarts while a run is going, for example because Gofer restarted, it stops following that run and
the check stays in progress. Starting a new run gives the commit a new check.

### Subscriptions the extension can't load

The extension loads every subscription from Gofer when it starts. If one's settings aren't valid anymore, for example
after an upgrade renamed a setting, the extension skips it and logs an error naming the pipeline, so the rest keep
working. Gofer still shows the skipped subscription as active, so if a pipeline stops running, check
`gofer extension logs github`. Remove the subscription and subscribe again with valid settings to fix it.

## Extension Configuration

The Github extension isn't installed by default. It requires a
[Github app](https://docs.github.com/en/developers/apps/getting-started-with-apps/about-apps) of your own; the
[setup walkthrough below](#setting-it-up) covers creating one and installing the extension.

| Key                | Default  | Secret | Description                                                                                                                                         |
| ------------------ | -------- | ------ | --------------------------------------------------------------------------------------------------------------------------------------------------- |
| app_id             | Required | no     | The Github app's ID, shown on the app's settings page.                                                                                              |
| app_key            | Required | yes    | The Github app's private key in PEM format, exactly as Github gives it to you.                                                                      |
| app_webhook_secret | Required | yes    | The webhook secret set on the Github app. Gofer uses it to verify that webhooks really came from Github. It should be a long, random string.        |
| gofer_url          |          | no     | Where people reach Gofer's web UI, like `https://gofer.example.com`. When set, each check run links to its run's page in Gofer. When not, check runs have no link. |
| check_poll_interval_seconds | 5 | no | How often, in seconds, the extension checks on a run to keep its [check](#checks) up to date. Checking only calls Gofer; Github is only called when something about the check changed, so this doesn't affect Github's rate limits. |

Secret settings must be [global secret references](../index.html#secrets) like `global_secret{{github-app-key}}`.

### Example

```toml
[[extensions.install]]
id = "github"
[extensions.install.settings]
app_id = "112348"
app_key = "global_secret{{github-app-key}}"
app_webhook_secret = "global_secret{{github-app-webhook-secret}}"
gofer_url = "https://gofer.example.com"
```

<div class="box note">
  <div class="text">
  <strong>Note:</strong>

  <p>Before Gofer 0.12 the private key had to be base64 encoded. It's now passed exactly as Github gives it to you;
  store the original <code>.pem</code> file, not the base64 version.</p>
  </div>
</div>

### Setting it up

Due to the nature of Github's API and webhooks, you'll need to first set up a new Github app to use with Gofer's Github
extension. Once this app has been set up, you'll have everything you need to configure the extension.

#### 1. Create the Github app

Fill this in and it opens Github's "Register new GitHub App" page with the webhook, permissions, and events already set.

<form id="github-app-form" class="github-app-form">
  <label>App name
    <input name="app_name" required placeholder="Gofer (example.com)">
  </label>
  <small>Github app names are unique across all of Github, so add something that's yours.</small>
  <label>Gofer's external events address
    <input name="events_address" type="url" required placeholder="https://gofer.example.com:8081">
  </label>
  <small>Where Github can reach Gofer's <a href="../../server_configuration/external_events.html">external events</a>
  listener. The webhook goes to <code>/api/external/github</code> on it.</small>
  <label>Organization
    <input name="org" placeholder="Leave empty to create the app on your personal account">
  </label>
  <button type="submit">Open Github</button>
</form>

<script>
  // Github fills in the new app form from URL parameters; everything except the webhook secret can be set this way.
  // https://docs.github.com/en/apps/sharing-github-apps/registering-a-github-app-using-url-parameters
  document.getElementById("github-app-form").addEventListener("submit", function (event) {
    event.preventDefault();
    const fields = event.target.elements;

    const org = fields["org"].value.trim();
    const base = org
      ? "https://github.com/organizations/" + encodeURIComponent(org) + "/settings/apps/new"
      : "https://github.com/settings/apps/new";

    const params = new URLSearchParams({
      name: fields["app_name"].value.trim(),
      description: "Runs Gofer pipelines on Github events and reports their results as checks.",
      url: "https://gofer.clintjedwards.com",
      public: "false",
      webhook_active: "true",
      webhook_url: fields["events_address"].value.trim().replace(/\/+$/, "") + "/api/external/github",
      checks: "write",
      contents: "read",
      pull_requests: "read",
      metadata: "read",
    });
    for (const githubEvent of ["push", "pull_request", "release"]) {
      params.append("events[]", githubEvent);
    }

    window.open(base + "?" + params.toString(), "_blank", "noopener");
  });
</script>

Then, on Github's page:

- **Webhook secret**: Github doesn't let a link fill this in. Use a long random string, like the output of
  `openssl rand -hex 32`, and keep it for step 3.
- Click **Create GitHub App**.
- **App ID**: Shown at the top of the new app's settings page. You'll need it in step 4.
- **Private keys**: Click "Generate a private key" and keep the `.pem` file Github gives you for step 3.

These are the permissions and events the link sets, in case you'd rather fill in the form yourself or check an
existing app:

| Permission    | Access         | Why                                                         |
| ------------- | -------------- | ----------------------------------------------------------- |
| Checks        | Read and write | Reports runs as checks on the commit they ran for.          |
| Contents      | Read-only      | Github only sends push and release events with this.        |
| Pull requests | Read-only      | Github only sends pull request events with this.            |
| Metadata      | Read-only      | Every Github app has this; Github adds it if you don't.     |

Subscribe to the **Push**, **Pull request**, and **Release** events. Those are the
[events the extension supports](#events).

<div class="box note">
  <div class="text">
  <strong>Note:</strong>

  <p>

  If you need a logo for your new Github application you're welcome to use [logo-small](../../../assets/logo-small.png)
  </p>
  </div>
</div>

#### 2. Install the app

Once the Github application has been created,
[install it](https://docs.github.com/en/developers/apps/managing-github-apps/installing-github-apps) on the account or
organization that owns the repositories you want Gofer to build. "Install App" is in the sidebar of the app's settings
page. Choosing only the repositories you have pipelines for keeps the app's access to a minimum.

Every webhook says which installation it came from, so one app can be installed on as many accounts and organizations
as you like and Gofer doesn't need to be told about them. Github only lets you install an app outside the account that
owns it if the app's "Where can this GitHub App be installed?" setting is "Any account". Webhooks from repositories no
pipeline subscribes to are ignored.

#### 3. Store the secrets

Put the private key and webhook secret in Gofer's global secret store. Leaving out the value prompts for it, which
keeps it out of your shell history.

```bash
gofer secret global put github-app-key < ~/Downloads/myorg-gofer.2022-01-24.private-key.pem
gofer secret global put github-app-webhook-secret
```

#### 4. Add the extension to Gofer's config

Add an `[[extensions.install]]` entry like the [example above](#example), with your app ID and
references to the two secrets. github comes with Gofer, so it doesn't need a `manifest`.

`gofer extension manifest github` prints this block for you, with every setting documented.

#### 5. Reload

```bash
gofer extension reload
```

Gofer shows the extension it's about to install and its settings; confirm, and it starts. If it doesn't,
`gofer extension list` shows why and `gofer extension logs github` shows what the extension itself reported.

When it starts, the extension checks the app ID and private key with Github and won't start if Github rejects them.
Its logs then show which app it signed in as, plus a warning for each permission or event from
[step 1](#1-create-the-github-app) the app is missing. Github silently skips events an app isn't subscribed to, so
those warnings are the only sign of why a pipeline never runs.

To check that Github's webhooks reach Gofer, open the app's settings, go to **Advanced**, and redeliver the `ping`
under "Recent Deliveries". `gofer extension logs github` should show `received ping from Github`. Github sent that ping
when you created the app, before the extension was running, so it's normal for that first delivery to show as failed.

## Events

The extension starts runs on `push`, `pull_request`, and `release` events, and passes details about the event to every
task in the run as environment variables. Most of them come straight from
[the event's webhook payload](https://docs.github.com/en/webhooks/webhook-events-and-payloads).

Pushes that delete a branch or tag don't start runs, since there's nothing to build.

### Variables for every event

These are set the same way whichever event started the run, so a pipeline that runs on more than one event can check
out its code without caring which one it was:

```bash
git fetch --depth 1 "$GOFER_EXTENSION_GITHUB_CLONE_URL" "$GOFER_EXTENSION_GITHUB_SHA"
git checkout FETCH_HEAD
```

Private repositories need credentials to clone. A
[deploy key](https://docs.github.com/en/authentication/connecting-to-github-with-ssh/managing-deploy-keys#deploy-keys)
works well: add the public half to the repository as a read-only deploy key, store the private half as a pipeline
secret, and give the task a variable that
[pulls from that secret](../../pipeline_configuration/tasks.html#using-secrets-and-objects-in-variables), like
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

What the commit and ref are for each event:

- **push**: The newest commit pushed, and the branch or tag pushed to.
- **pull_request**: The newest commit on the pull request's branch, and that branch. Branches can move after the event
  is sent, so build from `GOFER_EXTENSION_GITHUB_SHA` rather than the branch to test exactly what the event was for.
- **release**: The commit the release's tag points to, and the tag. The commit is looked up from Github when the event
  arrives; if that fails no runs start, and the delivery shows as failed on the app's Advanced settings page, where it
  can be redelivered. Draft releases have no tag yet, so their commit is empty.

### Variables for each event

| Event        | Variables                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| ------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| pull_request | `GOFER_EXTENSION_GITHUB_PULLREQUEST_NUMBER`<br/>`GOFER_EXTENSION_GITHUB_PULLREQUEST_BASE_REF`<br/>`GOFER_EXTENSION_GITHUB_PULLREQUEST_HEAD_REF`<br/>`GOFER_EXTENSION_GITHUB_PULLREQUEST_HEAD_SHA`<br/>`GOFER_EXTENSION_GITHUB_PULLREQUEST_AUTHOR_USERNAME`<br/>`GOFER_EXTENSION_GITHUB_PULLREQUEST_AUTHOR_EMAIL`<br/>`GOFER_EXTENSION_GITHUB_PULLREQUEST_AUTHOR_NAME`                                                                                                                                                                          |
| push         | `GOFER_EXTENSION_GITHUB_HEAD_COMMIT_ID`<br/>`GOFER_EXTENSION_GITHUB_HEAD_COMMIT_AUTHOR_NAME`<br/>`GOFER_EXTENSION_GITHUB_HEAD_COMMIT_AUTHOR_EMAIL`<br/>`GOFER_EXTENSION_GITHUB_HEAD_COMMIT_AUTHOR_USERNAME`<br/>`GOFER_EXTENSION_GITHUB_HEAD_COMMIT_COMMITTER_NAME`<br/>`GOFER_EXTENSION_GITHUB_HEAD_COMMIT_COMMITTER_EMAIL`<br/>`GOFER_EXTENSION_GITHUB_HEAD_COMMIT_COMMITTER_USERNAME`                                                        |
| release      | `GOFER_EXTENSION_GITHUB_RELEASE_TAG_NAME`<br/>`GOFER_EXTENSION_GITHUB_RELEASE_TARGET_COMMITISH`<br/>`GOFER_EXTENSION_GITHUB_RELEASE_AUTHOR_LOGIN`<br/>`GOFER_EXTENSION_GITHUB_RELEASE_CREATED_AT`<br/>`GOFER_EXTENSION_GITHUB_RELEASE_PUBLISHED_AT`                                                                                                                                                                                          |

<style>
.box {
    padding: 10px 15px;
    margin: 10px 0;
    align-items: center;
}

.note {
    border-left: 5px solid #0074d9;
}

.danger {
    border-left: 5px solid #FF6961;
}

.github-app-form {
    display: flex;
    flex-direction: column;
    gap: 6px;
    max-width: 480px;
    margin: 16px 0;
    padding: 12px 15px;
    border-left: 5px solid #0074d9;
}

.github-app-form label {
    display: flex;
    flex-direction: column;
    gap: 4px;
    margin-top: 6px;
    font-weight: bold;
}

.github-app-form input {
    padding: 6px 8px;
    font: inherit;
    font-weight: normal;
    color: var(--fg);
    background: var(--bg);
    border: 1px solid var(--quote-border, #ccc);
}

.github-app-form button {
    align-self: flex-start;
    margin-top: 10px;
    padding: 6px 14px;
    font: inherit;
    cursor: pointer;
}
</style>
