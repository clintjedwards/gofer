# Checks

Each run is reported to Github as a check on the commit it ran for, named after the subscription. Checks show on pull
requests, next to commits in the repository's history, and on releases' commits. Set `report_checks=false` to turn
them off. A draft release has no commit yet, so it doesn't get one.

A check follows its run from start to finish:

- **Queued** while the run waits to start.
- **In progress** once it starts, with a table of its tasks that fills in as each one finishes, like
  `Run #12 is running: 2 of 5 tasks done`.
- **Done** when the run ends, passing or failing with it. A run that was cancelled or skipped shows as cancelled, since
  Github would count a skipped check as passing and let a pull request that requires it merge. A run cancelled because
  a newer commit [superseded it](subscriptions.md#superseded-runs) says which run replaced it.

When a task fails, the check includes the last 50 lines of its output, so you can see what went wrong without leaving
Github. If [`gofer_url`](setup.md#extension-configuration) is set, the check's "Details" link opens the run in Gofer.

The extension checks on the run every few seconds (see `check_poll_interval_seconds`), but only calls Github when
something about the check changed, which is a handful of times per run.

Checks have the buttons you'd expect. Github only shows them to people with write access to the repository.

- **Cancel run**, on the check's page while the run is queued or going, cancels the run in Gofer. The check then
  shows as cancelled.
- **Re-run** on a finished check, or **Re-run all checks** for the commit, starts a new run of the same commit with
  the same variables, and reports it as a new check in the old one's place. The subscription has to still exist; a
  check from a subscription that's since been removed can't start runs.

The extension keeps each check it's following in its [object store](../../../object_store/index.html) until the
check is finished, so if the extension restarts while a run is going, for example because Gofer restarted, it picks
the check back up and finishes it. That holds even if the subscription was removed in the meantime, since a check
left in progress would keep a pull request that requires it from merging.
