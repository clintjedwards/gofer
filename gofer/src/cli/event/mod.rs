use crate::cli::{Cli, colorize_status_text, event_kind_parts, rail, rail_table};
use anyhow::{Context, Result, anyhow, bail};
use chrono::TimeZone;
use clap::{Args, Subcommand};
use colored::Colorize;
use comfy_table::{Cell, Color};
use futures::StreamExt;
use gofer_sdk::api::types::{Event, Kind};
use polyfmt::{error, pause, println, resume};
use std::io::Write;
use tokio_tungstenite::WebSocketStream;
use tungstenite::{Message, protocol::frame::coding::CloseCode};

#[derive(Debug, Args, Clone)]
pub struct EventSubcommands {
    #[clap(subcommand)]
    pub command: EventCommands,
}

#[derive(Debug, Subcommand, Clone)]
pub enum EventCommands {
    /// Get a specific event by id.
    Get {
        /// Event Identifier.
        id: String,
    },

    /// List all events.
    List {
        /// Sort events from newest to oldest. This only lists past events; new ones aren't followed.
        #[arg(short, long, default_value = "false")]
        reverse: bool,

        /// Skip past events and only follow new ones as they happen.
        #[arg(short, long, default_value = "false", conflicts_with = "reverse")]
        no_history: bool,
    },
}

impl Cli {
    pub async fn handle_event_subcommands(&self, command: EventSubcommands) -> Result<()> {
        let cmds = command.command;
        match cmds {
            EventCommands::Get { id } => self.event_get(&id).await,
            EventCommands::List {
                reverse,
                no_history,
            } => self.event_list(reverse, !no_history).await,
        }
    }
}

impl Cli {
    pub async fn event_list(&self, reverse: bool, history: bool) -> Result<()> {
        let events_conn = self
            .client
            .stream_events(Some(history), Some(reverse))
            .await
            .map_err(|e| anyhow!("could not get events; {:#?}", e))?
            .into_inner();

        let stream = WebSocketStream::from_raw_socket(
            events_conn,
            tokio_tungstenite::tungstenite::protocol::Role::Client,
            None,
        )
        .await;

        let (_, mut read) = stream.split();

        // Events go straight to stdout instead of through the formatter, the same as `task logs`. When they're piped
        // into something like `head` that exits early we need to see the broken pipe and stop, rather than panic on
        // the next write. The spinner is paused while they're written, since it would leave one of its frames above
        // them, and anything it would print in the meantime is hidden, so why the stream ended is kept until it's back.
        pause!();

        let ended = async {
            let mut stdout = std::io::stdout().lock();

            while let Some(message) = read.next().await {
                match message {
                    Ok(Message::Text(text)) => {
                        let line = match serde_json::from_str::<Event>(&text) {
                            Ok(event) => event_line(&event, self.conf.detail),
                            Err(e) => format!("Could not read event; {e}"),
                        };

                        match writeln!(stdout, "{line}") {
                            Ok(()) => {}
                            Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => {
                                return Ok(None);
                            }
                            Err(e) => bail!("Could not write events; {}", e),
                        }
                    }
                    // A normal close is the server saying it's sent everything, which is how --reverse ends.
                    Ok(Message::Close(frame)) => {
                        return Ok(match frame {
                            Some(frame) if frame.code == CloseCode::Normal => None,
                            Some(frame) => {
                                Some(format!("Connection closed by server; {}", frame.reason))
                            }
                            None => Some("Connection closed by server without reason".into()),
                        });
                    }
                    Err(tokio_tungstenite::tungstenite::Error::ConnectionClosed) => {
                        return Ok(Some("Connection closed".into()));
                    }
                    Err(tokio_tungstenite::tungstenite::Error::Protocol(e))
                        if e.to_string()
                            .contains("Connection reset without closing handshake") =>
                    {
                        return Ok(Some("Connection reset without closing handshake".into()));
                    }
                    Err(e) => {
                        bail!("Error receiving message: {}", e);
                    }
                    _ => {}
                }
            }

            Ok(None)
        }
        .await;

        resume!();

        if let Some(reason) = ended? {
            error!("{reason}");
        }

        Ok(())
    }

    pub async fn event_get(&self, id: &str) -> Result<()> {
        let event = self
            .client
            .get_event(id)
            .await
            .context("Could not successfully retrieve event from Gofer api")?
            .into_inner()
            .event;

        let (kind, fields) = event_kind_parts(&event.kind)?;

        const TEMPLATE: &str = r#"
  {{ vertical_line }} Kind: {{ kind }}
  {{ vertical_line }} Emitted {{ emitted }}

  $ Details:
  {%- for line in details %}
  {{ line }}
  {%- endfor %}
"#;

        let mut tera = tera::Tera::default();
        tera.add_raw_template("main", TEMPLATE)
            .context("Failed to render context")?;

        let mut context = tera::Context::new();
        context.insert("vertical_line", &rail());
        context.insert("kind", &kind.blue().to_string());
        context.insert(
            "emitted",
            &self
                .format_time(event.emitted)
                .unwrap_or_else(|| "Unknown".to_string()),
        );
        context.insert(
            "details",
            &rail_table(
                &[],
                fields
                    .into_iter()
                    .map(|(key, value)| vec![Cell::new(key), Cell::new(value).fg(Color::Blue)])
                    .collect(),
            ),
        );

        let content = tera.render("main", &context)?;
        println!("  Event {}", event.id.cyan());
        println!("{}", content.trim_end());

        Ok(())
    }
}

/// How wide the label column in `event list` is. It's the length of the longest label, "deployment completed", so
/// whatever comes after the label lines up from one event to the next.
const LABEL_WIDTH: usize = 20;

/// One line of `event list`: when the event happened, a short label like "run completed", and what it happened to.
/// Detail adds milliseconds and the time zone to the time, and the event id for `gofer event get` after it. Ids are
/// all the same length, so the columns still line up.
fn event_line(event: &Event, detail: bool) -> String {
    let time = match chrono::Local
        .timestamp_millis_opt(event.emitted as i64)
        .single()
    {
        Some(time) if detail => {
            format!("{}  {}", time.format("%Y-%m-%d %H:%M:%S%.3f %:z"), event.id)
        }
        Some(time) => time.format("%Y-%m-%d %H:%M:%S").to_string(),
        None => event.emitted.to_string(),
    };

    let (label, details) = describe(&event.kind);

    // Pad before coloring, since the color codes would count toward the width.
    let padded = format!("{label:<LABEL_WIDTH$}");
    let label = if is_removal(label) {
        padded.yellow().bold()
    } else {
        padded.bold()
    };

    let line = format!("{}  {}  {}", time.dimmed(), label, details.join("  "));
    line.trim_end().to_string()
}

/// Labels for events that take something away or stop it, which are colored so they stand out while scanning.
fn is_removal(label: &str) -> bool {
    ["deleted", "disabled", "cancelling", "unsubscribed"]
        .iter()
        .any(|word| label.ends_with(word))
}

/// A short label for an event's kind and the details worth showing for it, in the order they should be read.
fn describe(kind: &Kind) -> (&'static str, Vec<String>) {
    match kind {
        Kind::Any => ("any", vec![]),
        Kind::CreatedNamespace { namespace_id } => {
            ("namespace created", vec![namespace_id.cyan().to_string()])
        }
        Kind::DeletedNamespace { namespace_id } => {
            ("namespace deleted", vec![namespace_id.cyan().to_string()])
        }
        Kind::CreatedPipeline {
            namespace_id,
            pipeline_id,
        } => (
            "pipeline created",
            vec![pipeline(namespace_id, pipeline_id)],
        ),
        Kind::DeletedPipeline {
            namespace_id,
            pipeline_id,
        } => (
            "pipeline deleted",
            vec![pipeline(namespace_id, pipeline_id)],
        ),
        Kind::EnabledPipeline {
            namespace_id,
            pipeline_id,
        } => (
            "pipeline enabled",
            vec![pipeline(namespace_id, pipeline_id)],
        ),
        Kind::DisabledPipeline {
            namespace_id,
            pipeline_id,
        } => (
            "pipeline disabled",
            vec![pipeline(namespace_id, pipeline_id)],
        ),
        Kind::StartedDeployment {
            namespace_id,
            pipeline_id,
            start_version,
            end_version,
        } => (
            "deployment started",
            vec![
                pipeline(namespace_id, pipeline_id),
                format!("v{start_version} → v{end_version}"),
            ],
        ),
        Kind::CompletedDeployment {
            namespace_id,
            pipeline_id,
            start_version,
            end_version,
        } => (
            "deployment completed",
            vec![
                pipeline(namespace_id, pipeline_id),
                format!("v{start_version} → v{end_version}"),
            ],
        ),
        Kind::QueuedRun {
            namespace_id,
            pipeline_id,
            run_id,
        } => (
            "run queued",
            vec![pipeline(namespace_id, pipeline_id), field("run", run_id)],
        ),
        Kind::StartedRun {
            namespace_id,
            pipeline_id,
            run_id,
        } => (
            "run started",
            vec![pipeline(namespace_id, pipeline_id), field("run", run_id)],
        ),
        Kind::CompletedRun {
            namespace_id,
            pipeline_id,
            run_id,
            status,
        } => (
            "run completed",
            vec![
                pipeline(namespace_id, pipeline_id),
                field("run", run_id),
                colorize_status_text(status),
            ],
        ),
        Kind::StartedRunCancellation {
            namespace_id,
            pipeline_id,
            run_id,
            reason,
        } => (
            "run cancelling",
            vec![
                pipeline(namespace_id, pipeline_id),
                field("run", run_id),
                reason.description.dimmed().to_string(),
            ],
        ),
        Kind::CreatedTaskExecution {
            namespace_id,
            pipeline_id,
            run_id,
            task_execution_id,
        } => (
            "task created",
            vec![
                pipeline(namespace_id, pipeline_id),
                field("run", run_id),
                field("task", task_execution_id),
            ],
        ),
        Kind::StartedTaskExecution {
            namespace_id,
            pipeline_id,
            run_id,
            task_execution_id,
        } => (
            "task started",
            vec![
                pipeline(namespace_id, pipeline_id),
                field("run", run_id),
                field("task", task_execution_id),
            ],
        ),
        Kind::CompletedTaskExecution {
            namespace_id,
            pipeline_id,
            run_id,
            task_execution_id,
            status,
        } => (
            "task completed",
            vec![
                pipeline(namespace_id, pipeline_id),
                field("run", run_id),
                field("task", task_execution_id),
                colorize_status_text(status),
            ],
        ),
        Kind::StartedTaskExecutionCancellation {
            namespace_id,
            pipeline_id,
            run_id,
            task_execution_id,
            timeout,
        } => (
            "task cancelling",
            vec![
                pipeline(namespace_id, pipeline_id),
                field("run", run_id),
                field("task", task_execution_id),
                field("killed after", format!("{timeout}s")),
            ],
        ),
        Kind::ExtensionStateChanged {
            extension_id,
            state,
            reason,
        } => {
            let mut details = vec![extension_id.cyan().to_string(), extension_state(state)];
            if !reason.is_empty() {
                details.push(reason.dimmed().to_string());
            }
            ("extension changed", details)
        }
        Kind::PipelineExtensionSubscriptionRegistered {
            namespace_id,
            pipeline_id,
            extension_id,
            subscription_id,
        } => (
            "subscribed",
            vec![
                pipeline(namespace_id, pipeline_id),
                field("extension", extension_id),
                field("label", subscription_id),
            ],
        ),
        Kind::PipelineExtensionSubscriptionUnregistered {
            namespace_id,
            pipeline_id,
            extension_id,
            subscription_id,
        } => (
            "unsubscribed",
            vec![
                pipeline(namespace_id, pipeline_id),
                field("extension", extension_id),
                field("label", subscription_id),
            ],
        ),
        Kind::CreatedRole { role_id } => ("role created", vec![role_id.cyan().to_string()]),
        Kind::DeletedRole { role_id } => ("role deleted", vec![role_id.cyan().to_string()]),
    }
}

/// A pipeline as namespace/pipeline, with the namespace dimmed since it's usually the same one every time.
fn pipeline(namespace_id: &str, pipeline_id: &str) -> String {
    format!(
        "{}{}",
        format!("{namespace_id}/").dimmed(),
        pipeline_id.cyan()
    )
}

/// A value with a dimmed name in front of it, like "run 3".
fn field(name: &str, value: impl std::fmt::Display) -> String {
    format!("{} {value}", name.dimmed())
}

/// Colors an extension's state. This can't use `colorize_status_text`, which treats "running" as still in progress;
/// for an extension, running is the healthy state.
fn extension_state(state: &gofer_sdk::api::types::ExtensionState) -> String {
    let state = state.to_string();
    match state.as_str() {
        "running" => state.green().to_string(),
        "processing" | "degraded" => state.yellow().to_string(),
        "failed" => state.red().to_string(),
        "exited" | "stopped" => state.dimmed().to_string(),
        _ => state,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gofer_sdk::api::types::{ExtensionState, RunStatus};
    use lazy_regex::regex;
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    /// Whether the terminal running the tests gets colors depends on how they're run, so compare text without them.
    fn plain(text: &str) -> String {
        regex!(r"\x1b\[[0-9;]*m").replace_all(text, "").to_string()
    }

    #[rstest]
    #[case::run(
        Kind::CompletedRun {
            namespace_id: "default".into(),
            pipeline_id: "simple".into(),
            run_id: 3,
            status: RunStatus::Successful,
        },
        "run completed",
        "default/simple  run 3  successful"
    )]
    #[case::deployment(
        Kind::CompletedDeployment {
            namespace_id: "default".into(),
            pipeline_id: "simple".into(),
            start_version: 3,
            end_version: 4,
        },
        "deployment completed",
        "default/simple  v3 → v4"
    )]
    #[case::extension_with_reason(
        Kind::ExtensionStateChanged {
            extension_id: "github".into(),
            state: ExtensionState::Failed,
            reason: "health check timed out".into(),
        },
        "extension changed",
        "github  failed  health check timed out"
    )]
    #[case::extension_without_reason(
        Kind::ExtensionStateChanged {
            extension_id: "github".into(),
            state: ExtensionState::Running,
            reason: String::new(),
        },
        "extension changed",
        "github  running"
    )]
    fn test_describe(#[case] kind: Kind, #[case] label: &str, #[case] details: &str) {
        let (got_label, got_details) = describe(&kind);
        assert_eq!(got_label, label);
        assert_eq!(plain(&got_details.join("  ")), details);
    }

    #[test]
    fn test_event_line_lines_up_details() {
        let event = Event {
            id: "0193abcd".into(),
            kind: Kind::CreatedRole {
                role_id: "ops".into(),
            },
            emitted: 1_765_000_000_000,
        };

        let line = plain(&event_line(&event, false));
        // The time is in the local time zone, so only check what follows it.
        assert!(line.ends_with("  role created          ops"), "{line}");

        let line = plain(&event_line(&event, true));
        assert!(
            line.ends_with("  0193abcd  role created          ops"),
            "{line}"
        );
    }
}
