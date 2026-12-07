# Start a Run

Now that we've set up Gofer, defined our pipeline, and registered it we're ready to actually run our containers.

## Press start

```bash
gofer pipeline run simple
```

To stay with the run until it's done, add `--wait`:

```bash
gofer pipeline run simple --wait
```

It shows each task as it starts and finishes, along with the newest line of output from the ones running. If the
run doesn't succeed it prints what went wrong and exits with 1, so it also works in scripts. Ctrl-C only stops the
waiting; the run keeps going.

## What happens now?

When you start a run Gofer will start all your tasks according to their dependencies, each one as a container on your
local instance of Docker.

Your run should be chugging along now!

## Watch it in the browser

The easiest way to follow a run is the web UI:

```bash
gofer web simple
```

This opens the pipeline's page. Click the newest run to see each task's state and logs as they happen, or use
`gofer web simple <run_id>` to go straight to a run.

## Or from the terminal

`gofer fetch` is a shortcut for looking things up. Each argument goes one level deeper (pipeline, then run, then
task), and a `+` on the end lists everything at the next level instead.

#### View details about the pipeline:

```bash
gofer fetch simple
```

#### List the pipeline's runs:

```bash
gofer fetch simple +
```

#### View details about run 1:

```bash
gofer fetch simple 1
```

#### List the tasks that ran in run 1:

```bash
gofer fetch simple 1 +
```

#### View the details of one task, including the environment variables it was given:

```bash
gofer fetch simple 1 simple-task
```

#### Show a task's output:

```bash
gofer task logs simple 1 simple-task
```

Add `--tail 50` to see only the end of a long log. [Reading task logs](../cli/index.html#reading-task-logs) has more,
like searching through them.

## When something goes wrong

If a run fails, `gofer run debug simple 1` shows what happened: every task's result, why any were skipped, and the
last lines of output from the ones that failed. The [troubleshooting](../troubleshooting.md) page has more.
