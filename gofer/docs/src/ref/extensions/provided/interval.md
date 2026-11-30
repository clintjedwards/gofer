# Interval <small>_Extension_</small>

The interval extension starts a pipeline's runs over and over with a fixed time between them, like every five
minutes. It's installed by default. For runs at particular times of day, use [cron](./cron.md) instead.

## Pipeline Configuration

| Key   | Default  | Description                                                                                   |
| ----- | -------- | --------------------------------------------------------------------------------------------- |
| every | Required | The time between runs, as a [Go duration](https://pkg.go.dev/time#ParseDuration) like `5m`, `90s`, or `3h30m`. It can't be less than the extension's `min_interval`, which is 1 minute unless changed. |

```bash
gofer pipeline subscribe my-pipeline interval every-five-mins -s every="5m"
```

Runs it starts don't get any variables of their own.

## How it keeps time

- **The first run is one interval after subscribing**, not right away.
- **The clock restarts when the extension does.** The extension doesn't keep track of when it last started a run,
  so after Gofer or the extension restarts, every subscription waits a full interval again. A pipeline on `every=24h`
  that restarts every day may never run; use [cron](./cron.md) for schedules that long.

## Extension Configuration

Interval's settings go under an `[[extensions.install]]` entry with `id = "interval"` in Gofer's config; run
`gofer extension reload` after changing them.

| Key          | Default | Description                                                                                              |
| ------------ | ------- | -------------------------------------------------------------------------------------------------------- |
| min_interval | `1m`    | The shortest `every` a subscription can use, as a [Go duration](https://pkg.go.dev/time#ParseDuration). |

### Example

```toml
[[extensions.install]]
id = "interval"
[extensions.install.settings]
min_interval = "5m"
```
