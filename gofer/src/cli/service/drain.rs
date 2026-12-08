//! `gofer service drain` and `gofer service undrain`: stopping new work so Gofer can be safely stopped for an upgrade
//! or restart, and starting it back up afterward.
//!
//! Draining turns on `ignore_pipeline_run_events`, which refuses new runs and holds queued ones. Then we wait until
//! nothing is running, printing a line whenever a run makes progress or finishes so it reads the same in a terminal
//! as in a CI log:
//!
//! ```text
//!   Waiting on 2 running runs; 1 queued run held until Gofer is undrained
//!   default/build #12  2 of 5 tasks done, running test
//!   default/deploy #4  0 of 1 tasks done, running deploy
//!   default/build #12  3 of 5 tasks done, running lint, package
//!   default/deploy #4  finished, successful
//! ```
//!
//! Like `gofer run start --wait`, we poll every couple of seconds instead of following the event stream. Events would
//! need the list of running runs to start from anyway, have to be subscribed to before taking that list or we could
//! wait forever on a run that already finished, and need resyncing when the connection drops.

use crate::cli::{Cli, api_error_message};
use anyhow::{Result, anyhow, bail};
use colored::Colorize;
use gofer_sdk::api::types::{
    Run, RunStatus, TaskExecution, TaskExecutionState, UpdateSystemPreferencesRequest,
};
use polyfmt::{println, success, warning};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

/// How often we ask Gofer what's still running.
const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// How many polls in a row can fail before we give up. Enough to ride out a network blip.
const MAX_POLL_FAILURES: u32 = 5;

/// Draining is saved in the database, so it lasts through the restart it's usually for. Easy to forget, and a Gofer
/// that's still drained after an upgrade looks broken to everyone whose runs won't start.
const UNDRAIN_REMINDER: &str = "Gofer stays drained through a restart. Once it's back up, run 'gofer service \
                                undrain' to start accepting runs again";

/// A run, by namespace, pipeline, and run id. Sorted that way too, so lines come out in the same order each poll.
type RunKey = (String, String, u64);

/// How far along a run is, as of the last poll. A line is printed whenever this changes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Progress {
    done: usize,
    total: usize,
    running: Vec<String>,
}

impl Progress {
    fn new(tasks: &[TaskExecution]) -> Self {
        let mut running: Vec<String> = tasks
            .iter()
            .filter(|task| task.state == TaskExecutionState::Running)
            .map(|task| task.task_id.clone())
            .collect();
        running.sort();

        Self {
            done: tasks
                .iter()
                .filter(|task| task.state == TaskExecutionState::Complete)
                .count(),
            total: tasks.len(),
            running,
        }
    }
}

impl std::fmt::Display for Progress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} of {} tasks done", self.done, self.total)?;
        if !self.running.is_empty() {
            write!(f, ", running {}", self.running.join(", "))?;
        }
        Ok(())
    }
}

impl Cli {
    /// Drains Gofer, then waits until no runs are running. Ctrl-C only stops the waiting; Gofer stays drained. Returns
    /// an error whenever we stop before nothing is running, so a script can't take that as safe to stop Gofer.
    pub(super) async fn service_drain(&self, no_wait: bool) -> Result<()> {
        self.set_drained(true).await?;
        success!("Gofer is drained; it won't accept new runs or start queued ones");

        if no_wait {
            warning!("{UNDRAIN_REMINDER}");
            return Ok(());
        }

        // A slow poll would otherwise be followed by a burst of the ticks it missed.
        let mut poll = tokio::time::interval(POLL_INTERVAL);
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut failures = 0;

        let ctrl_c = tokio::signal::ctrl_c();
        tokio::pin!(ctrl_c);

        let mut seen: BTreeMap<RunKey, Progress> = BTreeMap::new();
        let mut last_queued: Option<u64> = None;
        let mut still_running = 0;

        let queued = loop {
            tokio::select! {
                _ = poll.tick() => {
                    let active = match self.client.list_active_runs().await {
                        Ok(active) => active.into_inner(),
                        Err(e) => {
                            failures += 1;
                            if failures >= MAX_POLL_FAILURES {
                                bail!(
                                    "Stopped waiting since Gofer couldn't be reached ({}); it's still drained. Run \
                                     'gofer service drain' again to keep waiting",
                                    api_error_message(e)
                                );
                            }
                            continue;
                        }
                    };
                    failures = 0;
                    still_running = active.running.len();

                    // Queued runs don't hold up the drain, but they all start the moment Gofer is undrained, so
                    // they're worth knowing about.
                    let queued = runs_text(active.queued as usize, "queued");
                    match last_queued {
                        None if active.running.is_empty() => {}
                        None if active.queued == 0 => println!(
                            "  Waiting on {}",
                            runs_text(active.running.len(), "running")
                        ),
                        None => println!(
                            "  Waiting on {}; {queued} held until Gofer is undrained",
                            runs_text(active.running.len(), "running")
                        ),
                        Some(before) if before != active.queued => {
                            println!("  {queued} held until Gofer is undrained")
                        }
                        _ => {}
                    }
                    last_queued = Some(active.queued);

                    self.print_drain_changes(&active.running, &mut seen).await;

                    if active.running.is_empty() {
                        break active.queued;
                    }
                }
                _ = &mut ctrl_c => {
                    bail!(
                        "Stopped waiting with {} still going; Gofer is still drained. Run 'gofer service drain' \
                         again to keep waiting, or 'gofer service undrain' to start accepting runs again",
                        runs_text(still_running, "")
                    );
                }
            }
        };

        success!("No runs are running; it's safe to stop Gofer");
        if queued > 0 {
            println!(
                "  {} will start once Gofer is undrained",
                runs_text(queued as usize, "queued")
            );
        }
        warning!("{UNDRAIN_REMINDER}");

        Ok(())
    }

    pub(super) async fn service_undrain(&self) -> Result<()> {
        self.set_drained(false).await?;
        success!("Gofer is accepting runs again; queued runs will start as slots free up");
        Ok(())
    }

    async fn set_drained(&self, drained: bool) -> Result<()> {
        self.client
            .update_system_preferences(&UpdateSystemPreferencesRequest {
                ignore_pipeline_run_events: Some(drained),
            })
            .await
            .map_err(|e| {
                anyhow!(
                    "Could not {} Gofer; {}",
                    if drained { "drain" } else { "undrain" },
                    api_error_message(e)
                )
            })?;

        Ok(())
    }

    /// Prints a line for each run that finished since the last poll, and for each running run whose progress changed.
    /// A run that started and finished between two polls is never printed, which is fine, since we're only waiting on
    /// what's left.
    async fn print_drain_changes(&self, running: &[Run], seen: &mut BTreeMap<RunKey, Progress>) {
        let current: BTreeSet<RunKey> = running.iter().map(run_key).collect();

        let finished: Vec<RunKey> = seen
            .keys()
            .filter(|key| !current.contains(*key))
            .cloned()
            .collect();

        for key in finished {
            seen.remove(&key);
            let (namespace, pipeline_id, run_id) = &key;

            // Only for the line, so if the run can't be fetched we still know it isn't running anymore.
            let how = match self.client.get_run(namespace, pipeline_id, *run_id).await {
                Ok(run) => format!("finished, {}", status_text(run.into_inner().run.status)),
                Err(_) => "finished".to_string(),
            };

            println!("  {}  {how}", run_name(&key));
        }

        for run in running {
            let key = run_key(run);

            // The run may have finished since we listed it; the next poll will say so.
            let Ok(tasks) = self
                .client
                .list_task_executions(&run.namespace_id, &run.pipeline_id, run.run_id)
                .await
            else {
                continue;
            };

            let progress = Progress::new(&tasks.into_inner().task_executions);
            if seen.get(&key) != Some(&progress) {
                println!("  {}  {progress}", run_name(&key));
                seen.insert(key, progress);
            }
        }
    }
}

fn run_key(run: &Run) -> RunKey {
    (
        run.namespace_id.clone(),
        run.pipeline_id.clone(),
        run.run_id,
    )
}

fn run_name((namespace, pipeline_id, run_id): &RunKey) -> String {
    format!("{namespace}/{pipeline_id} #{run_id}")
        .blue()
        .to_string()
}

fn status_text(status: RunStatus) -> String {
    match status {
        RunStatus::Successful => "successful".green().to_string(),
        RunStatus::Failed => "failed".red().to_string(),
        RunStatus::Cancelled => "cancelled".yellow().to_string(),
        _ => status.to_string().to_lowercase(),
    }
}

/// "1 running run", "3 queued runs", or with no kind, "2 runs".
fn runs_text(count: usize, kind: &str) -> String {
    let plural = if count == 1 { "" } else { "s" };
    if kind.is_empty() {
        format!("{count} run{plural}")
    } else {
        format!("{count} {kind} run{plural}")
    }
}
