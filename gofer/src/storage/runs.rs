use crate::storage::{StorageError, map_sqlx_error};
use futures::TryFutureExt;
use sqlx::{FromRow, QueryBuilder, Sqlite, SqliteConnection};

#[derive(Clone, Debug, Default, FromRow)]
pub struct Run {
    pub namespace_id: String,
    pub pipeline_id: String,
    pub pipeline_config_version: i64,
    pub run_id: i64,
    pub created: String,
    pub started: String,
    pub ended: String,
    pub state: String,
    pub status: String,
    pub status_reason: String,
    pub initiator: String,
    pub variables: String,
    pub token_id: Option<String>,
    pub event_id: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct UpdatableFields {
    pub started: Option<String>,
    pub ended: Option<String>,
    pub state: Option<String>,
    pub status: Option<String>,
    pub status_reason: Option<String>,
    pub variables: Option<String>,
    pub event_id: Option<String>,
}

pub async fn insert(conn: &mut SqliteConnection, run: &Run) -> Result<(), StorageError> {
    let sql = "INSERT INTO runs (namespace_id, pipeline_id, pipeline_config_version, run_id, \
        created, started, ended, state, status, status_reason, initiator, variables, token_id, event_id)\
        VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?);";

    let query = sqlx::query(sql)
        .bind(&run.namespace_id)
        .bind(&run.pipeline_id)
        .bind(run.pipeline_config_version)
        .bind(run.run_id)
        .bind(&run.created)
        .bind(&run.started)
        .bind(&run.ended)
        .bind(&run.state)
        .bind(&run.status)
        .bind(&run.status_reason)
        .bind(&run.initiator)
        .bind(&run.variables)
        .bind(&run.token_id)
        .bind(&run.event_id);

    query
        .execute(conn)
        .map_err(|e| map_sqlx_error(e, sql))
        .await?;

    Ok(())
}

/// Sorted by run_id ascending by default.
/// Lists a pipeline's runs. `since` only returns runs created at or after that epoch millisecond; pass 0 for all.
pub async fn list(
    conn: &mut SqliteConnection,
    namespace_id: &str,
    pipeline_id: &str,
    offset: i64,
    limit: i64,
    reverse: bool,
    since: i64,
) -> Result<Vec<Run>, StorageError> {
    // `created` is stored as text, so it's cast before comparing; comparing the strings would only work while every
    // timestamp happens to have the same number of digits.
    let sql = if reverse {
        "SELECT namespace_id, pipeline_id, pipeline_config_version, run_id, created, started, ended, \
    state, status, status_reason, initiator, variables, token_id, event_id FROM \
    runs WHERE namespace_id = ? AND pipeline_id = ? AND CAST(created AS INTEGER) >= ? \
    ORDER BY run_id DESC LIMIT ? OFFSET ?;"
    } else {
        "SELECT namespace_id, pipeline_id, pipeline_config_version, run_id, created, started, ended, \
    state, status, status_reason, initiator, variables, token_id, event_id FROM \
    runs WHERE namespace_id = ? AND pipeline_id = ? AND CAST(created AS INTEGER) >= ? \
    ORDER BY run_id ASC LIMIT ? OFFSET ?;"
    };

    let query = sqlx::query_as::<_, Run>(sql)
        .bind(namespace_id)
        .bind(pipeline_id)
        .bind(since)
        .bind(limit)
        .bind(offset);

    query
        .fetch_all(conn)
        .map_err(|e| map_sqlx_error(e, sql))
        .await
}

/// A pipeline's newest runs, leaving out skipped ones. Retention counts with this, since a skipped run has nothing to
/// clean up and shouldn't push out a run that does.
pub async fn list_newest_unskipped(
    conn: &mut SqliteConnection,
    namespace_id: &str,
    pipeline_id: &str,
    limit: i64,
) -> Result<Vec<Run>, StorageError> {
    let sql = "SELECT namespace_id, pipeline_id, pipeline_config_version, run_id, created, started, ended, \
    state, status, status_reason, initiator, variables, token_id, event_id FROM \
    runs WHERE namespace_id = ? AND pipeline_id = ? AND status != 'skipped' ORDER BY run_id DESC LIMIT ?;";

    let query = sqlx::query_as::<_, Run>(sql)
        .bind(namespace_id)
        .bind(pipeline_id)
        .bind(limit);

    query
        .fetch_all(conn)
        .map_err(|e| map_sqlx_error(e, sql))
        .await
}

/// Runs that were started and haven't finished; these are what need recovering after a restart.
pub async fn list_running(
    conn: &mut SqliteConnection,
    offset: i64,
    limit: i64,
) -> Result<Vec<Run>, StorageError> {
    let sql = "SELECT namespace_id, pipeline_id, pipeline_config_version, run_id, created, started, ended, \
    state, status, status_reason, initiator, variables, token_id, event_id FROM \
    runs WHERE state = 'running' ORDER BY namespace_id, pipeline_id, run_id LIMIT ? OFFSET ?;";

    let query = sqlx::query_as::<_, Run>(sql).bind(limit).bind(offset);

    query
        .fetch_all(conn)
        .map_err(|e| map_sqlx_error(e, sql))
        .await
}

/// A run waiting for a free slot, along with what the dispatcher needs to decide whether it can start.
#[derive(Clone, Debug, Default, FromRow)]
pub struct QueuedRun {
    pub namespace_id: String,
    pub pipeline_id: String,
    pub run_id: i64,

    /// The parallelism limit from the config version the run was created with.
    pub parallelism: i64,

    /// Whether the run's config version cancels older runs to make room instead of waiting for them.
    pub cancel_oldest_runs: bool,

    /// The pipeline's current state, so runs of a pipeline that was disabled while they waited can be dropped.
    pub pipeline_state: String,

    /// When a disabled pipeline becomes active again, in epoch milliseconds. "0" means it stays disabled.
    pub pipeline_disabled_until: String,
}

/// Every pending run across Gofer, oldest first.
pub async fn list_queued(conn: &mut SqliteConnection) -> Result<Vec<QueuedRun>, StorageError> {
    let sql = "SELECT r.namespace_id, r.pipeline_id, r.run_id, c.parallelism, c.cancel_oldest_runs, \
    m.state AS pipeline_state, m.disabled_until AS pipeline_disabled_until \
    FROM runs r \
    JOIN pipeline_configs c ON c.namespace_id = r.namespace_id AND c.pipeline_id = r.pipeline_id \
        AND c.version = r.pipeline_config_version \
    JOIN pipeline_metadata m ON m.namespace_id = r.namespace_id AND m.pipeline_id = r.pipeline_id \
    WHERE r.state = 'pending' \
    ORDER BY CAST(r.created AS INTEGER), r.namespace_id, r.pipeline_id, r.run_id;";

    let query = sqlx::query_as::<_, QueuedRun>(sql);

    query
        .fetch_all(conn)
        .map_err(|e| map_sqlx_error(e, sql))
        .await
}

/// How many runs are waiting in the queue across Gofer.
pub async fn count_queued(conn: &mut SqliteConnection) -> Result<i64, StorageError> {
    let sql = "SELECT COUNT(*) FROM runs WHERE state = 'pending';";

    sqlx::query_scalar::<_, i64>(sql)
        .fetch_one(conn)
        .map_err(|e| map_sqlx_error(e, sql))
        .await
}

#[derive(Clone, Debug, Default, FromRow, PartialEq, Eq, Hash)]
pub struct RunningRun {
    pub namespace_id: String,
    pub pipeline_id: String,
    pub run_id: i64,
}

/// Every running run across Gofer. The dispatcher counts these against the limits, and needs their IDs to find the
/// oldest ones for pipelines that cancel them.
pub async fn list_running_ids(
    conn: &mut SqliteConnection,
) -> Result<Vec<RunningRun>, StorageError> {
    let sql = "SELECT namespace_id, pipeline_id, run_id FROM runs WHERE state = 'running' \
    ORDER BY namespace_id, pipeline_id, run_id;";

    let query = sqlx::query_as::<_, RunningRun>(sql);

    query
        .fetch_all(conn)
        .map_err(|e| map_sqlx_error(e, sql))
        .await
}

/// A finished run whose API token hasn't been deleted yet.
#[derive(Clone, Debug, Default, FromRow)]
pub struct FinishedRunToken {
    pub namespace_id: String,
    pub pipeline_id: String,
    pub run_id: i64,
    pub token_id: String,
}

/// Every run that ended before `ended_before`, in epoch milliseconds, and still has its API token.
pub async fn list_finished_with_tokens(
    conn: &mut SqliteConnection,
    ended_before: u64,
) -> Result<Vec<FinishedRunToken>, StorageError> {
    let sql = "SELECT r.namespace_id, r.pipeline_id, r.run_id, r.token_id FROM runs r \
    JOIN tokens t ON t.id = r.token_id \
    WHERE r.state = 'complete' AND CAST(r.ended AS INTEGER) < ?;";

    let query = sqlx::query_as::<_, FinishedRunToken>(sql).bind(ended_before as i64);

    query
        .fetch_all(conn)
        .map_err(|e| map_sqlx_error(e, sql))
        .await
}

/// Moves a pending run to running. Returns false if the run wasn't pending anymore (it was cancelled while it
/// waited), in which case nothing changes. Doing the check and the write in one statement is what keeps a claim and
/// a cancel from both winning.
pub async fn claim(
    conn: &mut SqliteConnection,
    namespace_id: &str,
    pipeline_id: &str,
    run_id: i64,
    started: &str,
) -> Result<bool, StorageError> {
    let sql = "UPDATE runs SET state = 'running', started = ? \
    WHERE namespace_id = ? AND pipeline_id = ? AND run_id = ? AND state = 'pending';";

    let query = sqlx::query(sql)
        .bind(started)
        .bind(namespace_id)
        .bind(pipeline_id)
        .bind(run_id);

    query
        .execute(conn)
        .map_ok(|result| result.rows_affected() > 0)
        .map_err(|e| map_sqlx_error(e, sql))
        .await
}

/// Finishes a run that never started. Returns false if the run wasn't pending anymore (the dispatcher already
/// started it), in which case nothing changes.
pub async fn complete_pending(
    conn: &mut SqliteConnection,
    namespace_id: &str,
    pipeline_id: &str,
    run_id: i64,
    ended: &str,
    status: &str,
    status_reason: &str,
) -> Result<bool, StorageError> {
    let sql = "UPDATE runs SET state = 'complete', ended = ?, status = ?, status_reason = ? \
    WHERE namespace_id = ? AND pipeline_id = ? AND run_id = ? AND state = 'pending';";

    let query = sqlx::query(sql)
        .bind(ended)
        .bind(status)
        .bind(status_reason)
        .bind(namespace_id)
        .bind(pipeline_id)
        .bind(run_id);

    query
        .execute(conn)
        .map_ok(|result| result.rows_affected() > 0)
        .map_err(|e| map_sqlx_error(e, sql))
        .await
}

pub async fn get(
    conn: &mut SqliteConnection,
    namespace_id: &str,
    pipeline_id: &str,
    run_id: i64,
) -> Result<Run, StorageError> {
    let sql = "SELECT namespace_id, pipeline_id, pipeline_config_version, run_id, created, started, \
    ended, state, status, status_reason, initiator, variables, token_id, event_id FROM runs WHERE \
    namespace_id = ? AND pipeline_id = ? AND run_id = ?;";

    let query = sqlx::query_as::<_, Run>(sql)
        .bind(namespace_id)
        .bind(pipeline_id)
        .bind(run_id);

    query
        .fetch_one(conn)
        .map_err(|e| map_sqlx_error(e, sql))
        .await
}

pub async fn get_latest(
    conn: &mut SqliteConnection,
    namespace_id: &str,
    pipeline_id: &str,
) -> Result<Run, StorageError> {
    let sql = "SELECT namespace_id, pipeline_id, pipeline_config_version, run_id, created, started, \
    ended, state, status, status_reason, initiator, variables, token_id, event_id FROM runs WHERE \
    namespace_id = ? AND pipeline_id = ? Order By run_id DESC;";

    let query = sqlx::query_as::<_, Run>(sql)
        .bind(namespace_id)
        .bind(pipeline_id);

    query
        .fetch_one(conn)
        .map_err(|e| map_sqlx_error(e, sql))
        .await
}

pub async fn update(
    conn: &mut SqliteConnection,
    namespace_id: &str,
    pipeline_id: &str,
    run_id: i64,
    fields: UpdatableFields,
) -> Result<(), StorageError> {
    let mut update_query: QueryBuilder<Sqlite> = QueryBuilder::new(r#"UPDATE runs SET "#);
    let mut updated_fields_total = 0;

    if let Some(value) = &fields.started {
        if updated_fields_total > 0 {
            update_query.push(", ");
        }
        update_query.push("started = ");
        update_query.push_bind(value);
        updated_fields_total += 1;
    }

    if let Some(value) = &fields.ended {
        if updated_fields_total > 0 {
            update_query.push(", ");
        }
        update_query.push("ended = ");
        update_query.push_bind(value);
        updated_fields_total += 1;
    }

    if let Some(value) = &fields.state {
        if updated_fields_total > 0 {
            update_query.push(", ");
        }
        update_query.push("state = ");
        update_query.push_bind(value);
        updated_fields_total += 1;
    }

    if let Some(value) = &fields.status {
        if updated_fields_total > 0 {
            update_query.push(", ");
        }
        update_query.push("status = ");
        update_query.push_bind(value);
        updated_fields_total += 1;
    }

    if let Some(value) = &fields.status_reason {
        if updated_fields_total > 0 {
            update_query.push(", ");
        }
        update_query.push("status_reason = ");
        update_query.push_bind(value);
        updated_fields_total += 1;
    }

    if let Some(value) = &fields.variables {
        if updated_fields_total > 0 {
            update_query.push(", ");
        }
        update_query.push("variables = ");
        update_query.push_bind(value);
        updated_fields_total += 1;
    }

    if let Some(value) = &fields.event_id {
        if updated_fields_total > 0 {
            update_query.push(", ");
        }
        update_query.push("event_id = ");
        update_query.push_bind(value);
        updated_fields_total += 1;
    }

    // If no fields were updated, return an error
    if updated_fields_total == 0 {
        return Err(StorageError::NoFieldsUpdated);
    }

    update_query.push(" WHERE namespace_id = ");
    update_query.push_bind(namespace_id);
    update_query.push(" AND pipeline_id = ");
    update_query.push_bind(pipeline_id);
    update_query.push(" AND run_id = ");
    update_query.push_bind(run_id);
    update_query.push(";");

    let sql = update_query.sql();
    let update_query = update_query.build();

    update_query
        .execute(conn)
        .await
        .map(|_| ())
        .map_err(|e| map_sqlx_error(e, sql))
}

// For the time being there is no need to delete a run and normally a run should not be deleted. But we might make
// an admin route that allows this.
#[allow(dead_code)]
pub async fn delete(
    conn: &mut SqliteConnection,
    namespace_id: &str,
    pipeline_id: &str,
    run_id: i64,
) -> Result<(), StorageError> {
    let sql = "DELETE FROM runs WHERE namespace_id = ? AND pipeline_id = ? AND run_id = ?;";

    let query = sqlx::query(sql)
        .bind(namespace_id)
        .bind(pipeline_id)
        .bind(run_id);

    query
        .execute(conn)
        .map_ok(|_| ())
        .map_err(|e| map_sqlx_error(e, sql))
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::TestHarness;
    use sqlx::{Sqlite, pool::PoolConnection};

    async fn setup() -> Result<(TestHarness, PoolConnection<Sqlite>), Box<dyn std::error::Error>> {
        let harness = TestHarness::new().await;
        let mut conn = harness.write_conn().await.unwrap();

        let namespace = crate::storage::namespaces::Namespace {
            id: "some_id".into(),
            name: "some_pipeline_id".into(),
            description: "some_description".into(),
            created: "some_time".into(),
            modified: "some_time_mod".into(),
        };

        crate::storage::namespaces::insert(&mut conn, &namespace).await?;

        let pipeline_metadata = crate::storage::pipeline_metadata::PipelineMetadata {
            namespace_id: "some_id".into(),
            pipeline_id: "some_pipeline_id".into(),
            state: "some_state".into(),
            disabled_until: "0".into(),
            created: "some_time".into(),
            modified: "some_time_mod".into(),
        };

        crate::storage::pipeline_metadata::insert(&mut conn, &pipeline_metadata).await?;

        let new_pipeline_config = crate::storage::pipeline_configs::PipelineConfig {
            namespace_id: "some_id".to_string(),
            pipeline_id: "some_pipeline_id".to_string(),
            version: 1,
            parallelism: 4,
            cancel_oldest_runs: false,
            allow_runs_from: "[]".into(),
            skip_dates: "[]".into(),
            name: "New Test Pipeline".to_string(),
            description: "A newly inserted test pipeline".to_string(),
            registered: "2023-01-01".to_string(),
            deprecated: "none".to_string(),
            state: "active".to_string(),
        };

        crate::storage::pipeline_configs::insert(&mut conn, &new_pipeline_config)
            .await
            .expect("Failed to insert pipeline_config");

        let run1 = Run {
            namespace_id: "some_id".to_string(),
            pipeline_id: "some_pipeline_id".to_string(),
            pipeline_config_version: 1,
            run_id: 1,
            created: "2021-01-01T00:00:00Z".to_string(),
            started: "2021-01-01T00:00:00Z".to_string(),
            ended: "2021-01-01T01:00:00Z".to_string(),
            state: "running".to_string(),
            status: "Active".to_string(),
            status_reason: "No issues".to_string(),
            initiator: "UserA".to_string(),
            variables: "key=value".to_string(),
            token_id: Some("some_id".into()),
            event_id: Some("some_event_id".into()),
        };

        let run2 = Run {
            namespace_id: "some_id".to_string(),
            pipeline_id: "some_pipeline_id".to_string(),
            pipeline_config_version: 1,
            run_id: 2,
            created: "2021-01-01T00:00:00Z".to_string(),
            started: "2021-01-01T00:00:00Z".to_string(),
            ended: "2021-01-01T01:00:00Z".to_string(),
            state: "running".to_string(),
            status: "Active".to_string(),
            status_reason: "No issues".to_string(),
            initiator: "UserA".to_string(),
            variables: "key=value".to_string(),
            token_id: Some("some_id".into()),
            event_id: Some("some_event_id".into()),
        };

        let run3 = Run {
            namespace_id: "some_id".to_string(),
            pipeline_id: "some_pipeline_id".to_string(),
            pipeline_config_version: 1,
            run_id: 3,
            created: "2021-01-01T00:00:00Z".to_string(),
            started: "2021-01-01T00:00:00Z".to_string(),
            ended: "2021-01-01T01:00:00Z".to_string(),
            state: "complete".to_string(),
            status: "Active".to_string(),
            status_reason: "No issues".to_string(),
            initiator: "UserA".to_string(),
            variables: "key=value".to_string(),
            token_id: Some("some_id".into()),
            event_id: Some("some_event_id".into()),
        };

        insert(&mut conn, &run1).await?;
        insert(&mut conn, &run2).await?;
        insert(&mut conn, &run3).await?;

        Ok((harness, conn))
    }

    #[tokio::test]
    async fn test_list_runs() {
        let (_harness, mut conn) = setup().await.expect("Failed to set up DB");

        // Test fetching with sorting by run_id ascending
        let runs_asc = list(&mut conn, "some_id", "some_pipeline_id", 0, 10, false, 0)
            .await
            .expect("Failed to list runs in ascending order");

        assert_eq!(runs_asc.len(), 3, "Should return all runs");
        assert_eq!(runs_asc[0].run_id, 1, "First run should have run_id 1");
        assert_eq!(runs_asc[1].run_id, 2, "Second run should have run_id 2");
        assert_eq!(runs_asc[2].run_id, 3, "Third run should have run_id 3");

        // Test fetching with sorting by run_id descending
        let runs_desc = list(&mut conn, "some_id", "some_pipeline_id", 0, 10, true, 0)
            .await
            .expect("Failed to list runs in descending order");

        assert_eq!(runs_desc.len(), 3, "Should return all runs");
        assert_eq!(runs_desc[0].run_id, 3, "First run should have run_id 3");
        assert_eq!(runs_desc[1].run_id, 2, "Second run should have run_id 2");
        assert_eq!(runs_desc[2].run_id, 1, "Third run should have run_id 1");

        // Test limit and offset
        let limited_runs = list(&mut conn, "some_id", "some_pipeline_id", 1, 1, false, 0)
            .await
            .expect("Failed to list runs with limit and offset");

        assert_eq!(limited_runs.len(), 1, "Should return one run due to limit");
        assert_eq!(
            limited_runs[0].run_id, 2,
            "Should return the second run due to offset"
        );
    }

    #[tokio::test]
    async fn test_list_runs_since() {
        let (_harness, mut conn) = setup().await.expect("Failed to set up DB");

        // Real runs store epoch milliseconds. Mixing digit counts makes sure the filter compares numbers, not text.
        for (run_id, created) in [(4, "1000"), (5, "9000000000000")] {
            let run = Run {
                namespace_id: "some_id".to_string(),
                pipeline_id: "some_pipeline_id".to_string(),
                pipeline_config_version: 1,
                run_id,
                created: created.to_string(),
                started: "0".to_string(),
                ended: "0".to_string(),
                state: "complete".to_string(),
                status: "successful".to_string(),
                status_reason: "".to_string(),
                initiator: "UserA".to_string(),
                variables: "".to_string(),
                token_id: None,
                event_id: None,
            };
            insert(&mut conn, &run).await.expect("Failed to insert run");
        }

        let runs = list(&mut conn, "some_id", "some_pipeline_id", 0, 10, false, 5000)
            .await
            .expect("Failed to list runs since a time");

        assert_eq!(
            runs.len(),
            1,
            "Should only return runs created at or after 'since'"
        );
        assert_eq!(runs[0].run_id, 5);
    }

    async fn insert_pending(conn: &mut SqliteConnection, run_id: i64, created: &str) {
        let run = Run {
            namespace_id: "some_id".to_string(),
            pipeline_id: "some_pipeline_id".to_string(),
            pipeline_config_version: 1,
            run_id,
            created: created.to_string(),
            started: "0".to_string(),
            ended: "0".to_string(),
            state: "pending".to_string(),
            status: "unknown".to_string(),
            status_reason: "".to_string(),
            initiator: "UserA".to_string(),
            variables: "".to_string(),
            token_id: None,
            event_id: None,
        };
        insert(conn, &run).await.expect("Failed to insert run");
    }

    #[tokio::test]
    async fn test_list_running_runs() {
        let (_harness, mut conn) = setup().await.expect("Failed to set up DB");
        insert_pending(&mut conn, 4, "1000").await;

        let runs = list_running(&mut conn, 0, 10)
            .await
            .expect("Failed to list running runs");

        assert_eq!(runs.len(), 2, "Should only return running runs");
        assert_eq!(runs[0].run_id, 1, "First run should have run_id 1");
        assert_eq!(runs[1].run_id, 2, "Second run should have run_id 2");
    }

    #[tokio::test]
    async fn test_list_newest_unskipped_runs() {
        let (_harness, mut conn) = setup().await.expect("Failed to set up DB");
        insert_pending(&mut conn, 4, "1000").await;
        insert_pending(&mut conn, 5, "1001").await;
        insert_pending(&mut conn, 6, "1002").await;

        complete_pending(
            &mut conn,
            "some_id",
            "some_pipeline_id",
            5,
            "2000",
            "skipped",
            "some_reason",
        )
        .await
        .expect("Failed to complete pending run");

        let runs = list_newest_unskipped(&mut conn, "some_id", "some_pipeline_id", 3)
            .await
            .expect("Failed to list runs");

        let ids: Vec<i64> = runs.iter().map(|run| run.run_id).collect();
        assert_eq!(ids, vec![6, 4, 3]);
    }

    #[tokio::test]
    async fn test_list_queued_runs() {
        let (_harness, mut conn) = setup().await.expect("Failed to set up DB");

        // Inserted out of order with mixed digit counts, so this checks the order is by numeric creation time.
        insert_pending(&mut conn, 4, "9000000000000").await;
        insert_pending(&mut conn, 5, "1000").await;

        let queued = list_queued(&mut conn)
            .await
            .expect("Failed to list queued runs");

        assert_eq!(queued.len(), 2, "Should only return pending runs");
        assert_eq!(queued[0].run_id, 5, "Oldest run should come first");
        assert_eq!(queued[1].run_id, 4);
        assert_eq!(
            queued[0].parallelism, 4,
            "Should carry the config's parallelism"
        );
        assert_eq!(queued[0].pipeline_state, "some_state");
        assert_eq!(queued[0].pipeline_disabled_until, "0");
    }

    #[tokio::test]
    async fn test_count_queued_runs() {
        let (_harness, mut conn) = setup().await.expect("Failed to set up DB");
        insert_pending(&mut conn, 4, "1000").await;
        insert_pending(&mut conn, 5, "1001").await;

        let queued = count_queued(&mut conn)
            .await
            .expect("Failed to count queued runs");

        assert_eq!(queued, 2, "Should only count pending runs");
    }

    #[tokio::test]
    async fn test_list_running_run_ids() {
        let (_harness, mut conn) = setup().await.expect("Failed to set up DB");
        insert_pending(&mut conn, 4, "1000").await;

        let running = list_running_ids(&mut conn)
            .await
            .expect("Failed to list running runs");

        let ids: Vec<i64> = running.iter().map(|run| run.run_id).collect();
        assert_eq!(ids, vec![1, 2], "Should only return running runs");
        assert_eq!(running[0].pipeline_id, "some_pipeline_id");
    }

    #[tokio::test]
    async fn test_claim_run() {
        let (_harness, mut conn) = setup().await.expect("Failed to set up DB");
        insert_pending(&mut conn, 4, "1000").await;

        let claimed = claim(&mut conn, "some_id", "some_pipeline_id", 4, "2000")
            .await
            .expect("Failed to claim run");
        assert!(claimed, "A pending run should be claimed");

        let run = get(&mut conn, "some_id", "some_pipeline_id", 4)
            .await
            .expect("Failed to get run");
        assert_eq!(run.state, "running");
        assert_eq!(run.started, "2000");

        let claimed_again = claim(&mut conn, "some_id", "some_pipeline_id", 4, "3000")
            .await
            .expect("Failed to claim run");
        assert!(!claimed_again, "A run that isn't pending can't be claimed");
    }

    #[tokio::test]
    async fn test_complete_pending_run() {
        let (_harness, mut conn) = setup().await.expect("Failed to set up DB");
        insert_pending(&mut conn, 4, "1000").await;

        let completed = complete_pending(
            &mut conn,
            "some_id",
            "some_pipeline_id",
            4,
            "2000",
            "cancelled",
            "some_reason",
        )
        .await
        .expect("Failed to complete pending run");
        assert!(completed, "A pending run should be completed");

        let run = get(&mut conn, "some_id", "some_pipeline_id", 4)
            .await
            .expect("Failed to get run");
        assert_eq!(run.state, "complete");
        assert_eq!(run.status, "cancelled");
        assert_eq!(run.ended, "2000");

        // Run 1 is running, so it's left alone.
        let completed_running = complete_pending(
            &mut conn,
            "some_id",
            "some_pipeline_id",
            1,
            "2000",
            "cancelled",
            "some_reason",
        )
        .await
        .expect("Failed to complete pending run");
        assert!(!completed_running, "A running run isn't completed");
    }

    #[tokio::test]
    async fn test_get_latest_run() {
        let (_harness, mut conn) = setup().await.expect("Failed to set up DB");

        // Test fetching with sorting by run_id ascending
        let run = get_latest(&mut conn, "some_id", "some_pipeline_id")
            .await
            .expect("Failed to get last run");

        assert_eq!(run.run_id, 3, "latest run should be 3");
    }

    #[tokio::test]
    async fn test_get_run() {
        let (_harness, mut conn) = setup().await.expect("Failed to set up DB");

        let run = get(&mut conn, "some_id", "some_pipeline_id", 1)
            .await
            .expect("Failed to get run");

        assert_eq!(run.pipeline_id, "some_pipeline_id");
        assert_eq!(run.state, "running");
    }

    #[tokio::test]
    async fn test_update_run() {
        let (_harness, mut conn) = setup().await.expect("Failed to set up DB");

        let fields_to_update = UpdatableFields {
            started: Some("2021-01-01T01:00:00Z".to_string()),
            ended: Some("2021-01-01T02:00:00Z".to_string()),
            state: Some("Failed".to_string()),
            status: Some("Error".to_string()),
            status_reason: Some("Encountered an error".to_string()),
            variables: Some("key1=value1,key2=value2".to_string()),
            event_id: None,
        };

        update(
            &mut conn,
            "some_id",
            "some_pipeline_id",
            1,
            fields_to_update,
        )
        .await
        .expect("Failed to update run");

        let updated_run = get(&mut conn, "some_id", "some_pipeline_id", 1)
            .await
            .expect("Failed to retrieve updated run");

        assert_eq!(updated_run.state, "Failed");
        assert_eq!(updated_run.status, "Error");
    }

    #[tokio::test]
    async fn test_list_finished_with_tokens() {
        let (_harness, mut conn) = setup().await.expect("Failed to set up DB");

        // Only run 3 is complete. Its `ended` reads as 2021 once it's cast to a number.
        assert!(
            list_finished_with_tokens(&mut conn, 10_000)
                .await
                .unwrap()
                .is_empty(),
            "the runs' token doesn't exist yet"
        );

        crate::storage::tokens::insert(
            &mut conn,
            &crate::storage::tokens::Token {
                id: "some_id".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let finished = list_finished_with_tokens(&mut conn, 10_000).await.unwrap();
        assert_eq!(finished.len(), 1);
        assert_eq!(finished[0].run_id, 3);
        assert_eq!(finished[0].token_id, "some_id");

        // It ended too recently.
        assert!(
            list_finished_with_tokens(&mut conn, 2000)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn test_delete_run() {
        let (_harness, mut conn) = setup().await.expect("Failed to set up DB");

        delete(&mut conn, "some_id", "some_pipeline_id", 1)
            .await
            .expect("Failed to delete run");

        assert!(
            get(&mut conn, "some_id", "some_pipeline_id", 1)
                .await
                .is_err(),
            "Run was not deleted"
        );
    }
}
