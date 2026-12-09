use crate::storage::{StorageError, map_sqlx_error};
use futures::TryFutureExt;
use sqlx::{FromRow, QueryBuilder, Sqlite, SqliteConnection};

#[derive(Clone, Debug, Default, FromRow)]
pub struct System {
    pub bootstrap_token_created: bool,
    pub ignore_pipeline_run_events: bool,
}

pub async fn get_system_parameters(conn: &mut SqliteConnection) -> Result<System, StorageError> {
    let sql =
        "SELECT bootstrap_token_created, ignore_pipeline_run_events FROM system; WHERE id = 1";

    let query = sqlx::query_as::<_, System>(sql);

    query
        .fetch_one(conn)
        .map_err(|e| map_sqlx_error(e, sql))
        .await
}

/// Counts across Gofer for operators to keep an eye on.
#[derive(Clone, Debug, Default, FromRow)]
pub struct Counts {
    pub namespaces: i64,
    pub pipelines: i64,
    pub disabled_pipelines: i64,
    pub runs: i64,
    pub running_runs: i64,
    pub queued_runs: i64,
    pub successful_runs_since: i64,
    pub failed_runs_since: i64,
    pub cancelled_runs_since: i64,
    pub user_tokens: i64,

    /// Bytes of image blobs on disk. Pipelines and extensions share blob files, so each digest counts once.
    pub image_bytes: i64,
}

/// `now` decides which pipelines are still disabled and which tokens have expired, and the `*_runs_since` counts are
/// of runs that finished at or after `since`. Both are epoch milliseconds.
pub async fn get_counts(
    conn: &mut SqliteConnection,
    now: u64,
    since: u64,
) -> Result<Counts, StorageError> {
    // Runs are kept forever, so that table is the big one; every runs count comes out of a single pass over it.
    // Timestamps are stored as text and cast before comparing, since comparing the strings only works while they
    // have the same number of digits.
    let sql = "SELECT \
        COUNT(*) AS runs, \
        COALESCE(SUM(state = 'running'), 0) AS running_runs, \
        COALESCE(SUM(state = 'pending'), 0) AS queued_runs, \
        COALESCE(SUM(state = 'complete' AND status = 'successful' AND CAST(ended AS INTEGER) >= ?2), 0) \
            AS successful_runs_since, \
        COALESCE(SUM(state = 'complete' AND status = 'failed' AND CAST(ended AS INTEGER) >= ?2), 0) \
            AS failed_runs_since, \
        COALESCE(SUM(state = 'complete' AND status = 'cancelled' AND CAST(ended AS INTEGER) >= ?2), 0) \
            AS cancelled_runs_since, \
        (SELECT COUNT(*) FROM namespaces) AS namespaces, \
        (SELECT COUNT(*) FROM pipeline_metadata) AS pipelines, \
        (SELECT COUNT(*) FROM pipeline_metadata WHERE state = 'disabled' \
            AND (disabled_until = '0' OR CAST(disabled_until AS INTEGER) > ?1)) AS disabled_pipelines, \
        (SELECT COUNT(*) FROM tokens WHERE kind = 'user' AND disabled = 0 \
            AND (expires = '0' OR CAST(expires AS INTEGER) > ?1)) AS user_tokens, \
        (SELECT COALESCE(SUM(size), 0) FROM \
            (SELECT digest, size FROM image_blobs UNION SELECT digest, size FROM extension_image_blobs)) \
            AS image_bytes \
        FROM runs;";

    let query = sqlx::query_as::<_, Counts>(sql)
        .bind(now as i64)
        .bind(since as i64);

    query
        .fetch_one(conn)
        .map_err(|e| map_sqlx_error(e, sql))
        .await
}

pub async fn update_system_parameters(
    conn: &mut SqliteConnection,
    bootstrap_token_created: Option<bool>,
    ignore_pipeline_run_events: Option<bool>,
) -> Result<(), StorageError> {
    let mut update_query: QueryBuilder<Sqlite> = QueryBuilder::new(r#"UPDATE system SET "#);
    let mut updated_fields_total = 0;

    if let Some(value) = &bootstrap_token_created {
        if updated_fields_total > 0 {
            update_query.push(", ");
        }
        update_query.push("bootstrap_token_created = ");
        update_query.push_bind(value);
        updated_fields_total += 1;
    }

    if let Some(value) = &ignore_pipeline_run_events {
        if updated_fields_total > 0 {
            update_query.push(", ");
        }
        update_query.push("ignore_pipeline_run_events = ");
        update_query.push_bind(value);
        updated_fields_total += 1;
    }

    // If no fields were updated, return an error
    if updated_fields_total == 0 {
        return Err(StorageError::NoFieldsUpdated);
    }

    update_query.push(" WHERE id = 1;");

    let sql = update_query.sql();
    let update_query = update_query.build();

    update_query
        .execute(conn)
        .await
        .map(|_| ())
        .map_err(|e| map_sqlx_error(e, sql))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::TestHarness;
    use sqlx::{Sqlite, pool::PoolConnection};

    async fn setup() -> Result<(TestHarness, PoolConnection<Sqlite>), Box<dyn std::error::Error>> {
        let harness = TestHarness::new().await;
        let conn = harness.write_conn().await.unwrap();

        Ok((harness, conn))
    }

    #[tokio::test]
    async fn test_update_and_get_system() {
        let (_harness, mut conn) = setup().await.expect("Failed to set up DB");

        update_system_parameters(&mut conn, Some(true), Some(true))
            .await
            .expect("Failed to update token");

        let system_parameters = get_system_parameters(&mut conn)
            .await
            .expect("Failed to retrieve updated token");

        assert!(system_parameters.ignore_pipeline_run_events);
        assert!(system_parameters.bootstrap_token_created);
    }

    #[tokio::test]
    async fn test_get_counts() {
        use crate::storage::{
            extension_images, image_blobs, namespaces, pipeline_configs, pipeline_metadata, runs,
            tokens,
        };

        let (_harness, mut conn) = setup().await.expect("Failed to set up DB");

        let empty = get_counts(&mut conn, 5000, 1000).await.unwrap();
        assert_eq!(empty.runs, 0);
        assert_eq!(empty.image_bytes, 0);

        namespaces::insert(
            &mut conn,
            &namespaces::Namespace {
                id: "ns".into(),
                name: "ns".into(),
                description: String::new(),
                created: "0".into(),
                modified: "0".into(),
            },
        )
        .await
        .unwrap();

        // One pipeline stays disabled, one's disable ran out before `now`, and one was never disabled.
        for (pipeline_id, state, disabled_until) in [
            ("disabled", "disabled", "0"),
            ("expired_disable", "disabled", "4000"),
            ("active", "active", "0"),
        ] {
            pipeline_metadata::insert(
                &mut conn,
                &pipeline_metadata::PipelineMetadata {
                    namespace_id: "ns".into(),
                    pipeline_id: pipeline_id.into(),
                    state: state.into(),
                    disabled_until: disabled_until.into(),
                    created: "0".into(),
                    modified: "0".into(),
                },
            )
            .await
            .unwrap();
        }

        pipeline_configs::insert(
            &mut conn,
            &pipeline_configs::PipelineConfig {
                namespace_id: "ns".into(),
                pipeline_id: "active".into(),
                version: 1,
                parallelism: 0,
                cancel_oldest_runs: false,
                allow_runs_from: "[]".into(),
                skip_dates: "[]".into(),
                name: String::new(),
                description: String::new(),
                registered: "0".into(),
                deprecated: "0".into(),
                state: "live".into(),
            },
        )
        .await
        .unwrap();

        // Mixed digit counts in `ended` make sure it's compared as a number.
        for (run_id, state, status, ended) in [
            (1, "running", "unknown", "0"),
            (2, "pending", "unknown", "0"),
            (3, "pending", "unknown", "0"),
            (4, "complete", "successful", "2000"),
            (5, "complete", "successful", "999"),
            (6, "complete", "failed", "10000"),
            (7, "complete", "cancelled", "1000"),
            (8, "complete", "skipped", "3000"),
        ] {
            runs::insert(
                &mut conn,
                &runs::Run {
                    namespace_id: "ns".into(),
                    pipeline_id: "active".into(),
                    pipeline_config_version: 1,
                    run_id,
                    created: "0".into(),
                    started: "0".into(),
                    ended: ended.into(),
                    state: state.into(),
                    status: status.into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        }

        // Only "user" is a user token that still works; the others are disabled, expired, or another kind.
        for (id, kind, expires, disabled) in [
            ("user", "user", "0", false),
            ("user_later", "user", "9000", false),
            ("disabled", "user", "0", true),
            ("expired", "user", "4000", false),
            ("run", "run", "0", false),
        ] {
            tokens::insert(
                &mut conn,
                &tokens::Token {
                    id: id.into(),
                    hash: id.into(),
                    kind: kind.into(),
                    expires: expires.into(),
                    disabled,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        }

        // Blob "a" is shared by two pipelines and an extension, so its 100 bytes only count once.
        for pipeline_id in ["active", "disabled"] {
            image_blobs::upsert(
                &mut conn,
                &image_blobs::ImageBlob {
                    namespace_id: "ns".into(),
                    pipeline_id: pipeline_id.into(),
                    digest: "a".into(),
                    diff_id: "a".into(),
                    size: 100,
                    last_seen: "0".into(),
                },
            )
            .await
            .unwrap();
        }

        for (digest, size) in [("a", 100), ("b", 20)] {
            extension_images::upsert_blob(
                &mut conn,
                &extension_images::ExtensionImageBlob {
                    digest: digest.into(),
                    diff_id: digest.into(),
                    size,
                    last_seen: "0".into(),
                },
            )
            .await
            .unwrap();
        }

        let counts = get_counts(&mut conn, 5000, 1000).await.unwrap();

        assert_eq!(counts.namespaces, 1);
        assert_eq!(counts.pipelines, 3);
        assert_eq!(counts.disabled_pipelines, 1);
        assert_eq!(counts.runs, 8);
        assert_eq!(counts.running_runs, 1);
        assert_eq!(counts.queued_runs, 2);
        assert_eq!(counts.successful_runs_since, 1);
        assert_eq!(counts.failed_runs_since, 1);
        assert_eq!(counts.cancelled_runs_since, 1);
        assert_eq!(counts.user_tokens, 2);
        assert_eq!(counts.image_bytes, 120);
    }
}
