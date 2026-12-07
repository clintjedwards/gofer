//! `gofer run start --wait`: follows a run until it's done and says how it went.
//!
//! On a terminal it draws the live view from [`super::view`]. Anywhere else, like a pipe, CI, or an agent's shell, it
//! prints a line whenever the run or one of its tasks changes, so the output reads the same in a log as it did live:
//!
//! ```text
//!   #12 queued, waiting to start
//!   #12 running
//!   build   running
//!   build   successful (42s)
//!   test    failed (exit 1) (1m03s)
//! ```
//!
//! We poll the run every couple of seconds instead of following the event stream. Following events would need a
//! snapshot to start from, has to subscribe before taking it or it can miss the run ending, and has to resync if the
//! connection drops, all to save a couple of seconds.

use super::{
    debug::{offset, sort_by_run_order, status_text},
    view::{self, RunView, TaskView},
};
use crate::cli::{Cli, epoch_milli};
use crate::conf::cli::OutputFormat;
use anyhow::{Context, Result, bail};
use colored::Colorize;
use futures::StreamExt;
use gofer_sdk::api::types::{
    Run, RunState, RunStatus, TaskExecution, TaskExecutionState, TaskExecutionStatus,
};
use indicatif::{ProgressBar, ProgressDrawTarget, ProgressStyle};
use polyfmt::{pause, println, resume, success};
use std::{
    collections::HashMap,
    io::IsTerminal,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::task::JoinSet;
use tokio_tungstenite::WebSocketStream;
use tungstenite::Message;

/// How often we ask Gofer how the run is going.
const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// How often the live view is redrawn, so times count up and the spinner turns between polls.
const REDRAW_INTERVAL: Duration = Duration::from_millis(250);

/// How many polls in a row can fail before we give up. Enough to ride out a network blip or Gofer restarting.
const MAX_POLL_FAILURES: u32 = 5;

impl Cli {
    /// Waits for a run to finish. Returns an error when the run didn't succeed, after printing what went wrong, so the
    /// CLI exits with 1. Ctrl-C and the timeout only stop the waiting; the run keeps going.
    pub(super) async fn run_wait(
        &self,
        namespace: &str,
        pipeline_id: &str,
        run_id: u64,
        timeout: Option<Duration>,
    ) -> Result<()> {
        let live = matches!(self.conf.output_format, OutputFormat::Spinner)
            && std::io::stdout().is_terminal();

        let mut watch = Watch::new(live);

        // A slow poll would otherwise be followed by a burst of the ticks it missed.
        let mut poll = tokio::time::interval(POLL_INTERVAL);
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut redraw = tokio::time::interval(REDRAW_INTERVAL);
        redraw.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut failures = 0;

        let ctrl_c = tokio::signal::ctrl_c();
        tokio::pin!(ctrl_c);

        let timed_out = async {
            match timeout {
                Some(timeout) => tokio::time::sleep(timeout).await,
                None => std::future::pending().await,
            }
        };
        tokio::pin!(timed_out);

        let stopped = loop {
            tokio::select! {
                _ = poll.tick() => {
                    match self.fetch_run(namespace, pipeline_id, run_id).await {
                        Ok((run, tasks)) => {
                            failures = 0;
                            let done = run.state == RunState::Complete;
                            watch.update(self, namespace, run, tasks);
                            if done {
                                break None;
                            }
                        }
                        Err(e) => {
                            failures += 1;
                            if failures >= MAX_POLL_FAILURES {
                                watch.finish();
                                return Err(e.context(format!(
                                    "Stopped waiting since Gofer couldn't be reached; run #{run_id} may still be \
                                     going. Check on it with '{}'",
                                    get_command(pipeline_id, run_id)
                                )));
                            }
                        }
                    }
                }
                _ = redraw.tick(), if live => watch.draw(),
                _ = &mut ctrl_c => break Some("Stopped waiting".to_string()),
                _ = &mut timed_out => {
                    let timeout = timeout.unwrap_or_default();
                    break Some(format!("Stopped waiting after {}", humantime::format_duration(timeout)));
                }
            }
        };

        let run = watch.finish();

        if let Some(stopped) = stopped {
            bail!(
                "{stopped}; run #{run_id} is still going. Check on it with '{}'",
                get_command(pipeline_id, run_id)
            );
        }

        // We only stop without a reason once a poll saw the run complete, so there's always a run here.
        let run = run.context("Run finished without being seen")?;
        let took = offset(run.ended.saturating_sub(run.started));

        if run.status == RunStatus::Successful {
            success!("Run {} finished after {took}", format!("#{run_id}").blue());
            return Ok(());
        }

        println!("");
        self.run_debug(Some(namespace.to_string()), pipeline_id, run_id, 10)
            .await?;
        println!("");

        let how = match run.status {
            RunStatus::Failed => format!("failed after {took}"),
            RunStatus::Cancelled if run.started == 0 => "was cancelled before it started".into(),
            RunStatus::Cancelled => format!("was cancelled after {took}"),
            RunStatus::Skipped => "was skipped".into(),
            _ => "ended in an unknown state".into(),
        };

        bail!("Run #{run_id} {how}")
    }

    async fn fetch_run(
        &self,
        namespace: &str,
        pipeline_id: &str,
        run_id: u64,
    ) -> Result<(Run, Vec<TaskExecution>)> {
        let run = self
            .client
            .get_run(namespace, pipeline_id, run_id)
            .await
            .context("Could not retrieve run from Gofer api")?
            .into_inner()
            .run;

        let tasks = self
            .client
            .list_task_executions(namespace, pipeline_id, run_id)
            .await
            .context("Could not retrieve task executions from Gofer api")?
            .into_inner()
            .task_executions;

        Ok((run, tasks))
    }
}

fn get_command(pipeline_id: &str, run_id: u64) -> String {
    format!("gofer run get {pipeline_id} {run_id}")
}

/// What we've seen of the run so far, and how we're showing it.
struct Watch {
    live: Option<Live>,
    run: Option<Run>,
    tasks: Vec<TaskExecution>,

    /// For the plain lines: the state of the run and each task when we last printed them.
    run_state: Option<RunState>,
    task_states: HashMap<String, (TaskExecutionState, TaskExecutionStatus)>,
}

/// The live view's drawing, and the newest log line of each running task.
struct Live {
    bar: ProgressBar,
    ticks: usize,
    logs: Arc<Mutex<HashMap<String, String>>>,

    /// One per task we've seen running. Dropping the set stops any that are still going.
    followers: JoinSet<()>,
}

impl Watch {
    fn new(live: bool) -> Self {
        let live = live.then(|| {
            // polyfmt's spinner would draw over the view, so it waits until we're done.
            pause!();

            let bar = ProgressBar::with_draw_target(None, ProgressDrawTarget::stdout());
            bar.set_style(ProgressStyle::with_template("{msg}").unwrap());

            Live {
                bar,
                ticks: 0,
                logs: Arc::new(Mutex::new(HashMap::new())),
                followers: JoinSet::new(),
            }
        });

        Self {
            live,
            run: None,
            tasks: vec![],
            run_state: None,
            task_states: HashMap::new(),
        }
    }

    fn update(&mut self, cli: &Cli, namespace: &str, run: Run, mut tasks: Vec<TaskExecution>) {
        match &mut self.live {
            Some(live) => {
                for task in &tasks {
                    let seen = self.task_states.get(&task.task_id).map(|(state, _)| *state);
                    if task.state == TaskExecutionState::Running
                        && seen != Some(TaskExecutionState::Running)
                    {
                        live.follow(cli, namespace, task);
                    }
                }
            }
            None => print_changes(&run, &mut tasks, self.run_state, &self.task_states),
        }

        self.run_state = Some(run.state);
        self.task_states = tasks
            .iter()
            .map(|task| (task.task_id.clone(), (task.state, task.status)))
            .collect();
        self.run = Some(run);
        self.tasks = tasks;

        self.draw();
    }

    fn draw(&mut self) {
        let (Some(live), Some(run)) = (&mut self.live, &self.run) else {
            return;
        };

        live.ticks += 1;
        live.bar
            .set_message(frame(run, &self.tasks, live).join("\n"));
    }

    /// Leaves the view's last frame on screen and hands the terminal back to polyfmt. Returns the run as we last saw
    /// it.
    fn finish(&mut self) -> Option<Run> {
        if let Some(mut live) = self.live.take() {
            if let Some(run) = &self.run {
                live.bar
                    .finish_with_message(frame(run, &self.tasks, &live).join("\n"));
            } else {
                live.bar.finish_and_clear();
            }
            live.followers.abort_all();
            resume!();
        }

        self.run.take()
    }
}

impl Live {
    /// Keeps the task's newest log line around for the view. The log is only decoration, so if it can't be read the
    /// task just doesn't get a line.
    fn follow(&mut self, cli: &Cli, namespace: &str, task: &TaskExecution) {
        let client = cli.client.clone();
        let logs = self.logs.clone();
        let namespace = namespace.to_string();
        let pipeline_id = task.pipeline_id.clone();
        let run_id = task.run_id;
        let task_id = task.task_id.clone();

        self.followers.spawn(async move {
            // Only the last line, since that's all we show. The stream then follows the log until the task is done.
            let Ok(conn) = client
                .get_logs(&namespace, &pipeline_id, run_id, &task_id, Some(1))
                .await
            else {
                return;
            };

            let stream = WebSocketStream::from_raw_socket(
                conn.into_inner(),
                tokio_tungstenite::tungstenite::protocol::Role::Client,
                None,
            )
            .await;
            let (_, mut read) = stream.split();

            while let Some(Ok(message)) = read.next().await {
                if let Message::Text(text) = message
                    && let Some(line) = view::clean_log_line(&text)
                {
                    logs.lock().unwrap().insert(task_id.clone(), line);
                }
            }
        });
    }
}

fn frame(run: &Run, tasks: &[TaskExecution], live: &Live) -> Vec<String> {
    let mut tasks: Vec<TaskView> = tasks.iter().map(TaskView::from).collect();
    view::sort_tasks(&mut tasks);

    let (width, height) = termion::terminal_size().unwrap_or((80, 24));
    let logs = live.logs.lock().unwrap();

    view::render(&view::Frame {
        run: &RunView {
            run_id: run.run_id,
            pipeline_id: run.pipeline_id.clone(),
            version: run.pipeline_config_version,
            state: run.state,
            started: run.started,
        },
        tasks: &tasks,
        logs: &logs,
        now: epoch_milli(),
        tick: live.ticks,
        width: width as usize,
        height: height as usize,
    })
}

/// Prints a line for each change since the last poll: the run being queued or starting, and tasks starting or
/// finishing. A task that started and finished between two polls only gets the line for finishing.
fn print_changes(
    run: &Run,
    tasks: &mut [TaskExecution],
    run_state: Option<RunState>,
    task_states: &HashMap<String, (TaskExecutionState, TaskExecutionStatus)>,
) {
    if run_state != Some(run.state) {
        match run.state {
            RunState::Pending => println!("  #{} queued, waiting to start", run.run_id),
            RunState::Running => println!("  #{} running", run.run_id),
            _ => {}
        }
    }

    sort_by_run_order(tasks);
    let width = tasks
        .iter()
        .map(|task| task.task_id.chars().count())
        .max()
        .unwrap_or(0);

    for task in tasks.iter() {
        let before = task_states.get(&task.task_id).map(|(state, _)| *state);
        if before == Some(task.state) {
            continue;
        }

        let id = format!("{:<width$}", task.task_id).blue();

        match task.state {
            TaskExecutionState::Running => println!("  {id}  running"),
            TaskExecutionState::Complete if task.started == 0 => {
                println!("  {id}  {}", status_text(task))
            }
            TaskExecutionState::Complete => println!(
                "  {id}  {} ({})",
                status_text(task),
                offset(task.ended.saturating_sub(task.started))
            ),
            _ => {}
        }
    }
}
