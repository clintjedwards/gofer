# Troubleshooting Gofer

This page provides various tips on how to troubleshoot and find issues/errors within Gofer.

## Debugging runs

When a run fails, start with:

```bash
gofer run debug <pipeline_id> <run_id>
```

It prints a timeline of every task in the run, then details on each task that failed, was cancelled, or was skipped,
including the last few lines of output from the failed ones. Skipped tasks show which dependency wasn't met, and
tasks that failed before starting show why (like a secret or object that doesn't exist).

From there:

- `gofer task logs <pipeline_id> <run_id> <task_id>` shows a task's full output. Add `--tail 50` to only see the end
  of it, which is much faster for long running tasks. [Reading task logs](./cli/index.html#reading-task-logs) covers
  searching and filtering them with `less`.
- `gofer task get <pipeline_id> <run_id> <task_id>` shows the exact variables the task's container was given, and
  how long the task spent in each phase.
- `gofer task attach <pipeline_id> <run_id> <task_id>` opens a shell in a task's container while it's still running,
  if the server allows it (`api.allow_task_attach`).

### Slow runs

When a run takes longer than it should, the timeline in `gofer run debug` (and on the run's page in the web UI) splits
each task into the time it spent waiting on its dependencies, setting up, and running. Setting up is everything
between a task being ready to go and its container running: resolving secrets and objects, loading the image into
Docker, and starting the container. `gofer task get` breaks that down further, so a slow image load stands out. It's
usually a large image running for the first time on that Docker.

If the run itself took a while to begin, it was probably queued behind the pipeline's parallelism limit; the run's
start time shows how long it waited.

### Runs won't start

`gofer context` and the web UI both show when Gofer isn't accepting new runs, for instance while an admin has drained
it before an upgrade. Queued runs wait until it is again.

## Debugging builds

When `gofer up` can't build a task's image, it shows why, the last lines the failing step printed, and where the full
log is, under `~/.cache/gofer/builds/`. Nothing is registered until every image builds.

- A task whose image Gofer has removed fails to start with a message saying to run `gofer up`, which builds it again.
- If a build behaves as if it's using something old, like a base image whose tag has moved,
  `gofer up --rebuild` builds every task from scratch with empty compiler caches.
- `gofer builder prune` empties the builder's cache to get disk space back, and `gofer builder remove` removes the
  builder entirely; the next build starts a new one.

## Debugging the CLI

If the CLI is acting strangely, `gofer context` shows which server it's talking to and that server's version, who
your token belongs to, which config file was read and where each setting came from. It still prints the local half
when the server can't be reached.

## Debugging extensions

Extensions are simply long running containers that internally wait for an event to happen and then communicate with
Gofer through its API.

There are a few avenues to debug extensions:

- `gofer extension list` shows each extension's state. When one failed to start, the reason column says why; a
  missing global secret or a setting the extension doesn't take shows up there.
- `gofer extension reload --dry-run` rereads Gofer's config and shows which extensions differ from it, and which
  entries have problems, without changing anything.
- `gofer extension logs <id>` will stream an extension's logs.
- Each extension has a `/api/debug` endpoint that dumps debug information about that extension.

## Debugging Tasks

When tasks aren't working quite right, it helps to swap in a task simple enough that it can't be the problem. Any
small image with a shell will do, with a script in place of the real work:

```go
sdk.NewTask("debug", "alpine:3.22").
    Script("printenv")
```

```rust
Task::new("debug", "alpine:3.22").script("printenv")
```

| To check                               | Script                                                 |
| -------------------------------------- | ------------------------------------------------------ |
| What variables and secrets a task gets | `printenv`                                             |
| That failures and alerts work          | `exit 1`                                               |
| What a long running task looks like    | `sleep 60`                                             |
| That following logs works              | `for i in $(seq 30); do echo "line $i"; sleep 1; done` |

### Gofer's debug programs

Gofer also has two small debug programs in
[containers/debug](https://github.com/clintjedwards/gofer/tree/main/containers/debug). They aren't published as
images, so a task builds one itself:

| Program | What it does                                                                                            |
| ------- | ------------------------------------------------------------------------------------------------------- |
| `log`   | Prints `LOGS_HEADER`, then a couple of paragraphs a line at a time, 2 seconds apart, and exits          |
| `wait`  | Waits for `WAIT_DURATION`, a Go duration like `20s`, and exits. It fails with code 42 if that's not set |

`go install` downloads and compiles one in a run step, and `Keep` moves only the binary onto a small base, so the Go
compiler isn't in the task's image:

```go
sdk.NewTask("debug-log", "golang:1").
    Run("go install github.com/clintjedwards/gofer/containers/debug/log@latest").
    Keep([]string{"/go/bin/log"}, "debian:13-slim").
    Command("/go/bin/log").
    Variables(map[string]string{"LOGS_HEADER": "Hello from the debug task"})
```

```rust
Task::new("debug-log", "golang:1")
    .run("go install github.com/clintjedwards/gofer/containers/debug/log@latest")
    .keep(["/go/bin/log"], "debian:13-slim")
    .command(vec!["/go/bin/log".into()])
    .variables(vec![("LOGS_HEADER", "Hello from the debug task")])
```

For `wait`, swap `log` for `wait` in the paths and set `WAIT_DURATION`. Gofer only builds the task again when its
config changes, so `@latest` is checked the first time and whenever you edit the task, not on every `gofer up`. The
[example pipelines](https://github.com/clintjedwards/gofer/tree/main/examplePipelines) build both from the repo
instead, with `Copy`, since they sit next to the source.
