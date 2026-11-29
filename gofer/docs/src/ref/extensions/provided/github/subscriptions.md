# Subscriptions

A subscription says which of a repository's events start runs of a pipeline. It's made with
`gofer pipeline subscribe <pipeline> github <subscription id>`, with each setting passed as `-s key=value`. Lists are
comma separated, like `-s "events=push,pull_request"`. The subscription's ID is also the name of the
[checks](checks.md) its runs report.

| Key                    | Default                         | Description                                                                                                  |
| ---------------------- | ------------------------------- | ------------------------------------------------------------------------------------------------------------ |
| repository             | Required                        | The repository to start runs for, like `clintjedwards/gofer`.                                                |
| events                 | Required                        | Which events start runs: any of `push`, `pull_request`, and `release`.                                       |
| branches               | every branch                    | Only start runs for pushes to these branches, and pull requests opened against them. See [filtering](#filtering-which-events-start-runs). |
| tags                   | every tag                       | Only start runs for pushes of these tags.                                                                    |
| paths                  | any change                      | Only start runs for pushes and pull requests that change a file matching these.                              |
| pull_request_actions   | `opened,synchronize,reopened`   | Which [pull request actions](https://docs.github.com/en/webhooks/webhook-events-and-payloads#pull_request) start runs. The default is the ones that change the pull request's code. |
| release_actions        | `published`                     | Which [release actions](https://docs.github.com/en/webhooks/webhook-events-and-payloads#release) start runs.  |
| report_checks          | `true`                          | Whether each run is reported to Github as a [check](checks.md) on the commit it ran for.                       |
| cancel_superseded_runs | true for pull requests, false for pushes | Whether a new run cancels this subscription's unfinished runs for the same pull request or branch. See [superseded runs](subscriptions.md#superseded-runs). |

Settings are checked when you subscribe, so a misspelled setting, event, or action is an error rather than a
pipeline that quietly never runs.

## Example

Run the tests on every pull request into `main`, and on every push to it:

```bash
gofer pipeline subscribe simple github run-tests \
    -s "repository=clintjedwards/experimental" \
    -s "events=push,pull_request" \
    -s "branches=main"
```

## Filtering which events start runs

`branches`, `tags`, and `paths` take patterns, the same kind Github Actions uses. `*` matches anything but a `/`, and
`**` matches anything, so `release/*` is `release/1.0` but not `release/1.0/hotfix`, and `src/**` is every file under
`src`. `**/*.md` is every Markdown file, wherever it is.

A pattern that starts with `!` excludes what it matches. Patterns are checked in order and the last one to match
decides, so `docs/**,!docs/drafts/**` is everything in `docs` except its drafts. If the first pattern excludes,
everything it doesn't exclude matches, so `!docs/**` on its own is any file outside `docs`.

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

## Pull requests from forks

Pull requests only start runs when their branch is in the repository itself. Pull requests from forks are ignored,
and the extension logs that it skipped them.

A pull request from a fork still sends its webhook from your repository, so without this anyone could open one on a
public repository and have your pipeline run their code with your pipeline's secrets. Pushing a branch to the
repository takes write access, so pull requests from its own branches come from people who could already change the
code.

## Superseded runs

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

## Subscriptions the extension can't load

The extension loads every subscription from Gofer when it starts. If one's settings aren't valid anymore, for example
after an upgrade renamed a setting, the extension skips it and logs an error naming the pipeline, so the rest keep
working. Gofer still shows the skipped subscription as active, so if a pipeline stops running, check
`gofer extension logs github`. Remove the subscription and subscribe again with valid settings to fix it.
