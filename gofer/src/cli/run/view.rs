//! What `gofer run start --wait` draws on a terminal while it waits. Every task gets a line that keeps its place for
//! the whole run, and a running task's newest log line hangs under it:
//!
//! ```text
//! ⠋ Run #12 for simple (v4) · running for 1m02s
//!   ✓ checkout  3s
//!   ⠋ test      12s
//!     └ test api::runs::start ... ok
//!   · deploy    waiting for test, lint
//! ```
//!
//! Everything here is plain functions of what the run looks like, so it can be tested without a terminal or a Gofer.

use super::debug::{dependency_depth, offset};
use crate::cli::builder::report::TICKS;
use colored::Colorize;
use gofer_sdk::api::types::{RunState, TaskExecution, TaskExecutionState, TaskExecutionStatus};
use lazy_regex::regex;
use std::collections::HashMap;

/// The parts of a run the header needs.
pub struct RunView {
    pub run_id: u64,
    pub pipeline_id: String,
    pub version: u64,
    pub state: RunState,
    pub started: u64,
}

/// The parts of a task execution a task's line needs.
pub struct TaskView {
    pub id: String,
    pub state: TaskExecutionState,
    pub status: TaskExecutionStatus,
    pub exit_code: Option<u8>,
    pub started: u64,
    pub ended: u64,

    /// The tasks it depends on, sorted.
    pub parents: Vec<String>,
}

impl From<&TaskExecution> for TaskView {
    fn from(task: &TaskExecution) -> Self {
        let mut parents: Vec<String> = task.task.depends_on.keys().cloned().collect();
        parents.sort();

        Self {
            id: task.task_id.clone(),
            state: task.state,
            status: task.status,
            exit_code: task.exit_code,
            started: task.started,
            ended: task.ended,
            parents,
        }
    }
}

/// Sorts tasks by how deep they sit in the dependency chain, then by id. That's close to the order they run in, and
/// unlike the order they actually started it never changes, so lines don't jump around while the run goes.
pub fn sort_tasks(tasks: &mut [TaskView]) {
    let deps: HashMap<&str, Vec<&str>> = tasks
        .iter()
        .map(|task| {
            let parents = task.parents.iter().map(String::as_str).collect();
            (task.id.as_str(), parents)
        })
        .collect();

    let depths: HashMap<String, usize> = tasks
        .iter()
        .map(|task| {
            (
                task.id.clone(),
                dependency_depth(&task.id, &deps, deps.len()),
            )
        })
        .collect();

    tasks.sort_by(|a, b| (depths[&a.id], &a.id).cmp(&(depths[&b.id], &b.id)));
}

/// What to draw, and how much room there is for it.
pub struct Frame<'a> {
    pub run: &'a RunView,

    /// Already sorted with [`sort_tasks`].
    pub tasks: &'a [TaskView],

    /// The newest log line of each task that has printed one, already cleaned with [`clean_log_line`].
    pub logs: &'a HashMap<String, String>,

    /// Epoch milliseconds, for how long things have been running.
    pub now: u64,

    /// How many times the frame has been drawn, which picks the spinner's frame.
    pub tick: usize,

    pub width: usize,
    pub height: usize,
}

/// Renders the whole view, one string per line. Lines are cut to the terminal's width, since a line that wraps throws
/// off where the next redraw starts.
pub fn render(frame: &Frame) -> Vec<String> {
    let spinner = TICKS[frame.tick % (TICKS.len() - 1)];
    let width = frame
        .tasks
        .iter()
        .map(|task| task.id.chars().count())
        .max()
        .unwrap_or(0);
    let by_id: HashMap<&str, &TaskView> = frame
        .tasks
        .iter()
        .map(|task| (task.id.as_str(), task))
        .collect();

    let mut lines = vec![header(frame.run, frame.now, spinner)];
    let mut tasks = vec![];

    for task in frame.tasks {
        let mut task_lines = vec![task_line(task, &by_id, width, frame.now, spinner)];
        if let Some(log) = shown_log(task, frame.logs) {
            task_lines.push(vec![
                Part::plain("    └ ".dimmed()),
                Part::plain(log.dimmed()),
            ]);
        }
        tasks.push((task, task_lines));
    }

    let total: usize = tasks.iter().map(|(_, task_lines)| task_lines.len()).sum();

    // Leave a line spare so the cursor has somewhere to sit below the view.
    if 1 + total < frame.height {
        lines.extend(tasks.into_iter().flat_map(|(_, task_lines)| task_lines));
    } else {
        lines.extend(too_tall(tasks));
    }

    lines
        .into_iter()
        .map(|parts| fit(parts, frame.width))
        .collect()
}

/// When every task won't fit, only the ones worth watching get their lines: the running ones and the ones that went
/// wrong. The rest are counted on one line.
fn too_tall(tasks: Vec<(&TaskView, Vec<Line>)>) -> Vec<Line> {
    let mut lines = vec![];
    let mut finished = 0;
    let mut waiting = 0;

    for (task, task_lines) in tasks {
        if task.state == TaskExecutionState::Running || is_problem(task) {
            lines.extend(task_lines);
        } else if task.state == TaskExecutionState::Complete {
            finished += 1;
        } else {
            waiting += 1;
        }
    }

    lines.push(vec![Part::plain(
        format!("  {finished} finished, {waiting} waiting").dimmed(),
    )]);
    lines
}

/// One line of the view, in pieces so it can be cut to the terminal's width before it's colored.
type Line = Vec<Part>;

struct Part {
    text: String,
    color: fn(&str) -> String,
}

impl Part {
    fn new(text: impl Into<String>, color: fn(&str) -> String) -> Self {
        Self {
            text: text.into(),
            color,
        }
    }

    /// Text that's already colored as a whole, like a dimmed log line. Cutting it short drops the color, which is
    /// fine since it only happens at the edge of the terminal.
    fn plain(text: impl ToString) -> Self {
        Self::new(text.to_string(), |text| text.to_string())
    }
}

/// Joins a line's parts, cutting it at `width` characters with an ellipsis.
fn fit(parts: Line, width: usize) -> String {
    let lengths: Vec<usize> = parts
        .iter()
        .map(|part| strip_ansi(&part.text).chars().count())
        .collect();

    if lengths.iter().sum::<usize>() <= width {
        return parts.iter().map(|part| (part.color)(&part.text)).collect();
    }

    // The ellipsis takes up the last column.
    let mut room = width.saturating_sub(1);
    let mut out = String::new();

    for (part, len) in parts.iter().zip(lengths) {
        if len <= room {
            out.push_str(&(part.color)(&part.text));
            room -= len;
            continue;
        }

        let cut: String = strip_ansi(&part.text).chars().take(room).collect();
        out.push_str(&(part.color)(&cut));
        break;
    }

    out.push('…');
    out
}

fn strip_ansi(text: &str) -> std::borrow::Cow<'_, str> {
    regex!(r"\x1b\[[0-9;]*m").replace_all(text, "")
}

fn header(run: &RunView, now: u64, spinner: &str) -> Line {
    let (icon, state) = match run.state {
        RunState::Pending => (spinner.to_string(), "queued, waiting to start".to_string()),
        RunState::Running => (
            spinner.to_string(),
            format!("running for {}", offset(now.saturating_sub(run.started))),
        ),
        _ => ("·".to_string(), run.state.to_string().to_lowercase()),
    };

    vec![
        Part::new(icon, |text| text.yellow().to_string()),
        Part::plain(" Run "),
        Part::new(format!("#{}", run.run_id), |text| text.cyan().to_string()),
        Part::plain(" for "),
        Part::new(&run.pipeline_id, |text| text.cyan().to_string()),
        Part::plain(format!(" (v{}) · {state}", run.version)),
    ]
}

fn task_line(
    task: &TaskView,
    by_id: &HashMap<&str, &TaskView>,
    width: usize,
    now: u64,
    spinner: &str,
) -> Line {
    let id = Part::new(format!("{:<width$}", task.id), |text| {
        text.blue().to_string()
    });
    let ran_for = |end: u64| offset(end.saturating_sub(task.started));

    let (icon, detail): (Part, Part) = match (task.state, task.status) {
        (TaskExecutionState::Running, _) => (
            Part::new(spinner, |text| text.yellow().to_string()),
            Part::plain(ran_for(now)),
        ),
        (TaskExecutionState::Complete, TaskExecutionStatus::Successful) => (
            Part::new("✓", |text| text.green().to_string()),
            Part::plain(ran_for(task.ended)),
        ),
        (TaskExecutionState::Complete, TaskExecutionStatus::Skipped) => (
            Part::new("↷", |text| text.dimmed().to_string()),
            Part::new("skipped", |text| text.dimmed().to_string()),
        ),
        (TaskExecutionState::Complete, TaskExecutionStatus::Cancelled) => (
            Part::new("⊘", |text| text.dimmed().to_string()),
            Part::new(with_time(task, "cancelled"), |text| {
                text.dimmed().to_string()
            }),
        ),
        (TaskExecutionState::Complete, TaskExecutionStatus::Failed) => {
            let failed = match task.exit_code {
                Some(code) => format!("failed (exit {code})"),
                None => "failed".to_string(),
            };
            (
                Part::new("✗", |text| text.red().to_string()),
                Part::new(with_time(task, &failed), |text| text.red().to_string()),
            )
        }
        (TaskExecutionState::Complete, _) => (
            Part::new("?", |text| text.red().to_string()),
            Part::new(with_time(task, "ended in an unknown state"), |text| {
                text.red().to_string()
            }),
        ),
        _ => (
            Part::new("·", |text| text.dimmed().to_string()),
            Part::new(waiting_text(task, by_id), |text| text.dimmed().to_string()),
        ),
    };

    vec![
        Part::plain("  "),
        icon,
        Part::plain(" "),
        id,
        Part::plain("  "),
        detail,
    ]
}

/// Puts how long a task ran in front of how it ended, when it ran at all.
fn with_time(task: &TaskView, text: &str) -> String {
    if task.started == 0 {
        return text.to_string();
    }

    format!(
        "{}  {text}",
        offset(task.ended.saturating_sub(task.started))
    )
}

/// A task that hasn't started is either waiting on its parents, or they're done and its container is on the way.
fn waiting_text(task: &TaskView, by_id: &HashMap<&str, &TaskView>) -> String {
    let unfinished: Vec<&str> = task
        .parents
        .iter()
        .filter(|parent| {
            by_id
                .get(parent.as_str())
                .is_some_and(|parent| parent.state != TaskExecutionState::Complete)
        })
        .map(String::as_str)
        .collect();

    if unfinished.is_empty() {
        "starting".to_string()
    } else {
        format!("waiting for {}", unfinished.join(", "))
    }
}

/// A running task shows what it last printed. Once it's done the line goes away, except when it went wrong, since its
/// last line is often why.
fn shown_log<'a>(task: &TaskView, logs: &'a HashMap<String, String>) -> Option<&'a String> {
    let shown = task.state == TaskExecutionState::Running
        || (is_problem(task) && task.status != TaskExecutionStatus::Skipped);

    if shown { logs.get(&task.id) } else { None }
}

fn is_problem(task: &TaskView) -> bool {
    task.state == TaskExecutionState::Complete && task.status != TaskExecutionStatus::Successful
}

/// Turns a raw log line into something that fits on one line of the view, or None when nothing printable is left, so
/// the line already shown stays up.
///
/// Task output is written for a terminal of its own, and passing it through as is would break ours:
/// - Progress bars redraw with `\r`, so `50%\r75%\r100%` arrives as one line. Only what's after the last `\r` is what
///   you'd see.
/// - Escape sequences for color (`\x1b[31m`), cursor movement (`\x1b[2K`), or window titles (`\x1b]0;title\x07`)
///   would color or move our lines instead.
/// - Tabs would take up a different width than the characters we count.
pub fn clean_log_line(raw: &str) -> Option<String> {
    let line = raw.trim_end_matches(['\n', '\r']);
    let line = line.rsplit('\r').next().unwrap_or(line);

    let line = regex!(r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[@-Z\\-_])")
        .replace_all(line, "");
    let line: String = line
        .replace('\t', "    ")
        .chars()
        .filter(|c| !c.is_control())
        .collect();

    let line = line.trim();
    (!line.is_empty()).then(|| line.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    fn task(
        id: &str,
        parents: &[&str],
        state: TaskExecutionState,
        status: TaskExecutionStatus,
    ) -> TaskView {
        TaskView {
            id: id.into(),
            state,
            status,
            exit_code: None,
            started: if state == TaskExecutionState::Running
                || status == TaskExecutionStatus::Successful
            {
                1_000
            } else {
                0
            },
            ended: if state == TaskExecutionState::Complete {
                43_000
            } else {
                0
            },
            parents: parents.iter().map(|parent| parent.to_string()).collect(),
        }
    }

    fn run() -> RunView {
        RunView {
            run_id: 12,
            pipeline_id: "simple".into(),
            version: 4,
            state: RunState::Running,
            started: 1_000,
        }
    }

    /// Whether the terminal running the tests gets colors depends on how they're run, so compare text without them.
    fn draw(tasks: &[TaskView], logs: &[(&str, &str)], width: usize, height: usize) -> Vec<String> {
        let logs: HashMap<String, String> = logs
            .iter()
            .map(|(id, line)| (id.to_string(), line.to_string()))
            .collect();

        render(&Frame {
            run: &run(),
            tasks,
            logs: &logs,
            now: 13_000,
            tick: 0,
            width,
            height,
        })
        .iter()
        .map(|line| strip_ansi(line).to_string())
        .collect()
    }

    use TaskExecutionState::{Complete, Running, Waiting};
    use TaskExecutionStatus::{Failed, Skipped, Successful, Unknown};

    /// a → b, a → c, then b and c → d.
    fn diamond(b: (TaskExecutionState, TaskExecutionStatus)) -> Vec<TaskView> {
        let mut tasks = vec![
            task("d", &["b", "c"], Waiting, Unknown),
            task("c", &["a"], Complete, Successful),
            task("b", &["a"], b.0, b.1),
            task("a", &[], Complete, Successful),
        ];
        sort_tasks(&mut tasks);
        tasks
    }

    #[test]
    fn tasks_sort_by_depth_then_id() {
        let ids: Vec<String> = diamond((Running, Unknown))
            .into_iter()
            .map(|task| task.id)
            .collect();
        assert_eq!(ids, vec!["a", "b", "c", "d"]);
    }

    #[test]
    fn running_task_shows_its_log_and_waiting_task_its_unfinished_parents() {
        assert_eq!(
            draw(
                &diamond((Running, Unknown)),
                &[("b", "compiling"), ("c", "old line")],
                80,
                40
            ),
            vec![
                "⠋ Run #12 for simple (v4) · running for 12s",
                "  ✓ a  42s",
                "  ⠋ b  12s",
                "    └ compiling",
                "  ✓ c  42s",
                "  · d  waiting for b",
            ]
        );
    }

    #[test]
    fn log_goes_away_on_success_and_stays_on_failure() {
        let succeeded = draw(&diamond((Complete, Successful)), &[("b", "done")], 80, 40);
        assert!(!succeeded.iter().any(|line| line.contains("done")));

        let mut tasks = diamond((Complete, Failed));
        tasks[1].exit_code = Some(1);
        let failed = draw(&tasks, &[("b", "error: 1 test failed")], 80, 40);
        assert_eq!(failed[2], "  ✗ b  failed (exit 1)");
        assert_eq!(failed[3], "    └ error: 1 test failed");
    }

    #[test]
    fn skipped_task_has_no_time() {
        let tasks = vec![task("a", &[], Complete, Skipped)];
        assert_eq!(draw(&tasks, &[], 80, 40)[1], "  ↷ a  skipped");
    }

    #[test]
    fn lines_are_cut_to_the_width() {
        let lines = draw(
            &diamond((Running, Unknown)),
            &[("b", "a very long line of compiler output")],
            20,
            40,
        );
        assert_eq!(lines[3], "    └ a very long l…");
        assert!(lines.iter().all(|line| line.chars().count() <= 20));
    }

    #[test]
    fn too_tall_keeps_running_and_failed_tasks() {
        let mut tasks = vec![
            task("a", &[], Complete, Successful),
            task("b", &[], Complete, Successful),
            task("c", &[], Running, Unknown),
            task("d", &[], Complete, Failed),
            task("e", &["c"], Waiting, Unknown),
        ];
        sort_tasks(&mut tasks);

        assert_eq!(
            draw(&tasks, &[("c", "working")], 80, 5),
            vec![
                "⠋ Run #12 for simple (v4) · running for 12s",
                "  ⠋ c  12s",
                "    └ working",
                "  ✗ d  failed",
                "  2 finished, 1 waiting",
            ]
        );
    }

    #[rstest]
    #[case::plain("hello\n", Some("hello"))]
    #[case::progress_bar("50%\r75%\r100%\n", Some("100%"))]
    #[case::crlf("hello\r\n", Some("hello"))]
    #[case::color("\x1b[31merror\x1b[0m: oops", Some("error: oops"))]
    #[case::erase_line("\x1b[2Kdownloading", Some("downloading"))]
    #[case::window_title("\x1b]0;my title\x07building", Some("building"))]
    #[case::tabs("a\tb", Some("a    b"))]
    #[case::indented("    at main.rs:3", Some("at main.rs:3"))]
    #[case::blank("   \n", None)]
    #[case::only_escapes("\x1b[0m\n", None)]
    fn clean_log_lines(#[case] raw: &str, #[case] expected: Option<&str>) {
        assert_eq!(clean_log_line(raw).as_deref(), expected);
    }
}
