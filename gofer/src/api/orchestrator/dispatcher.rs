use super::RunShepherd;
use crate::{
    api::{ApiState, epoch_milli, event_utils, pipelines, runs},
    storage,
};

use anyhow::{Context, Result};
use sqlx::SqliteConnection;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::str::FromStr;
use std::sync::{Arc, atomic};
use tracing::error;

/// The most runs a pipeline can have going at once: its own `parallelism`, capped by the server's per-pipeline limit.
/// 0 means unlimited, both for the inputs and the result.
fn pipeline_run_limit(pipeline_parallelism: u64, server_pipeline_limit: u64) -> u64 {
    match (pipeline_parallelism, server_pipeline_limit) {
        (0, server) => server,
        (pipeline, 0) => pipeline,
        (pipeline, server) => pipeline.min(server),
    }
}

/// Picks which queued runs can start right now. `queued` must be oldest first; runs are taken in that order, so the
/// queue is first come first served across all of Gofer. A pipeline that's at its limit is skipped instead of holding
/// up runs of other pipelines behind it. `global_limit` of 0 means unlimited.
fn select_runs_to_start(
    queued: &[storage::runs::QueuedRun],
    running: &HashMap<(String, String), u64>,
    server_pipeline_limit: u64,
    global_limit: u64,
) -> Vec<storage::runs::QueuedRun> {
    let mut running = running.clone();
    let mut total_running: u64 = running.values().sum();
    let mut selected = vec![];

    for run in queued {
        if global_limit != 0 && total_running >= global_limit {
            break;
        }

        let limit = pipeline_run_limit(
            run.parallelism.try_into().unwrap_or_default(),
            server_pipeline_limit,
        );

        let pipeline_running = running
            .entry((run.namespace_id.clone(), run.pipeline_id.clone()))
            .or_default();

        if limit != 0 && *pipeline_running >= limit {
            continue;
        }

        *pipeline_running += 1;
        total_running += 1;
        selected.push(run.clone());
    }

    selected
}

/// A run being cancelled to make room for newer runs of its pipeline; see [`select_runs_to_cancel`].
#[derive(Debug, Clone, PartialEq, Eq)]
struct RunToCancel {
    namespace_id: String,
    pipeline_id: String,
    run_id: i64,

    /// A queued run has nothing to stop, so it's finished right away instead.
    queued: bool,

    /// The pipeline's newest run, which this one is making room for. Only used to explain the cancellation.
    newest_run_id: i64,
}

/// Picks the runs to cancel in pipelines that set `cancel_oldest_runs`. Those pipelines keep only their newest runs,
/// as many as their limit allows, counting running and queued runs alike. Everything older is cancelled, queued runs
/// included, since starting a run only to cancel it on the next pass would be wasted work.
///
/// For example, with a limit of 1, run 1 running, and runs 2 and 3 queued: runs 1 and 2 are cancelled, and run 3
/// starts once run 1 has stopped. Run 1 keeps its slot while it stops, so its tasks never overlap with run 3's.
///
/// The newest queued run's config decides, so turning the setting on or off applies from the next run on.
fn select_runs_to_cancel(
    queued: &[storage::runs::QueuedRun],
    running: &[storage::runs::RunningRun],
    server_pipeline_limit: u64,
) -> Vec<RunToCancel> {
    // A BTreeMap keeps the result in a stable order.
    let mut newest: BTreeMap<(&str, &str), &storage::runs::QueuedRun> = BTreeMap::new();
    for run in queued {
        let entry = newest
            .entry((&run.namespace_id, &run.pipeline_id))
            .or_insert(run);

        if run.run_id > entry.run_id {
            *entry = run;
        }
    }

    let mut to_cancel = vec![];

    for ((namespace_id, pipeline_id), newest_run) in newest {
        if !newest_run.cancel_oldest_runs {
            continue;
        }

        let limit = pipeline_run_limit(
            newest_run.parallelism.try_into().unwrap_or_default(),
            server_pipeline_limit,
        );

        if limit == 0 {
            continue;
        }

        let mut runs: Vec<(i64, bool)> = running
            .iter()
            .filter(|run| run.namespace_id == namespace_id && run.pipeline_id == pipeline_id)
            .map(|run| (run.run_id, false))
            .chain(
                queued
                    .iter()
                    .filter(|run| {
                        run.namespace_id == namespace_id && run.pipeline_id == pipeline_id
                    })
                    .map(|run| (run.run_id, true)),
            )
            .collect();

        runs.sort_unstable_by_key(|(run_id, _)| std::cmp::Reverse(*run_id));

        let keep = usize::try_from(limit).unwrap_or(usize::MAX);

        to_cancel.extend(
            runs.into_iter()
                .skip(keep)
                .map(|(run_id, queued)| RunToCancel {
                    namespace_id: namespace_id.into(),
                    pipeline_id: pipeline_id.into(),
                    run_id,
                    queued,
                    newest_run_id: newest_run.run_id,
                }),
        );
    }

    to_cancel
}

/// Finishes a run that never started, as long as it's still pending. Returns false if the dispatcher started it in the
/// meantime, in which case it has to be cancelled like any other running run.
pub async fn complete_queued_run(
    api_state: &ApiState,
    conn: &mut SqliteConnection,
    namespace_id: &str,
    pipeline_id: &str,
    run_id: u64,
    status: runs::Status,
    reason: runs::StatusReason,
) -> Result<bool> {
    let reason = serde_json::to_string(&reason).context("Could not serialize run status reason")?;

    let completed = storage::runs::complete_pending(
        conn,
        namespace_id,
        pipeline_id,
        run_id.try_into()?,
        &epoch_milli().to_string(),
        &status.to_string(),
        &reason,
    )
    .await
    .context("Could not update run in database")?;

    if completed {
        api_state
            .orchestrator
            .forget_run_secrets(namespace_id, pipeline_id, run_id);

        api_state
            .event_bus
            .clone()
            .publish(event_utils::Kind::CompletedRun {
                namespace_id: namespace_id.into(),
                pipeline_id: pipeline_id.into(),
                run_id,
                status,
            });
    }

    Ok(completed)
}

/// Starts every queued run that has a free slot, first cancelling older runs of pipelines that set
/// `cancel_oldest_runs`. Only the dispatcher calls this, one call at a time.
///
/// `cancelling` holds the running runs it has already asked to stop. A stopping run still counts as running until its
/// tasks are done, which can take until the stop timeout, and every pass in between would pick it again. The set keeps
/// it from being asked over and over. It's only in memory, so after a restart a run that was stopping might be asked
/// once more, which does no harm.
pub(super) async fn dispatch_queued_runs(
    api_state: &Arc<ApiState>,
    cancelling: &mut HashSet<storage::runs::RunningRun>,
) -> Result<()> {
    let mut conn = api_state
        .storage
        .write_conn()
        .await
        .context("Could not open connection to database")?;

    // Draining Gofer holds queued runs too, so it can quiet down before maintenance.
    //
    // This is checked only once we hold the write connection, and draining sets the flag while holding it too. Say
    // we checked first instead: the dispatcher sees the flag off and waits for the connection, an admin drains Gofer
    // meanwhile, and `gofer service drain` sees no running runs and says it's safe to stop. Then the dispatcher gets
    // the connection and starts a run anyway. With the check here, either this pass finished before the drain was
    // saved, so any run it started shows up as running, or it sees the flag on and starts nothing.
    if api_state
        .ignore_pipeline_run_events
        .load(atomic::Ordering::SeqCst)
    {
        return Ok(());
    }

    let queued = storage::runs::list_queued(&mut conn)
        .await
        .context("Could not list queued runs")?;

    if queued.is_empty() {
        return Ok(());
    }

    let running_runs = storage::runs::list_running_ids(&mut conn)
        .await
        .context("Could not list running runs")?;

    // Runs that have finished stopping don't need remembering anymore.
    let still_running: HashSet<&storage::runs::RunningRun> = running_runs.iter().collect();
    cancelling.retain(|run| still_running.contains(run));

    let mut running: HashMap<(String, String), u64> = HashMap::new();
    for run in &running_runs {
        *running
            .entry((run.namespace_id.clone(), run.pipeline_id.clone()))
            .or_default() += 1;
    }

    // A run waiting on a pipeline that has since been disabled would never start, so it's cancelled instead.
    let now = epoch_milli();
    let mut startable = vec![];

    for run in queued {
        let (pipeline_state, _) = pipelines::state_in_effect(
            pipelines::PipelineState::from_str(&run.pipeline_state).unwrap_or_default(),
            run.pipeline_disabled_until.parse().unwrap_or_default(),
            now,
        );

        if pipeline_state == pipelines::PipelineState::Active {
            startable.push(run);
            continue;
        }

        complete_queued_run(
            api_state,
            &mut conn,
            &run.namespace_id,
            &run.pipeline_id,
            run.run_id.try_into()?,
            runs::Status::Cancelled,
            runs::StatusReason {
                reason: runs::StatusReasonType::AdminCancelled,
                description: "Pipeline was disabled before the run started".into(),
            },
        )
        .await?;
    }

    let to_cancel = select_runs_to_cancel(
        &startable,
        &running_runs,
        api_state.config.api.pipeline_run_concurrency_limit,
    );

    for run in to_cancel {
        let reason = runs::StatusReason {
            reason: runs::StatusReasonType::AdminCancelled,
            description: format!(
                "Cancelled due to the pipeline's cancel_oldest_runs setting; replaced by run {}",
                run.newest_run_id
            ),
        };

        if run.queued {
            complete_queued_run(
                api_state,
                &mut conn,
                &run.namespace_id,
                &run.pipeline_id,
                run.run_id.try_into()?,
                runs::Status::Cancelled,
                reason,
            )
            .await?;

            startable.retain(|queued| {
                (&queued.namespace_id, &queued.pipeline_id, queued.run_id)
                    != (&run.namespace_id, &run.pipeline_id, run.run_id)
            });

            continue;
        }

        let running_run = storage::runs::RunningRun {
            namespace_id: run.namespace_id,
            pipeline_id: run.pipeline_id,
            run_id: run.run_id,
        };

        if cancelling.contains(&running_run) {
            continue;
        }

        api_state
            .event_bus
            .clone()
            .publish(event_utils::Kind::StartedRunCancellation {
                namespace_id: running_run.namespace_id.clone(),
                pipeline_id: running_run.pipeline_id.clone(),
                run_id: running_run.run_id.try_into()?,
                reason,
            });

        cancelling.insert(running_run);
    }

    // Runs being cancelled still count as running here, so the runs they're making room for wait until they've
    // stopped. Finishing wakes the dispatcher, which starts them then.
    let selected = select_runs_to_start(
        &startable,
        &running,
        api_state.config.api.pipeline_run_concurrency_limit,
        api_state.config.api.global_run_concurrency_limit,
    );

    for queued_run in selected {
        let run_id: u64 = queued_run.run_id.try_into()?;

        let stored_run = storage::runs::get(
            &mut conn,
            &queued_run.namespace_id,
            &queued_run.pipeline_id,
            queued_run.run_id,
        )
        .await
        .context("Could not get queued run from database")?;

        let run: runs::Run = stored_run.try_into()?;

        // A run whose pipeline can't be loaded would fail the same way every time, so it's failed instead of being
        // left in the queue.
        let mut shepherd = match RunShepherd::load(api_state.clone(), &mut conn, run).await {
            Ok(shepherd) => shepherd,
            Err(e) => {
                error!(namespace_id = queued_run.namespace_id, pipeline_id = queued_run.pipeline_id,
                    run_id, error = %e, "Could not load queued run");

                complete_queued_run(
                    api_state,
                    &mut conn,
                    &queued_run.namespace_id,
                    &queued_run.pipeline_id,
                    run_id,
                    runs::Status::Failed,
                    runs::StatusReason {
                        reason: runs::StatusReasonType::FailedPrecondition,
                        description: format!("Could not load the run's pipeline; {e}"),
                    },
                )
                .await?;

                continue;
            }
        };

        let started = epoch_milli();

        let claimed = storage::runs::claim(
            &mut conn,
            &queued_run.namespace_id,
            &queued_run.pipeline_id,
            queued_run.run_id,
            &started.to_string(),
        )
        .await
        .context("Could not claim queued run")?;

        // It was cancelled while it waited.
        if !claimed {
            continue;
        }

        shepherd.run.state = runs::State::Running;
        shepherd.run.started = started;

        tokio::spawn(shepherd.start_run());
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queued(pipeline_id: &str, run_id: i64, parallelism: i64) -> storage::runs::QueuedRun {
        storage::runs::QueuedRun {
            namespace_id: "default".into(),
            pipeline_id: pipeline_id.into(),
            run_id,
            parallelism,
            cancel_oldest_runs: false,
            pipeline_state: "active".into(),
            pipeline_disabled_until: "0".into(),
        }
    }

    fn queued_cancelling_oldest(
        pipeline_id: &str,
        run_id: i64,
        parallelism: i64,
    ) -> storage::runs::QueuedRun {
        storage::runs::QueuedRun {
            cancel_oldest_runs: true,
            ..queued(pipeline_id, run_id, parallelism)
        }
    }

    fn running(pipeline_id: &str, run_id: i64) -> storage::runs::RunningRun {
        storage::runs::RunningRun {
            namespace_id: "default".into(),
            pipeline_id: pipeline_id.into(),
            run_id,
        }
    }

    fn cancelled_ids(to_cancel: &[RunToCancel]) -> Vec<(String, i64, bool)> {
        to_cancel
            .iter()
            .map(|run| (run.pipeline_id.clone(), run.run_id, run.queued))
            .collect()
    }

    #[test]
    fn cancel_oldest_cancels_running_run_for_new_one() {
        let queue = [queued_cancelling_oldest("a", 2, 1)];

        let to_cancel = select_runs_to_cancel(&queue, &[running("a", 1)], 0);

        assert_eq!(cancelled_ids(&to_cancel), vec![("a".to_string(), 1, false)]);
        assert_eq!(to_cancel[0].newest_run_id, 2);
    }

    #[test]
    fn cancel_oldest_keeps_only_newest_runs_including_queued() {
        let queue = [
            queued_cancelling_oldest("a", 3, 2),
            queued_cancelling_oldest("a", 4, 2),
            queued_cancelling_oldest("a", 5, 2),
        ];

        let to_cancel = select_runs_to_cancel(&queue, &[running("a", 1), running("a", 2)], 0);

        assert_eq!(
            cancelled_ids(&to_cancel),
            vec![
                ("a".to_string(), 3, true),
                ("a".to_string(), 2, false),
                ("a".to_string(), 1, false),
            ]
        );
    }

    #[test]
    fn cancel_oldest_does_nothing_under_the_limit() {
        let queue = [queued_cancelling_oldest("a", 2, 2)];

        let to_cancel = select_runs_to_cancel(&queue, &[running("a", 1)], 0);

        assert!(to_cancel.is_empty());
    }

    #[test]
    fn cancel_oldest_leaves_pipelines_without_it_alone() {
        let queue = [queued("a", 2, 1), queued_cancelling_oldest("b", 2, 1)];

        let to_cancel = select_runs_to_cancel(&queue, &[running("a", 1), running("b", 1)], 0);

        assert_eq!(cancelled_ids(&to_cancel), vec![("b".to_string(), 1, false)]);
    }

    #[test]
    fn cancel_oldest_follows_the_newest_runs_config() {
        // Run 2 was made before the setting was turned on, run 3 after; run 3's config is the one that counts.
        let queue = [queued("a", 2, 1), queued_cancelling_oldest("a", 3, 1)];

        let to_cancel = select_runs_to_cancel(&queue, &[running("a", 1)], 0);

        assert_eq!(
            cancelled_ids(&to_cancel),
            vec![("a".to_string(), 2, true), ("a".to_string(), 1, false)]
        );
    }

    #[test]
    fn cancel_oldest_caps_pipeline_limit_at_server_limit() {
        let queue = [queued_cancelling_oldest("a", 2, 5)];

        let to_cancel = select_runs_to_cancel(&queue, &[running("a", 1)], 1);

        assert_eq!(cancelled_ids(&to_cancel), vec![("a".to_string(), 1, false)]);
    }

    fn selected_ids(selected: &[storage::runs::QueuedRun]) -> Vec<(String, i64)> {
        selected
            .iter()
            .map(|run| (run.pipeline_id.clone(), run.run_id))
            .collect()
    }

    #[test]
    fn pipeline_run_limit_combines_pipeline_and_server_limits() {
        assert_eq!(pipeline_run_limit(0, 200), 200);
        assert_eq!(pipeline_run_limit(3, 0), 3);
        assert_eq!(pipeline_run_limit(3, 200), 3);
        assert_eq!(pipeline_run_limit(500, 200), 200);
        assert_eq!(pipeline_run_limit(0, 0), 0);
    }

    #[test]
    fn select_runs_takes_queue_in_order() {
        let queue = [queued("a", 1, 0), queued("b", 1, 0), queued("a", 2, 0)];

        let selected = select_runs_to_start(&queue, &HashMap::new(), 0, 2);

        assert_eq!(
            selected_ids(&selected),
            vec![("a".to_string(), 1), ("b".to_string(), 1)]
        );
    }

    #[test]
    fn select_runs_skips_pipeline_at_its_limit_without_blocking_others() {
        let queue = [queued("a", 2, 1), queued("a", 3, 1), queued("b", 1, 1)];
        let running = HashMap::from([(("default".to_string(), "a".to_string()), 1)]);

        let selected = select_runs_to_start(&queue, &running, 0, 0);

        assert_eq!(selected_ids(&selected), vec![("b".to_string(), 1)]);
    }

    #[test]
    fn select_runs_fills_free_slots_of_one_pipeline() {
        let queue = [queued("a", 1, 2), queued("a", 2, 2), queued("a", 3, 2)];

        let selected = select_runs_to_start(&queue, &HashMap::new(), 0, 0);

        assert_eq!(
            selected_ids(&selected),
            vec![("a".to_string(), 1), ("a".to_string(), 2)]
        );
    }

    #[test]
    fn select_runs_counts_running_runs_against_the_global_limit() {
        let queue = [queued("a", 1, 0), queued("b", 1, 0)];
        let running = HashMap::from([(("default".to_string(), "c".to_string()), 2)]);

        let selected = select_runs_to_start(&queue, &running, 0, 3);

        assert_eq!(selected_ids(&selected), vec![("a".to_string(), 1)]);
    }

    #[test]
    fn select_runs_uses_server_limit_when_pipeline_has_none() {
        let queue = [queued("a", 1, 0), queued("a", 2, 0)];

        let selected = select_runs_to_start(&queue, &HashMap::new(), 1, 0);

        assert_eq!(selected_ids(&selected), vec![("a".to_string(), 1)]);
    }

    #[test]
    fn select_runs_caps_pipeline_limit_at_server_limit() {
        let queue = [queued("a", 1, 5), queued("a", 2, 5)];

        let selected = select_runs_to_start(&queue, &HashMap::new(), 1, 0);

        assert_eq!(selected_ids(&selected), vec![("a".to_string(), 1)]);
    }
}
