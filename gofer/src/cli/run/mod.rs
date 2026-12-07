mod debug;
mod view;
mod wait;

pub(crate) use debug::{phase_duration_text, phase_durations, phase_text};

use crate::cli::{
    Cli, colorize_status_text, colorize_status_text_comfy, dependencies, duration, rail, rail_table,
};
use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use colored::Colorize;
use comfy_table::{Cell, CellAlignment, Color, ContentArrangement};
use polyfmt::{println, success};
use std::collections::HashMap;
use std::io::IsTerminal;

#[derive(Debug, Args, Clone)]
pub struct RunSubcommands {
    #[clap(subcommand)]
    pub command: RunCommands,

    /// Namespace Identifier.
    #[clap(long, global = true)]
    pub namespace: Option<String>,
}

#[derive(Debug, Subcommand, Clone)]
pub enum RunCommands {
    /// List all runs.
    List {
        /// Pipeline Identifier.
        pipeline_id: String,

        /// Limit the amount of results returned
        #[arg(short, long, default_value = "10")]
        limit: u64,

        /// How many runs to skip, useful for paging through results.
        #[arg(short, long, default_value = "0")]
        offset: u64,

        /// Reverse the return order back to ascending order. By default lists runs in descending order.
        #[arg(short, long, default_value = "false")]
        no_reverse: bool,
    },

    /// Get details on a single run.
    Get {
        /// Pipeline Identifier.
        pipeline_id: String,

        /// Run Identifier.
        run_id: u64,
    },

    /// Show what went wrong in a run.
    ///
    /// Prints a timeline of every task in the run, then details on each task that failed, was cancelled, or was
    /// skipped. Failed tasks include the last few lines of their output.
    Debug {
        /// Pipeline Identifier.
        pipeline_id: String,

        /// Run Identifier.
        run_id: u64,

        /// How many lines of output to show for each failed task.
        #[arg(short, long, default_value = "10")]
        lines: usize,
    },

    /// Start a run.
    Start {
        /// Pipeline Identifier.
        pipeline_id: String,

        /// Optional environment variables to pass to your run. Format: Key=Value
        #[arg(short, long)]
        variable: Vec<String>,

        /// Name of a variable to pass to your run whose value is kept secret. Gofer asks for each value with the
        /// typing hidden, or reads it from stdin when only one is given, so it stays out of your shell history. The
        /// value is never stored: the run shows `run_secret{{KEY}}` in its place, and it's lost if Gofer restarts
        /// before the run's tasks start.
        #[arg(long, value_name = "KEY")]
        secret_variable: Vec<String>,

        /// Start the run even if today is one of the pipeline's skip dates.
        #[arg(short, long)]
        force: bool,

        /// Wait for the run to finish, showing each task as it starts and ends. On a terminal, each running task's
        /// newest log line is shown under it. If the run doesn't succeed, prints what went wrong (like `gofer run
        /// debug`) and exits with 1. Ctrl-C only stops the waiting; the run keeps going.
        #[arg(short, long)]
        wait: bool,

        /// Stop waiting after this long, like `10m` or `1h30m`, and exit with 1. The run keeps going.
        #[arg(long, value_name = "DURATION", value_parser = humantime::parse_duration, requires = "wait")]
        timeout: Option<std::time::Duration>,
    },

    /// Cancel a run.
    Cancel {
        /// Pipeline Identifier.
        pipeline_id: String,

        /// Run Identifier.
        run_id: u64,
    },
}

impl Cli {
    pub async fn handle_run_subcommands(&self, command: RunSubcommands) -> Result<()> {
        let cmds = command.command;
        match cmds {
            RunCommands::List {
                pipeline_id,
                limit,
                offset,
                no_reverse,
            } => {
                self.run_list(command.namespace, &pipeline_id, limit, offset, no_reverse)
                    .await
            }
            RunCommands::Get {
                pipeline_id,
                run_id,
            } => self.run_get(command.namespace, &pipeline_id, run_id).await,
            RunCommands::Debug {
                pipeline_id,
                run_id,
                lines,
            } => {
                self.run_debug(command.namespace, &pipeline_id, run_id, lines)
                    .await
            }
            RunCommands::Start {
                pipeline_id,
                variable,
                secret_variable,
                force,
                wait,
                timeout,
            } => {
                self.run_start(
                    command.namespace,
                    &pipeline_id,
                    variable,
                    secret_variable,
                    force,
                    wait.then_some(Wait { timeout }),
                )
                .await
            }
            RunCommands::Cancel {
                pipeline_id,
                run_id,
            } => {
                self.run_cancel(command.namespace, &pipeline_id, run_id)
                    .await
            }
        }
    }
}

/// Asks `run_start` to wait for the run to finish. See `gofer run start --wait`.
pub(crate) struct Wait {
    pub timeout: Option<std::time::Duration>,
}

/// The first line of `run get` and `run debug`, so both commands start out looking the same.
fn run_title(run: &gofer_sdk::api::types::Run) -> String {
    format!(
        "  Run {} for pipeline {} (v{}) :: {} :: {}",
        format!("#{}", run.run_id).cyan(),
        run.pipeline_id.cyan(),
        run.pipeline_config_version,
        colorize_status_text(run.state),
        colorize_status_text(run.status)
    )
}

/// What goes in front of a run's status reason. Being skipped isn't a failure, so it shouldn't look like one.
fn reason_label(run: &gofer_sdk::api::types::Run) -> String {
    if run.status == gofer_sdk::api::types::RunStatus::Skipped {
        "Skipped".dimmed().to_string()
    } else {
        "Failure".red().to_string()
    }
}

/// Who started a run, with the token kind tacked on when Gofer made the token itself (an extension or a run).
pub(crate) fn initiator_text(initiator: &gofer_sdk::api::types::Initiator) -> String {
    use gofer_sdk::api::types::TokenKind;

    match initiator.kind {
        TokenKind::User | TokenKind::Bootstrap | TokenKind::Anonymous => initiator.user.clone(),
        kind => format!("{} ({kind})", initiator.user),
    }
}

impl Cli {
    pub async fn run_list(
        &self,
        namespace_id: Option<String>,
        pipeline_id: &str,
        limit: u64,
        offset: u64,
        no_reverse: bool,
    ) -> Result<()> {
        let namespace = match namespace_id {
            Some(namespace) => namespace,
            None => self.conf.namespace.clone(),
        };

        let reverse = !no_reverse;

        let runs = self
            .client
            .list_runs(
                &namespace,
                pipeline_id,
                Some(limit),
                Some(offset),
                Some(reverse),
                None,
            )
            .await
            .context("Could not successfully retrieve runs from Gofer api")?
            .into_inner()
            .runs;

        let mut table = comfy_table::Table::new();
        table
            .load_style(comfy_table::presets::ASCII_MARKDOWN)
            .set_content_arrangement(ContentArrangement::Dynamic)
            .set_header(vec![
                Cell::new("id")
                    .set_alignment(CellAlignment::Center)
                    .fg(Color::Blue),
                Cell::new("started")
                    .set_alignment(CellAlignment::Center)
                    .fg(Color::Blue),
                Cell::new("ended")
                    .set_alignment(CellAlignment::Center)
                    .fg(Color::Blue),
                Cell::new("duration")
                    .set_alignment(CellAlignment::Center)
                    .fg(Color::Blue),
                Cell::new("state")
                    .set_alignment(CellAlignment::Center)
                    .fg(Color::Blue),
                Cell::new("status")
                    .set_alignment(CellAlignment::Center)
                    .fg(Color::Blue),
                Cell::new("started by")
                    .set_alignment(CellAlignment::Center)
                    .fg(Color::Blue),
            ]);

        for run in runs {
            table.add_row(vec![
                Cell::new(run.run_id).fg(Color::Green),
                Cell::new(self.format_time(run.started).unwrap_or_else(|| {
                    // A run can finish without ever starting if it was skipped, or cancelled while it was queued.
                    if run.state == gofer_sdk::api::types::RunState::Complete {
                        "Never".to_string()
                    } else {
                        "Queued".to_string()
                    }
                })),
                Cell::new(self.format_time(run.ended).unwrap_or("Unknown".to_string())),
                Cell::new(duration(run.started as i64, run.ended as i64)),
                Cell::new(run.state).fg(colorize_status_text_comfy(run.state)),
                Cell::new(run.status).fg(colorize_status_text_comfy(run.status)),
                Cell::new(initiator_text(&run.initiator)),
            ]);
        }

        println!("{}", &table.to_string());
        Ok(())
    }

    pub async fn run_get(
        &self,
        namespace_id: Option<String>,
        pipeline_id: &str,
        run_id: u64,
    ) -> Result<()> {
        let namespace = match namespace_id {
            Some(namespace) => namespace,
            None => self.conf.namespace.clone(),
        };

        let run = self
            .client
            .get_run(&namespace, pipeline_id, run_id)
            .await
            .context("Could not successfully retrieve run from Gofer api")?
            .into_inner()
            .run;

        let mut task_executions = self
            .client
            .list_task_executions(&namespace, pipeline_id, run_id)
            .await
            .context("Could not successfully retrieve task executions from Gofer api")?
            .into_inner()
            .task_executions;

        task_executions.sort_by_key(|a| a.task.depends_on.len());

        let mut task_rows = vec![];

        for task in task_executions.iter() {
            let state_prefix: &str = match task.state {
                gofer_sdk::api::types::TaskExecutionState::Running => "Running for",
                gofer_sdk::api::types::TaskExecutionState::Waiting
                | gofer_sdk::api::types::TaskExecutionState::Processing => "Waiting for",
                _ => "Lasted",
            };

            let depends_on = dependencies(&task.task.depends_on);

            task_rows.push(vec![
                Cell::new(&task.task_id).fg(Color::Blue),
                Cell::new(
                    self.format_time(task.started)
                        .unwrap_or("Not yet".to_string()),
                ),
                Cell::new(format!(
                    "{} {}",
                    state_prefix,
                    duration(task.started as i64, task.ended as i64)
                )),
                Cell::new(task.state).fg(colorize_status_text_comfy(task.state)),
                Cell::new(task.status).fg(colorize_status_text_comfy(task.status)),
                Cell::new(if depends_on.is_empty() {
                    "Immediately".to_string()
                } else {
                    depends_on.join("\n")
                }),
            ]);
        }

        const TEMPLATE: &str = r#"
  {{ vertical_line }} Initiated by {{ initiator_name }}
  {%- for line in timing %}
  {{ vertical_line }} {{ line }}
  {%- endfor %}
  {%- if token_id %}
  {{ vertical_line }} Injected Token ID: {{ token_id }}
  {%- endif %}
  {%- if status_reason %}
  {{ vertical_line }} {{ status_message }}: {{ status_reason.reason }}: {{ status_reason.description }}
  {%- endif %}

  $ Task Executions:
  {%- for line in task_executions %}
  {{ line }}
  {%- endfor %}
"#;

        let mut tera = tera::Tera::default();
        tera.add_raw_template("main", TEMPLATE)
            .context("Failed to render context")?;

        let mut context = tera::Context::new();
        context.insert("vertical_line", &rail());
        context.insert(
            "initiator_name",
            &initiator_text(&run.initiator).blue().to_string(),
        );
        context.insert("timing", &self.run_timing(&run));
        context.insert("token_id", &run.token_id);
        context.insert(
            "task_executions",
            &rail_table(
                &["TASK", "STARTED", "DURATION", "STATE", "STATUS", "STARTS"],
                task_rows,
            ),
        );
        context.insert("status_reason", &run.status_reason);
        context.insert("status_message", &reason_label(&run));

        let content = tera.render("main", &context)?;
        println!("{}", run_title(&run));
        println!("{}", content.trim_end());

        let mut run_ordered = task_executions.clone();
        debug::sort_by_run_order(&mut run_ordered);

        let mut problems: Vec<_> = run_ordered
            .iter()
            .filter(|task| {
                task.state == gofer_sdk::api::types::TaskExecutionState::Complete
                    && task.status != gofer_sdk::api::types::TaskExecutionStatus::Successful
            })
            .collect();
        problems.sort_by_key(|task| debug::problem_rank(task));

        if !problems.is_empty() {
            let task_width = problems
                .iter()
                .map(|task| task.task_id.chars().count())
                .max()
                .unwrap_or(0);

            let mut output = vec![String::new(), "  $ Problems:".to_string()];

            for task in problems {
                let mut line = format!(
                    "  {} {}  {}",
                    rail(),
                    format!("{:<task_width$}", task.task_id).blue(),
                    debug::status_text(task)
                );

                if task.status != gofer_sdk::api::types::TaskExecutionStatus::Skipped
                    && let Some(reason) = &task.status_reason
                {
                    line.push_str(&format!(": {}", reason.reason).dimmed().to_string());
                }

                output.push(line);
            }

            output.push(String::new());
            output.push(format!(
                "* Use '{}' for details.",
                format!("gofer run debug {} {}", run.pipeline_id, run.run_id).cyan()
            ));

            println!("{}", output.join("\n"));
        }

        Ok(())
    }

    pub async fn run_start(
        &self,
        namespace_id: Option<String>,
        pipeline_id: &str,
        variables: Vec<String>,
        secret_variables: Vec<String>,
        force: bool,
        wait: Option<Wait>,
    ) -> Result<()> {
        let namespace = match namespace_id {
            Some(namespace) => namespace,
            None => self.conf.namespace.clone(),
        };

        let mut variable_map = HashMap::new();

        for var in variables {
            let split_var = var.split_once('=');
            match split_var {
                Some((key, value)) => {
                    variable_map.insert(key.into(), value.into());
                }
                None => {
                    bail!(
                        "malformed variable '{}'; must be in format <KEY>=<VALUE>",
                        var
                    );
                }
            }
        }

        // Piped input is read in full for a single value, so there's no way to split it between several.
        if secret_variables.len() > 1 && !std::io::stdin().is_terminal() {
            bail!(
                "stdin can only hold the value of one --secret-variable; run this in a terminal to be asked for each"
            );
        }

        let mut secret_variable_map = HashMap::new();
        for key in secret_variables {
            let value = crate::cli::secret::read_secret(&key, false)
                .with_context(|| format!("Could not read the value of secret variable '{key}'"))?;
            secret_variable_map.insert(key, value);
        }

        let response = self
            .client
            .start_run(
                &namespace,
                pipeline_id,
                &gofer_sdk::api::types::StartRunRequest {
                    variables: variable_map,
                    secret_variables: secret_variable_map,
                    force,
                },
            )
            .await
            .context("Could not successfully start the pipeline run")?;

        if response.run.status == gofer_sdk::api::types::RunStatus::Skipped {
            let reason = response
                .run
                .status_reason
                .as_ref()
                .map(|reason| reason.description.as_str())
                .unwrap_or("Unknown reason");

            // Whoever's waiting wanted the run's result, and there won't be one.
            if wait.is_some() {
                bail!(
                    "Run #{} was skipped: {reason}. Use --force to start it anyway",
                    response.run.run_id
                );
            }

            println!(
                "Run {} was skipped: {}",
                format!("#{}", response.run.run_id).blue(),
                reason
            );
            println!("\n  Use {} to start a run anyway.", "--force".yellow());
            return Ok(());
        }

        success!(
            "Started new run {}",
            format!("#{}", response.run.run_id).blue()
        );

        if let Some(wait) = wait {
            return self
                .run_wait(&namespace, pipeline_id, response.run.run_id, wait.timeout)
                .await;
        }

        println!(
            "{}",
            format!(
                "\n  View details of your new run: {}",
                format!(
                    "gofer fetch {} {}",
                    response.run.pipeline_id, response.run.run_id
                )
                .yellow()
            )
        );
        println!(
            "{}",
            format!(
                "  List all task executions: {}",
                format!(
                    "gofer fetch {} {} +",
                    response.run.pipeline_id, response.run.run_id
                )
                .yellow()
            )
        );
        Ok(())
    }

    pub async fn run_cancel(
        &self,
        namespace_id: Option<String>,
        pipeline_id: &str,
        run_id: u64,
    ) -> Result<()> {
        let namespace = match namespace_id {
            Some(namespace) => namespace,
            None => self.conf.namespace.clone(),
        };

        self.client
            .cancel_run(&namespace, pipeline_id, run_id)
            .await
            .context("Could not successfully cancel run")?;

        success!("run '{}' cancelled", run_id);
        Ok(())
    }
}
