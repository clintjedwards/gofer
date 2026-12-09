# TODO

Everything here is grouped by area, with things that are broken today in their own section at the top. Each item
says what the problem is now and what might fix it. A fix listed here is an idea, not a decision; most haven't been
looked at closely yet. Items marked **Needs design** need a session before anyone writes code.

When an item is done, delete it. Git history has the record.

## Bugs

Things that do the wrong thing today, even if rarely.

### Events can be lost when the sqlite write connection is busy

**Problem:** `EventBus::publish` only broadcasts an event after it's saved, and saving waits on the same single write
connection everything else uses. If that wait passes sqlx's 30 second acquire timeout, the event is logged and
dropped. Everything runs on events, so a dropped `CompletedTaskExecution` leaves its run stuck in `running` forever.

**Possible fix:** Give the event log its own sqlite database, so saving an event never waits behind other writes.
Broadcasting events without saving them isn't an option, since recovery and history depend on them being stored.

### Image cleanup can delete a blob that was just uploaded

**Problem:** `remove_unless_newer` in `images.rs` checks a file's time and then deletes it. An upload can rename a
fresh copy into place between the two, so the new blob is deleted. The upload still got a 204, and registering the
config fails until the next `gofer up` uploads the blob again.

**Possible fix:** Rename the file aside first, check its time and `is_used` again, and only then delete it.

### Loading a big task image can time out

**Problem:** Loading a task's image into Docker shares `docker.timeout_seconds` (300s by default) with every other
Docker call, and Docker only answers `/images/load` once it has read the whole image. A big image on a slow disk can
fail its task.

**Possible fix:** Give image loads their own Docker client with a much longer timeout, or none.

### The GitHub extension's token can expire mid-run

**Problem:** The extension's installation token lasts an hour and is made when the webhook arrives. A run that waits
in the queue for longer, or a task that starts more than an hour in, gets an expired token.

**Possible fix:** Have Gofer ask the extension for a fresh value when each task starts, instead of the extension
handing one over when the run starts. This is a new extension API, so it likely needs some design.

### Deleting a pipeline leaves its secret values behind

**Problem:** The `secret_store_pipeline_keys` rows cascade away with the pipeline, but nothing deletes the values they
pointed to in the secret store. That covers pipeline secrets and the secret behind the `inject_api_token` token.

**Possible fix:** Delete the values along with the pipeline, plus a sweep for values no row points to, so a delete
that was cut short still gets cleaned up.

### Deleting things leaves object store files behind

**Problem:** Deleting a pipeline, namespace, or extension removes its object rows through the DB cascade, but nothing
deletes the files in the store. They take disk space without counting toward any object size limit.

**Possible fix:** Delete the files along with the rows, and add a sweep that removes store keys with no DB row. The
sweep also catches uploads that finished right before a crash.

## Runs and pipelines

### Canaried deployments

**Problem:** Deploying a config version switches every new run over at once. There's no way to send a share of runs
to the new version first and roll back if it fails.

**Possible fix:** **Needs design.** Deployments already model moving from a start version to an end version, which
is probably where a canary step would go.

### Tasks can't set CPU and memory limits

**Problem:** A task gets whatever Docker gives it, so one heavy task can starve everything else on the machine.

**Possible fix:** Let tasks set CPU and memory limits in the SDKs and pass them to Docker when the container starts.

### A run folder's size has no limit

**Problem:** Docker's local volumes can't be capped, so a run that writes too much fills the disk Docker keeps its
data on. The folder only lasts as long as the run, but a few big runs at once could still do it.

**Possible fix:** Filesystem quotas (like XFS project quotas), or checking the folder's size while the run goes.

### Only linux/amd64 images

**Problem:** Images are always linux/amd64, so tasks can't run on ARM servers.

**Possible fix:** A platform override per task. If Gofer becomes distributed, each machine might need its own
platform too.

## Images and registries

### Identity tokens don't work for base image tasks

**Problem:** Tasks that are only a base image are downloaded with oci-client, which can only trade a username and
password for a registry token. A login that's an identity token (some registries hand these out in place of a
password) only works for tasks built with BuildKit. Identity token support is thin in general.

**Possible fix:** Handle the identity token exchange ourselves before handing a token to oci-client, or find a client
that supports it.

### Extension `registry_auth` is untested against a real registry

**Problem:** It hasn't been tried against a real private registry, so it may not work.

**Possible fix:** Try it against one, and add a test if a local private registry is easy enough to stand up.

## Extensions

### Extensions should declare the roles they need

**Problem:** Operators have to know which extra roles an extension needs and list them in `additional_roles`
themselves.

**Possible fix:** **Needs design.** Let extension manifests declare the roles they need. This could also become a way
to permission extensions per pipeline or per purpose.

### Webhooks are lost while an extension is down

**Problem:** External events (webhooks) that arrive while an extension is down, like while it restarts during a
reload, have nowhere to go.

**Possible fix:** Keep the last N requests per extension with the time they arrived, and hand them over when the
extension starts, letting it decide what to do with them. That covers webhook driven extensions like GitHub.

**Open question:** Time based extensions (cron, interval) are harder, since there's nothing for Gofer to store.
They'd need their own way to notice and handle what they missed while down.

### Subscriptions don't show when an extension skipped them

**Problem:** An extension loads its subscriptions from Gofer when it starts and skips one whose settings it no longer
accepts (the GitHub extension does this). A subscription's status only reflects whether its extension is healthy, so
a skipped one still shows as active, and the only sign is in the extension's logs.

**Possible fix:** Give extensions a way to report a failure per subscription back to Gofer.

### Pull requests from forks can't be run

**Problem:** The GitHub extension ignores pull requests from forks, so a repository that requires the extension's
check can't merge one without an admin overriding it. They can't just be run as they are: a pipeline's tasks pull in
its secrets when the run starts, whatever started it, and would then run the fork's code with them. That's GitHub
Actions' `pull_request_target` mistake (trusted config, real secrets, untrusted code). GitHub Actions makes fork pull
requests safe by never giving their runs secrets, and most checks, like builds, lints, and unit tests on a public
repository, don't need any.

**Possible fix:** Run them with secrets withheld.

- Gofer: starting a run takes something like `withhold_secrets`, set by whoever starts it and enforced by Gofer. In
  such a run, secret references don't resolve and `inject_api_token` is skipped.
- The extension starts fork pull request runs this way.
- Optional on top: an "Approve and run" check button, so someone with write access approves each fork commit before
  it runs. With secrets withheld it only guards against strangers using the machines, not leaking secrets.

**Open questions:**

- Do pipeline objects count as secrets here? They can hold private data too.
- What does a task that needs a secret do in one of these runs? Failing it blocks the pull request. Skipping it
  matches GitHub Actions, which counts skipped jobs as passing for required checks, but the extension reports skipped
  runs as cancelled today so they can't satisfy a required check. That would need rethinking.

### GitHub payload changes can break the extension

**Problem:** GitHub sometimes changes its payloads, and casting them can break unless we're on the latest release.

**Possible fix:** Look into how payloads are cast, and see if we can get something partial out of a payload we don't
fully understand, or at least a better error for the user.

### Interval extension triggers all line up after a restart

**Problem:** When the server restarts, every interval subscription starts counting at the same moment, so their runs
fire together and cause a storm.

**Possible fix:** Add 2 to 5 minutes of jitter before each subscription starts counting. There may be smarter ways to
handle the queue and API calls too.

### More extension ideas

- Watch another pipeline (in any namespace) and run this pipeline based on it.
- Watch any pipeline and send a notification (email, Slack, whatever) when something happens, like:
  - it fails 3 runs in a row,
  - its failure rate drops below some percentage,
  - a run takes longer than a given time,
  - a run finishes or fails,
  - a particular task fails or succeeds.

## Storage, secrets and tokens

### Expired tokens are never cleaned up

**Problem:** Auth rejects a token once it's past `expires`, but the row stays in the database forever. Run tokens are
already deleted when their run ends; other tokens aren't.

**Possible fix:** A sweep that deletes tokens some time after they expire. Keeping them a while means "Token expired"
stays the error instead of "not found", which is easier to debug. **Needs design** for how long.

### Only one secret store

**Problem:** Secrets can only live in the built in sqlite store.

**Possible fix:** Add Vault. Vault would give us a prefix path and we'd store secrets under it, managing reads and
writes the same way the sqlite store does.

### A content addressed object store?

**Problem:** The filesystem object store writes one file per key, so the same content stored under different keys is
stored again.

**Possible fix:** Content addressing could make the default store good enough for small to medium deployments, and
might make cleanup simpler. Unclear yet whether it's worth it; worth looking at alongside
[object store files left behind](#deleting-things-leaves-object-store-files-behind).

## API and CLI

### Most list endpoints don't paginate

**Problem:** Only listing runs takes a `limit` and `offset`. Pipelines, namespaces, configs, deployments, task
executions and tokens all return everything at once, which gets slow and heavy as they grow.

**Possible fix:** Add pagination to each, the same way runs does it, and to the CLI commands that list them.

### `gofer run start --wait` only exits with 1

**Problem:** A script can't tell why it stopped. A failed or cancelled run, the CLI itself failing, `--timeout`
passing, and Ctrl-C all exit with 1, and only the error message tells them apart.

**Possible fix:** Give each its own exit code: the run failed or was cancelled (2), the CLI failed (1, as today),
`--timeout` passed (3), Ctrl-C (130).

### `gofer up` uploads blobs one at a time

**Problem:** It's slow when a pipeline's first upload is a few large layers.

**Possible fix:** Upload blobs in parallel.

## Web UI

### The UI asks for far more than it needs

**Problem:** The overview page makes up to two requests per pipeline (`runs?since=...&limit=500` and, for quiet
pipelines, `runs?limit=20`) every 5 seconds while a run is in progress and every 30 seconds otherwise. Almost all of
them return the same thing as last time.

**Possible fix:** Roughly from cheapest to most work:

- Only ask for what changed. Either the client asks for runs newer than the last one it has, or the server returns an
  ETag and the browser gets a small `304 Not Modified` when nothing changed. The `limit=500` request is the one worth
  fixing first.
- Have the server push updates (SSE, websockets, or long polling) so the page only hears about real changes. This is
  the most work, since the server has to track listeners and the client has to handle reconnects. The event stream
  (`/api/events`) already has `StartedRun`, `CompletedRun` and the task events, so it might be most of the way there.

## Running the server

### Server config durations are hard to read

**Problem:** Durations are written as `timeout_seconds = 300 # 5 mins`.

**Possible fix:** Accept `timeout = "5m"`, the same way object store sizes are written as `"5gb"`. Parsing strings is
easier to get wrong than reading integers, so each field needs tests for good and bad values, and a bad value should
stop the server at startup.

### No metrics

**Problem:** Operators have nothing to alert on, like object store usage getting close to `object_store.max_size`
before uploads start failing.

**Possible fix:** OpenTelemetry, or a Prometheus endpoint. `GET /api/system/status` already has the numbers an
exporter would want (runs, queue, extension states, disk use), so it can build on the same queries.

### Logs don't carry request context automatically

**Problem:** Each route adds fields like namespace and pipeline to its logs by hand, so some logs are missing them.

**Possible fix:** Build log context up in layers (a span per request, with namespace and pipeline added as they're
known) so every log line in a route gets them for free.

### musl's allocator is slow under load

**Problem:** Builds are static with musl, whose memory allocator is slow when many threads allocate at once. The test
suite takes about 45% longer than with glibc.

**Possible fix:** Make mimalloc the global allocator, if the server ever feels slow under load.

## Build and release

### Build provided extensions against the in-repo Go SDK

**Problem:** A breaking SDK change means pushing main, then running `go get ...@main` in each extension and committing
again before the release can be tagged.

**Possible fix:** Use a `replace` directive like examplePipelines already does, so it's one commit.

**Tradeoffs to fix or accept:**

- The Docker build context has to move from `containers/` to the repo root so `sdk/go` is visible. That needs a root
  `.dockerignore` (target/, .git, node_modules) and Dockerfiles that copy only `sdk/go` and their own extension dir
  instead of `ADD .`, or builds get slow and the layer cache breaks on any repo change.
- Images can pick up uncommitted SDK edits, since builds use the working tree. Add a clean tree check
  (`git status --porcelain`) to `extension-images`.
- Nothing exercises the published SDK anymore, so something that only breaks for outside consumers (like an
  uncommitted SDK file) goes unnoticed. A release check could build one extension with the replace dropped
  (`go mod edit -dropreplace` on a temp copy).
- We stop feeling breaking SDK changes the way third party extension authors do, since our extensions never break.
- The extensions stop working as copy and paste templates, since the replace path breaks outside the repo. Docs that
  point at them as examples would need to say to drop that line.
- The `require` version in each go.mod goes stale and is misleading.
- `go install .../containers/extensions/<ext>@latest` stops working, since Go refuses modules with replace directives.
  Probably nobody does this.

### champagne doesn't run everything a release does

**Problem:** champagne (`champagne/run_tests`) runs the Rust and Go checks, but not the rest of what a release runs.

**Possible fix:** Add the missing pieces:

- The hurl integration tests. They start a Gofer and build an image, so the task needs a Docker daemon, either the
  host's socket (which hands the task the whole host) or Docker in Docker.
- The docs build and its link check, which need mdbook in the image.
- Hooking it up to the GitHub extension, so pushes and pull requests start runs. The checkout already reads the
  extension's commit variables.
- Keeping Cargo's downloads and build between runs. Every run builds the workspace from nothing, and the target
  folder is too big to keep as a pipeline object.

## Testing

### Integration tests that are missing

- Retrieving a binary from the object store.
- Users in one namespace can't access global secrets meant for another namespace.
- Two tasks can pass things to each other through the run folder, including a task that runs as another user.
- A run's folder and task containers are removed when it ends, and by the sweep when a crash left them.
- Logs are removed correctly.
- `GOFER_TOKEN` and `inject_api_token` work, and the token gets cleaned up.

### Extensions have no shared test suite

**Problem:** Nothing checks that unsubscribing works with every extension, and extension authors have nothing to test
against.

**Possible fix:** A test suite extensions can run against, starting with subscribe and unsubscribe.

## Documentation

- The server configuration reference should say whether each field is required.
- Extensions:
  - How to test them.
  - How to work on them locally.
  - The env vars Gofer sets for them.
  - A walkthrough of making a new extension, using one that already exists as the example.
- Better docs on running Gofer locally to try out a pipeline.
- Token namespaces.

## Security

### Extensions can take the TLS certs they're given

**Problem:** Extensions run in containers and users can pass TLS certs to them, which means an extension's author
could take the certs and ship them somewhere else. Low priority, since running an extension at all means running
someone else's code. Extensions in general need more thinking through on what they're trusted with.

**Possible fix:** **Needs design.** It's part of the same question as
[declaring the roles an extension needs](#extensions-should-declare-the-roles-they-need).

### Running untrusted containers safely

**Problem:** Only matters for a public Gofer, where strangers' pipelines run on our machines. Containers alone aren't
a strong boundary.

**Possible fix:** Start with things like not letting containers run as root. MicroVMs like
[Firecracker](https://firecracker-microvm.github.io/) are the stronger option.

## Big questions

Not tasks so much as things to keep in mind.

- **Distributed Gofer.** Gofer runs as a single server today. What does a world look like where three Gofer servers in
  different regions all handle tasks? There's a lot to figure out first.
- **Scope.** The umbrella for this tool is large. There's a reason Jenkins still leads: a plugin ecosystem takes a long
  time to catch up to it, and doing that properly would take real ongoing maintenance.
