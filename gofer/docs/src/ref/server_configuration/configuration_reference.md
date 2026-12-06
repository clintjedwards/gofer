# Configuration Reference

Gofer reads its configuration from `/etc/gofer/gofer_web.toml`, or the file passed to
`gofer service start --config <path>`. Any key can also be set through an environment variable that starts with
`GOFER_WEB_`, using a double underscore between the block and the key. For example `api.log_level` becomes
`GOFER_WEB_API__LOG_LEVEL`. Environment variables win over the file.

Every key has a default, so you only need to set the ones you want to change. The defaults are set up for running
Gofer locally; see the [bare minimum production file](./index.html#bare-minimum-production-file) for what to change
before running it for real.

The defaults come from
[default_api_config.toml](https://github.com/clintjedwards/gofer/blob/main/gofer/src/conf/default_api_config.toml) and
the keys themselves are defined in
[conf/api.rs](https://github.com/clintjedwards/gofer/blob/main/gofer/src/conf/api.rs). If this page and those files
ever disagree, the files are right.

Keys that end in `_seconds` take a whole number of seconds, and keys that end in `_runs` take a number of runs.

## API

| name                                | type   | default  | description                                                                                                                                                                                                           |
| ----------------------------------- | ------ | -------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| allow_task_attach                   | bool   | true     | Lets users open a shell inside a running task's container with `gofer task attach`. Anyone with write access to a pipeline's task executions can run any command in its containers, so you may want to turn this off. |
| event_log_retention_seconds         | int    | 15768000 | How long, in seconds, Gofer holds onto events before discarding them (6 months by default). This is an important factor in disk space; rough math on a 5,000 pipeline Gofer instance with 6 months of retention puts it at about 9GB. |
| event_prune_interval_seconds        | int    | 604800   | How often, in seconds, Gofer checks for and removes events older than `event_log_retention_seconds`.                                                                                                                          |
| global_run_concurrency_limit        | int    | 2000     | How many runs can be in progress across all of Gofer at once. 0 is unlimited.                                                                                                                                                      |
| log_level                           | string | info     | The log level for the service and its extensions.                                                                                                                                                                     |
| pipeline_run_concurrency_limit      | int    | 200      | How many runs a single pipeline can have in progress at once. Pipelines can set a lower limit with `Parallelism`, but not a higher one. 0 is unlimited. |
| task_execution_log_retention_runs   | int    | 50       | How many of each pipeline's runs keep their task logs. Once a pipeline has more runs than this, the logs of its oldest run are deleted. |
| task_execution_logs_dir             | string | /tmp     | The directory task execution logs are stored in. Each one is a text file on the server. Gofer creates it if it doesn't exist.                                                                                        |
| task_execution_max_timeout_seconds  | int    | 86400    | The longest, in seconds, a task's container can run before Gofer stops it and fails the task (24 hours by default). Applies to tasks that don't set their own timeout and caps the ones that do. 0 is unlimited. |
| task_execution_stop_timeout_seconds | int    | 300      | How long, in seconds, Gofer waits for a task's container to stop gracefully before killing it. 0 kills containers immediately.                                                                                        |

```toml
[api]
pipeline_run_concurrency_limit = 200
global_run_concurrency_limit = 2000
event_log_retention_seconds = 15768000    # 6 months
event_prune_interval_seconds = 604800     # 1 week
log_level = "info"
task_execution_log_retention_runs = 50
task_execution_logs_dir = "/tmp"
task_execution_stop_timeout_seconds = 300 # 5 mins
task_execution_max_timeout_seconds = 86400 # 24 hours
allow_task_attach = true
```

## Server

| name              | type   | default          | description                                                                                                                                                                                                    |
| ----------------- | ------ | ---------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| bind_address      | string | 0.0.0.0:8080     | The address and port the API and web UI listen on.                                                                                                                                                             |
| extension_address | string | 172.17.0.1:8080  | The address extension and task containers use to reach Gofer. Containers usually sit on a different network than your users, like the docker bridge network, so they need their own address. The default is the docker bridge's host address. Tasks get it as `GOFER_API_BASE_URL` and extensions as `GOFER_EXTENSION_SYSTEM_GOFER_HOST`, with `http://` or `https://` added to match `use_tls` if you leave the scheme off. With `use_tls` on, containers check Gofer's certificate against this address, so use a name your certificate covers, like `https://gofer.internal:8080`, rather than the bridge IP. |
| storage_path      | string | /tmp/gofer.db    | Where Gofer keeps its sqlite database. Gofer creates it if it doesn't exist.                                                                                                                                   |
| use_tls           | bool   | false            | Serve the API over TLS. Requires `tls_cert_path` and `tls_key_path`; see `development.use_included_certs` for testing without them.                                                                                        |
| tls_cert_path     | string |                  | Path to the TLS certificate.                                                                                                                                                                                   |
| tls_key_path      | string |                  | Path to the TLS certificate's key.                                                                                                                                                                             |

```toml
[server]
bind_address = "0.0.0.0:8080"
extension_address = "172.17.0.1:8080"
storage_path = "/tmp/gofer.db"
use_tls = false
```

## Development

Feature flags that make running Gofer locally easier. **The defaults are all on**, which is what lets
`gofer service start` work with no configuration. Turn them all off in production.

| name               | type | default | description                                                                                                                       |
| ------------------ | ---- | ------- | --------------------------------------------------------------------------------------------------------------------------------- |
| bypass_auth        | bool | true    | Skip authentication for all routes. Anyone who can reach Gofer can do anything.                                                    |
| pretty_logging     | bool | true    | Human readable logs instead of JSON.                                                                                              |
| use_included_certs | bool | true    | When TLS is turned on but no certificate paths are set, use the localhost certificates built into Gofer. Paths you set always win. They cover `localhost`, `127.0.0.1` and `172.17.0.1` and are public, so they are for testing TLS locally and don't protect anything. |

```toml
[development]
pretty_logging = true
bypass_auth = true
use_included_certs = true
```

## External Events

The external events service is a separate HTTP server that takes webhooks and passes them on to extensions. It runs
on its own port so you can expose it to services like Github without exposing the rest of Gofer. See
[External Events](./external_events.md) for how it works.

| name          | type   | default      | description                                                                                                  |
| ------------- | ------ | ------------ | ------------------------------------------------------------------------------------------------------------ |
| enable        | bool   | true         | Start the external events service.                                                                           |
| bind_address  | string | 0.0.0.0:8081 | The address and port the external events service listens on.                                                 |
| use_tls       | bool   | false        | Serve external events over TLS. Requires `tls_cert_path` and `tls_key_path`; see `development.use_included_certs` for testing without them. |
| tls_cert_path | string |              | Path to the TLS certificate.                                                                                 |
| tls_key_path  | string |              | Path to the TLS certificate's key.                                                                           |

```toml
[external_events]
enable = true
bind_address = "0.0.0.0:8081"
use_tls = false
```

## Images

The images that tasks run as, and the extension images stored in Gofer, including Gofer's own extensions.
`retention_versions` only applies to task images; an extension image stays until an admin deletes it with
`gofer extension image delete`. See
[where an extension's image comes from](../extensions/index.html#where-an-extensions-image-comes-from).

| name               | type   | default           | description                                                                                                                                                                                                                       |
| ------------------ | ------ | ----------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| path               | string | /tmp/gofer_images | The directory that image files are stored in. Gofer creates it if it doesn't exist.                                                                                                                                                |
| retention_versions | int    | 10                | How many of each pipeline's newest versions keep their images. A version that's live, being deployed, or has runs that haven't finished always keeps them too. Older versions can't be deployed once theirs are gone. At least 1. |

Gofer removes the images no version keeps after each registration and every hour. A part of an image that nothing
uses is still kept for a day after `gofer up` last uploaded it or asked about it, so one that's partway through never
loses what it's counting on.

```toml
[images]
path = "/tmp/gofer_images"
retention_versions = 10
```

## Object Store

The object store holds values and files that tasks keep between runs. Within a run, tasks share files through the run
folder instead, which isn't configured here; see [Docker](#docker).
[More about the object store.](../object_store/index.html)

Sizes always need a unit, in any case: `b` for bytes, `kb`, `mb`, `gb` and `tb` count in 1000s, and `kib`, `mib`,
`gib` and `tib` count in 1024s. A bare number like `1024` is refused. Admins can see how much of `max_size` is used
with `gofer service info`.

| name              | type   | default    | description                                                                                                                                                                                                                                                                                                                 |
| ----------------- | ------ | ---------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| engine            | string | filesystem | The engine Gofer uses to store objects. The only accepted value is `filesystem`.                                                                                                                                                                                                                                            |
| max_size          | string | auto       | The most space all pipeline and extension objects can take up together. Uploads that would go over it are refused. A size like `500gb`, `unlimited`, or `auto`, which lets the engine pick; the filesystem engine uses 90% of its disk's total size, checked on every upload so a disk that's been grown counts right away. |
| pipeline_max_size | string | 20gb       | The most space each pipeline's objects can take up. Uploads that would go over it are refused. A size like `20gb`, or `unlimited`.                                                                                                                                                                                          |

### Filesystem

| name | type   | default            | description                                    |
| ---- | ------ | ------------------ | ---------------------------------------------- |
| path | string | /tmp/gofer_objects | The directory that object files are stored in. |

```toml
[object_store]
engine = "filesystem"
max_size = "auto"
pipeline_max_size = "20gb"

[object_store.filesystem]
path = "/tmp/gofer_objects"
```

## Secret Store

The secret store holds secrets that pipelines and extensions pull in at runtime.
[More about the secret store.](../secret_store/index.html)

| name   | type   | default | description                                                         |
| ------ | ------ | ------- | ------------------------------------------------------------------- |
| engine | string | sqlite  | The engine Gofer uses to store secrets. The only accepted value is `sqlite`. |

### Sqlite

| name           | type   | default                          | description                                                                                                                                                                       |
| -------------- | ------ | -------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| path           | string | /tmp/gofer_secrets.db            | The path of the sqlite file. Gofer creates it if it doesn't exist.                                                                                                               |
| encryption_key | string | changemechangemechangemechangeme | The key secrets are encrypted with. It must be exactly 32 bytes (32 ASCII characters; `openssl rand -hex 16` makes one). Don't change it once it's set; every existing secret becomes unreadable. |

```toml
[secret_store]
engine = "sqlite"

[secret_store.sqlite]
path = "/tmp/gofer_secrets.db"
encryption_key = "changemechangemechangemechangeme"
```

## Docker

Gofer runs tasks and extensions as containers on the machine's Docker engine.
[More about Docker.](../docker.md)

Each run's folder, the one its tasks share at `/gofer/run`, is a Docker volume, so it takes space wherever Docker keeps
its data (usually `/var/lib/docker`) rather than in any path configured here. Gofer removes it when the run ends.

| name                   | type | default | description                                                                                                          |
| ---------------------- | ---- | ------- | -------------------------------------------------------------------------------------------------------------------- |
| prune                  | bool | true    | Periodically remove stopped containers. Without this the host's disk eventually fills with old containers.            |
| prune_interval_seconds | int  | 604800  | How often, in seconds, the prune job runs.                                                                           |
| timeout_seconds        | int  | 300     | How long, in seconds, a request to docker can take. Should be at least as long as `api.task_execution_stop_timeout_seconds`. |

```toml
[docker]
prune = true
prune_interval_seconds = 604800
timeout_seconds = 300
```

## Extensions

Controls Gofer's extension system. [More about extensions.](../extensions/index.html)

| name                                | type   | default | description                                                                                                                                                                                                                                       |
| ----------------------------------- | ------ | ------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| install                             | list   | empty   | The extensions Gofer should run, one `[[extensions.install]]` entry each. The `cron` and `interval` extensions are always included unless an entry with their id sets `enabled = false`. See [installing and configuring extensions](../extensions/index.html#installing-and-configuring-extensions) for every field. |
| stop_timeout_seconds                | int    | 300     | How long, in seconds, Gofer waits for an extension container to stop before killing it.                                                                                                                                                          |
| use_tls                             | bool   | false   | Have extensions serve over TLS. Gofer hands each extension the certificate below. This only covers Gofer talking to extensions; how extensions reach Gofer follows `server.use_tls`.                                                                                                            |
| tls_cert_path                       | string |         | Path to the TLS certificate Gofer gives extensions.                                                                                                                                                                                              |
| tls_key_path                        | string |         | Path to the TLS certificate's key.                                                                                                                                                                                                               |
| verify_certs                        | bool   | false   | Check the extension's certificate when Gofer talks to it. Only matters when `use_tls` is on.                                                                                                                                                     |
| health_check_interval_seconds       | int  | 60   | How often Gofer checks that each running extension still answers. See [health checks](../extensions/index.html#health-checks). |
| health_check_failures_before_action | int  | 3    | Failed checks in a row before Gofer restarts the extension or marks it failed. The first failed check already marks it `degraded`. |
| health_check_auto_restart           | bool | true | Restart an extension that keeps failing health checks. When off, it's marked `failed` instead. |
| health_check_max_restarts           | int  | 1    | Restarts to try before giving up and marking the extension `failed`. The count resets once the extension passes a check. |

`gofer extension reload` applies changes to the `install` entries without restarting Gofer. Everything else in this
block needs a restart.

```toml
[extensions]
stop_timeout_seconds = 300    # 5 mins
use_tls = false
verify_certs = false
health_check_interval_seconds = 60
health_check_failures_before_action = 3
health_check_auto_restart = true
health_check_max_restarts = 1

[[extensions.install]]
id = "github"
[extensions.install.settings]
app_id = "112348"
app_key = "global_secret{{github-app-key}}"
app_webhook_secret = "global_secret{{github-app-webhook-secret}}"

[[extensions.install]]
id = "cron"
enabled = false
```
