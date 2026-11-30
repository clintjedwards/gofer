# Cron <small>_Extension_</small>

The cron extension starts a pipeline's runs on a schedule, like every weekday at 9am or once a year on a particular
day. It's installed by default.

## Pipeline Configuration

| Key        | Default  | Description                                       |
| ---------- | -------- | ------------------------------------------------- |
| expression | Required | When to start runs, as a [cron expression](#expressions). |

```bash
# Every weekday at 09:00 UTC.
gofer pipeline subscribe my-pipeline cron weekday-mornings -s expression="0 9 * * 1-5 *"
```

A run starts at the top of each minute the expression matches. Runs it starts don't get any variables of their own.

## Expressions

Cron uses a stripped down version of the usual cron syntax, with a sixth field for the year:

```
┌───────────── minute (0 - 59)
│ ┌───────────── hour (0 - 23)
│ │ ┌───────────── day of the month (1 - 31)
│ │ │ ┌───────────── month (1 - 12)
│ │ │ │ ┌───────────── day of the week (0 - 6, Sunday to Saturday)
│ │ │ │ │ ┌───────────── year (1970 - 2100)
│ │ │ │ │ │
* * * * * *
```

Each field takes `*` for any value, a single value like `9`, a range like `1-5`, or a list of values like `0,30`. A
list can't hold ranges, and step values like `*/15` and names like `MON` aren't supported. All six fields are
required. An expression that doesn't parse is rejected when you subscribe.

Some examples:

| Expression        | Runs                              |
| ----------------- | --------------------------------- |
| `0 9 * * 1-5 *`   | Every weekday at 09:00.           |
| `0,30 * * * * *`  | Every half hour.                  |
| `0 0 1 * * *`     | At midnight on the first of each month. |
| `0 1 25 12 * *`   | At 01:00 every Christmas.         |

## How it keeps time

- **Expressions are in UTC**, since that's the time zone of the image the extension runs in.
- **Minutes that pass while the extension is down aren't made up for.** If Gofer or the extension restarts at 08:59
  and is back at 09:01, a 09:00 run doesn't happen. The extension doesn't keep a record of what it already started,
  so catching up would risk starting runs twice.
- **A new subscription starts with the next matching minute**, not one that already started.

## Leaving out holidays

A cron expression can't leave out particular days. List them in the pipeline's
[skip dates](../../pipeline_configuration/index.html#skipping-dates) instead.

## Extension Configuration

Cron takes no settings. To turn it off, add this to Gofer's config and run `gofer extension reload`:

```toml
[[extensions.install]]
id = "cron"
enabled = false
```
