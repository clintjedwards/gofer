//! What `gofer up` prints about builds. On a terminal every build gets its own line, which counts up while it runs and
//! turns into its result when it's done:
//!
//! ```text
//! ✓ notify   built in 0.9s
//! ⠋ report   12s  cargo build --release
//! ⠋ scan     3s   RUN go build ./...
//! · cleanup  waiting
//! ```
//!
//! Anywhere else there's a line for each result, and the shared spinner, when there is one, shows what's running:
//!
//! ```text
//! ✓ cleanup  built in 1.2s
//! ⠋ report  cargo build --release  12s  ·  scan  RUN go build ./...  3s
//! ```
//!
//! A failed build says what failed, its last lines and where the whole log is. On a terminal that comes after every
//! build is done, so it doesn't land in the middle of the lines that are still changing:
//!
//! ```text
//! x scan  Failed at: go build ./... (exit code 1)
//!       <its last 20 lines>
//!     Full log: ~/.cache/gofer/builds/default-nightly-scan-20261124T120000.log
//! ```

use super::{logs, progress::Failure, tips::Tip};
use colored::Colorize;
use indicatif::{MultiProgress, ProgressBar, ProgressDrawTarget, ProgressState, ProgressStyle};
use polyfmt::{Format, get_global_formatter, print, println, success};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fmt,
    sync::Mutex,
    time::{Duration, Instant},
};

/// The formats that are read by people. Tips and notes are left out of the others.
fn for_people() -> Vec<Format> {
    vec![Format::Spinner, Format::Plain, Format::Tree]
}

/// The same spinner polyfmt uses, so the lines look like the rest of the output. The last one is shown when it stops.
pub const TICKS: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏", " "];

/// Shows how each build is going. Builds are numbered by their place in the labels they were created with, and every
/// method takes `&self` so builds running at the same time can share one.
pub struct Progress {
    labels: Vec<String>,
    width: usize,

    /// Each build's own line, when they're drawn on a terminal.
    lines: Option<(MultiProgress, Vec<ProgressBar>)>,

    /// Without lines, the step each running build is on and since when, for the shared spinner.
    running: Mutex<BTreeMap<usize, (String, Instant)>>,

    /// Failures held back until the lines are done.
    failures: Mutex<Vec<(usize, anyhow::Error)>>,
}

impl Progress {
    /// A label names the tasks a build is for, like `notify, scan`. `lines` gives every build its own line, which only
    /// works on a terminal with the spinner format.
    pub fn new(labels: Vec<String>, lines: bool) -> Self {
        let width = (labels.iter())
            .map(|label| label.chars().count())
            .max()
            .unwrap_or(0);

        let lines = lines.then(|| {
            // polyfmt's spinner would draw over our lines, so it waits until they're done.
            get_global_formatter().lock().unwrap().pause();

            let multi = MultiProgress::with_draw_target(ProgressDrawTarget::stdout());
            let waiting = ProgressStyle::with_template(" {spinner:.dim} {prefix}  {wide_msg:.dim}")
                .unwrap()
                .tick_strings(&["·", "·"]);

            let bars = (labels.iter())
                .map(|label| {
                    // Set up before it's added, so it never shows half done.
                    let bar = ProgressBar::new_spinner()
                        .with_style(waiting.clone())
                        .with_prefix(format!("{label:<width$}"))
                        .with_message("waiting");
                    let bar = multi.add(bar);
                    bar.tick();
                    bar
                })
                .collect();

            (multi, bars)
        });

        Self {
            labels,
            width,
            lines,
            running: Mutex::new(BTreeMap::new()),
            failures: Mutex::new(vec![]),
        }
    }

    /// The build has started, so its time starts counting from now.
    pub fn started(&self, build: usize) {
        let Some((_, bars)) = &self.lines else {
            return self.step(build, "starting");
        };

        // The time is padded so the steps after it line up while builds are under 1000 seconds.
        let style = ProgressStyle::with_template(" {spinner} {prefix}  {secs:<4} {wide_msg:.dim}")
            .unwrap()
            .tick_strings(TICKS)
            .with_key("secs", |state: &ProgressState, w: &mut dyn fmt::Write| {
                let _ = write!(w, "{}s", state.elapsed().as_secs());
            });

        // The time resets first, or the line shows how long it waited for a moment.
        let bar = &bars[build];
        bar.reset_elapsed();
        bar.set_message("starting");
        bar.set_style(style);
        bar.enable_steady_tick(Duration::from_millis(120));
    }

    /// The step a build is on, like `cargo build --release`.
    pub fn step(&self, build: usize, step: &str) {
        match &self.lines {
            Some((_, bars)) => bars[build].set_message(step.to_string()),
            None => {
                (self.running.lock().unwrap()).insert(build, (step.into(), Instant::now()));
            }
        }
    }

    /// Updates the shared spinner with every running build's step, like `report  cargo build --release  12s`. Lines
    /// update themselves, so this does nothing for them.
    pub fn tick(&self) {
        if self.lines.is_some() {
            return;
        }

        let now = Instant::now();
        let running = self.running.lock().unwrap();
        let line: Vec<String> = (running.iter())
            .map(|(build, (step, since))| {
                let label = &self.labels[*build];
                format!("{label}  {step}  {}s", (now - *since).as_secs())
            })
            .collect();

        if !line.is_empty() {
            print!("{}", line.join("  ·  "); vec![Format::Spinner]);
        }
    }

    pub fn built(&self, build: usize, took: Duration) {
        let label = format!("{:<width$}", self.labels[build], width = self.width);
        let message = format!("{label}  built in {:.1}s", took.as_secs_f64());

        match &self.lines {
            Some((_, bars)) => finish(&bars[build], format!("{} {message}", "✓".green())),
            None => {
                self.running.lock().unwrap().remove(&build);
                success!("{message}");
            }
        }
    }

    pub fn failed(&self, build: usize, error: anyhow::Error) {
        match &self.lines {
            Some((_, bars)) => {
                let label = format!("{:<width$}", self.labels[build], width = self.width);
                finish(
                    &bars[build],
                    format!("{} {label}  failed, details below", "x".red()),
                );
                self.failures.lock().unwrap().push((build, error));
            }
            None => {
                self.running.lock().unwrap().remove(&build);
                print_failed(&self.labels[build], &error);
            }
        }
    }

    /// Hands the terminal back to polyfmt once every build is done, and says why the ones that failed did.
    pub fn finish(&self) {
        if self.lines.is_some() {
            get_global_formatter().lock().unwrap().resume();
        }

        for (build, error) in std::mem::take(&mut *self.failures.lock().unwrap()) {
            print_failed(&self.labels[build], &error);
        }
    }
}

/// Stops a build's line and leaves it showing its result.
fn finish(bar: &ProgressBar, message: String) {
    bar.set_style(ProgressStyle::with_template(" {wide_msg}").unwrap());
    bar.finish_with_message(message);
}

/// Says why a task's build failed. When it was a step that failed, that includes its last lines and where the log is.
fn print_failed(task: &str, error: &anyhow::Error) {
    let failed = match error.downcast_ref::<Failure>() {
        Some(failure) => Failed {
            task,
            error: failure.message.clone(),
            output: failure.output.clone(),
            log: Some(logs::shorten(&failure.log)),
        },
        None => Failed {
            task,
            error: format!("{error:#}"),
            output: vec![],
            log: None,
        },
    };

    get_global_formatter().lock().unwrap().error(&failed);
}

pub fn tips(tips: &[Tip]) {
    for tip in tips {
        println!("Tip: {}", tip.message; for_people());
    }
}

/// For when Docker isn't on amd64, like on an ARM Mac. Images are always for amd64, so building them is emulated.
pub fn emulated() {
    println!("Building for linux/amd64. This uses emulation, so compiling can be slow."; for_people());
}

/// A size the way people say it, like `310MB` or `1.2GB`.
pub fn bytes(size: u64) -> String {
    const MB: f64 = 1000.0 * 1000.0;

    match size as f64 / MB {
        mb if mb >= 1000.0 => format!("{:.1}GB", mb / 1000.0),
        mb => format!("{mb:.0}MB"),
    }
}

/// A failed build, as one message for people and as fields for JSON.
#[derive(Serialize)]
struct Failed<'a> {
    task: &'a str,
    error: String,
    output: Vec<String>,
    log: Option<String>,
}

impl fmt::Display for Failed<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}  {}", self.task, self.error)?;
        for line in &self.output {
            write!(f, "\n    {line}")?;
        }
        if let Some(log) = &self.log {
            write!(f, "\nFull log: {log}")?;
        }
        Ok(())
    }
}
