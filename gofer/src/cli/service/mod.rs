mod drain;

use super::{api_error_message, colorize_status_text_comfy, format_duration, rail, rail_table};
use crate::{api::start_web_services, cli::Cli, conf::size::format_bytes};
use anyhow::{Result, anyhow};
use clap::{Args, Subcommand};
use colored::Colorize;
use polyfmt::println;
use std::path::PathBuf;

#[derive(Debug, Args, Clone)]
pub struct ServiceSubcommands {
    #[clap(subcommand)]
    pub command: ServiceCommands,
}

#[derive(Debug, Subcommand, Clone)]
pub enum ServiceCommands {
    /// Start the Gofer API server.
    Start {
        /// Read the server config from this file instead of /etc/gofer/gofer_web.toml. 'gofer extension reload'
        /// rereads the same file.
        #[arg(short, long)]
        config: Option<PathBuf>,
    },

    /// Show various operator specific info about the Gofer server. Only accessible to admins.
    ///
    /// Shows the server's version and uptime, its runs, counts of what it holds, how its extensions are doing, how
    /// much disk it uses, and settings that probably shouldn't be on outside development.
    Info,

    /// Stop Gofer from starting new runs, then wait until it's safe to stop. Only accessible to admins.
    ///
    /// Use this before an upgrade or restart. New runs are refused and queued runs are held, then this waits for the
    /// running ones to finish, printing their progress as it goes. Ctrl-C only stops the waiting; Gofer stays
    /// drained. It exits with an error unless it saw every run finish.
    ///
    /// Gofer stays drained through a restart, so run 'gofer service undrain' once it's back up.
    Drain {
        /// Drain Gofer and return straight away, without waiting for running runs to finish.
        #[arg(long)]
        no_wait: bool,
    },

    /// Let Gofer accept runs again after 'gofer service drain'. Only accessible to admins.
    ///
    /// Queued runs that were held while Gofer was drained start straight away, as slots free up.
    Undrain,
}

impl Cli {
    pub async fn handle_service_subcommands(&self, command: ServiceSubcommands) -> Result<()> {
        let cmds = command.command;
        match cmds {
            ServiceCommands::Start { config } => start_web_services(config).await,
            ServiceCommands::Info => self.service_info().await,
            ServiceCommands::Drain { no_wait } => self.service_drain(no_wait).await,
            ServiceCommands::Undrain => self.service_undrain().await,
        }
    }

    async fn service_info(&self) -> Result<()> {
        let status = self
            .client
            .get_system_status()
            .await
            .map_err(|e| anyhow!("Could not get Gofer's status; {}", api_error_message(e)))?
            .into_inner();

        let run_status = if status.accepting_runs {
            "accepting new runs".green().to_string()
        } else {
            "not accepting new runs".red().to_string()
        };

        let commit: String = status.commit.trim().chars().take(7).collect();

        println!(
            "  Gofer {} :: {}",
            self.conf.api_base_url.cyan(),
            run_status
        );
        println!(
            "  {} Server version {}",
            rail(),
            format!("v{} ({commit})", status.semver).blue()
        );
        println!(
            "  {} Started {}",
            rail(),
            format_duration(status.started)
                .unwrap_or_else(|| "at an unknown time".into())
                .blue()
        );

        let runs = &status.runs;
        let running = if runs.global_limit == 0 {
            format!("{}, no limit", runs.running)
        } else {
            format!("{} of {}", runs.running, runs.global_limit)
        };

        print_section(
            "Runs",
            vec![
                field("Running", running),
                field("Queued", runs.queued.to_string()),
                field(
                    "Last day",
                    format!(
                        "{} successful, {} failed, {} cancelled",
                        runs.successful_last_day, runs.failed_last_day, runs.cancelled_last_day
                    ),
                ),
                field("All time", runs.total.to_string()),
            ],
        );

        let pipelines = if status.pipelines.disabled == 0 {
            status.pipelines.total.to_string()
        } else {
            format!(
                "{}, {} disabled",
                status.pipelines.total, status.pipelines.disabled
            )
        };

        print_section(
            "Counts",
            vec![
                field("Namespaces", status.namespaces.to_string()),
                field("Pipelines", pipelines),
                field("User tokens", status.user_tokens.to_string()),
            ],
        );

        println!();
        println!("  $ Extensions:");
        let extension_rows = status
            .extensions
            .iter()
            .map(|extension| {
                vec![
                    comfy_table::Cell::new(&extension.id).fg(comfy_table::Color::Blue),
                    comfy_table::Cell::new(extension.state.to_string())
                        .fg(colorize_status_text_comfy(extension.state)),
                    comfy_table::Cell::new(&extension.state_reason),
                ]
            })
            .collect();
        for line in rail_table(&[], extension_rows) {
            println!("  {line}");
        }

        let object_store = &status.storage.object_store;
        let objects = match object_store.limit_bytes {
            Some(limit) => {
                let percent = (object_store.used_bytes as u128 * 100)
                    .checked_div(limit as u128)
                    .unwrap_or(100);
                vec![
                    comfy_table::Cell::new("Objects").fg(comfy_table::Color::AnsiValue(245)),
                    comfy_table::Cell::new(format!(
                        "{} of {} ({percent}%)",
                        format_bytes(object_store.used_bytes),
                        format_bytes(limit)
                    ))
                    .fg(if percent >= NEARLY_FULL_PERCENT {
                        comfy_table::Color::Red
                    } else {
                        comfy_table::Color::Blue
                    }),
                ]
            }
            None => field(
                "Objects",
                format!("{}, no limit", format_bytes(object_store.used_bytes)),
            ),
        };

        print_section(
            "Storage",
            vec![
                objects,
                field("max_size", object_store.max_size.clone()),
                field("Images", format_bytes(status.storage.images_bytes)),
                field("Database", format_bytes(status.storage.database_bytes)),
            ],
        );

        if !status.warnings.is_empty() {
            println!();
            println!("  $ Warnings:");
            for warning in &status.warnings {
                println!("  {} {}", rail(), warning.yellow());
            }
        }

        Ok(())
    }
}

/// How full the object store gets before its usage is shown in red.
const NEARLY_FULL_PERCENT: u128 = 85;

/// A label and its value, as a row in a `$ Section:`.
fn field(key: &str, value: String) -> Vec<comfy_table::Cell> {
    vec![
        comfy_table::Cell::new(key).fg(comfy_table::Color::AnsiValue(245)),
        comfy_table::Cell::new(value).fg(comfy_table::Color::Blue),
    ]
}

fn print_section(title: &str, rows: Vec<Vec<comfy_table::Cell>>) {
    println!();
    println!("  $ {title}:");
    for line in rail_table(&[], rows) {
        println!("  {line}");
    }
}
