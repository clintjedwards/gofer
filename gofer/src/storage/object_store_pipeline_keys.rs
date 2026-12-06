use crate::storage::{StorageError, map_sqlx_error};
use futures::TryFutureExt;
use sqlx::{FromRow, SqliteConnection};

#[derive(Clone, Debug, Default, FromRow)]
pub struct ObjectStorePipelineKey {
    pub namespace_id: String,
    pub pipeline_id: String,
    pub key: String,
    pub size: i64,
    pub created: String,
}

/// Inserts the object, or replaces the size and created time of one already stored under the same key.
pub async fn upsert(
    conn: &mut SqliteConnection,
    object_store_pipeline_key: &ObjectStorePipelineKey,
) -> Result<(), StorageError> {
    let sql = "INSERT INTO object_store_pipeline_keys (namespace_id, pipeline_id, key, size, created) \
        VALUES (?, ?, ?, ?, ?) \
        ON CONFLICT (namespace_id, pipeline_id, key) DO UPDATE SET size = excluded.size, created = excluded.created;";

    let query = sqlx::query(sql)
        .bind(&object_store_pipeline_key.namespace_id)
        .bind(&object_store_pipeline_key.pipeline_id)
        .bind(&object_store_pipeline_key.key)
        .bind(object_store_pipeline_key.size)
        .bind(&object_store_pipeline_key.created);

    query
        .execute(conn)
        .map_ok(|_| ())
        .map_err(|e| map_sqlx_error(e, sql))
        .await
}

pub async fn list(
    conn: &mut SqliteConnection,
    namespace_id: &str,
    pipeline_id: &str,
) -> Result<Vec<ObjectStorePipelineKey>, StorageError> {
    let sql = "SELECT namespace_id, pipeline_id, key, size, created FROM object_store_pipeline_keys \
        WHERE namespace_id = ? AND pipeline_id = ? ORDER BY created ASC;";

    let query = sqlx::query_as::<_, ObjectStorePipelineKey>(sql)
        .bind(namespace_id)
        .bind(pipeline_id);

    query
        .fetch_all(conn)
        .map_err(|e| map_sqlx_error(e, sql))
        .await
}

pub async fn get(
    conn: &mut SqliteConnection,
    namespace_id: &str,
    pipeline_id: &str,
    key: &str,
) -> Result<ObjectStorePipelineKey, StorageError> {
    let sql = "SELECT namespace_id, pipeline_id, key, size, created FROM object_store_pipeline_keys \
        WHERE namespace_id = ? AND pipeline_id = ? AND key = ?;";

    let query = sqlx::query_as::<_, ObjectStorePipelineKey>(sql)
        .bind(namespace_id)
        .bind(pipeline_id)
        .bind(key);

    query
        .fetch_one(conn)
        .map_err(|e| map_sqlx_error(e, sql))
        .await
}

/// How many bytes a pipeline's objects take up.
pub async fn total_size(
    conn: &mut SqliteConnection,
    namespace_id: &str,
    pipeline_id: &str,
) -> Result<i64, StorageError> {
    let sql = "SELECT COALESCE(SUM(size), 0) FROM object_store_pipeline_keys \
        WHERE namespace_id = ? AND pipeline_id = ?;";

    let query = sqlx::query_scalar::<_, i64>(sql)
        .bind(namespace_id)
        .bind(pipeline_id);

    query
        .fetch_one(conn)
        .map_err(|e| map_sqlx_error(e, sql))
        .await
}

/// How many bytes every pipeline's objects take up together.
pub async fn total_size_all(conn: &mut SqliteConnection) -> Result<i64, StorageError> {
    let sql = "SELECT COALESCE(SUM(size), 0) FROM object_store_pipeline_keys;";

    sqlx::query_scalar::<_, i64>(sql)
        .fetch_one(conn)
        .map_err(|e| map_sqlx_error(e, sql))
        .await
}

pub async fn delete(
    conn: &mut SqliteConnection,
    namespace_id: &str,
    pipeline_id: &str,
    key: &str,
) -> Result<(), StorageError> {
    let sql = "DELETE FROM object_store_pipeline_keys \
    WHERE namespace_id = ? AND pipeline_id = ? AND key = ?;";

    let query = sqlx::query(sql)
        .bind(namespace_id)
        .bind(pipeline_id)
        .bind(key);

    let result = query
        .execute(conn)
        .map_err(|e| map_sqlx_error(e, sql))
        .await?;

    // Callers rely on this to tell a missing key apart from a successful delete.
    if result.rows_affected() == 0 {
        return Err(StorageError::NotFound);
    }

    Ok(())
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
            name: "some_name".into(),
            description: "some_description".into(),
            created: "some_time".into(),
            modified: "some_time_mod".into(),
        };

        crate::storage::namespaces::insert(&mut conn, &namespace).await?;

        for pipeline_id in ["some_pipeline_id", "other_pipeline_id"] {
            let pipeline_metadata = crate::storage::pipeline_metadata::PipelineMetadata {
                namespace_id: "some_id".into(),
                pipeline_id: pipeline_id.into(),
                state: "some_state".into(),
                disabled_until: "0".into(),
                created: "some_time".into(),
                modified: "some_time_mod".into(),
            };

            crate::storage::pipeline_metadata::insert(&mut conn, &pipeline_metadata).await?;
        }

        let object_store_pipeline_key = ObjectStorePipelineKey {
            namespace_id: "some_id".into(),
            pipeline_id: "some_pipeline_id".into(),
            key: "some_id".into(),
            size: 10,
            created: "some_time".into(),
        };

        upsert(&mut conn, &object_store_pipeline_key).await?;

        Ok((harness, conn))
    }

    #[tokio::test]
    async fn test_list_object_store_pipeline_keys() {
        let (_harness, mut conn) = setup().await.expect("Failed to set up DB");

        let object_store_pipeline_keys = list(&mut conn, "some_id", "some_pipeline_id")
            .await
            .expect("Failed to list object_store_pipeline_keys");

        // Assert that we got at least one object_store_pipeline_key back
        assert!(
            !object_store_pipeline_keys.is_empty(),
            "No object_store_pipeline_keys returned"
        );

        // Assuming you want to check if the inserted object_store_pipeline_key is in the list
        let some_object_store_pipeline_key = object_store_pipeline_keys
            .iter()
            .find(|n| n.key == "some_id")
            .expect("ObjectStorePipelineKey not found");
        assert_eq!(
            some_object_store_pipeline_key.pipeline_id,
            "some_pipeline_id"
        );
        assert_eq!(some_object_store_pipeline_key.size, 10);
        assert_eq!(some_object_store_pipeline_key.created, "some_time");
    }

    #[tokio::test]
    async fn test_upsert_replaces_object_store_pipeline_key() {
        let (_harness, mut conn) = setup().await.expect("Failed to set up DB");

        upsert(
            &mut conn,
            &ObjectStorePipelineKey {
                namespace_id: "some_id".into(),
                pipeline_id: "some_pipeline_id".into(),
                key: "some_id".into(),
                size: 25,
                created: "some_new_time".into(),
            },
        )
        .await
        .expect("Failed to upsert object_store_pipeline_key");

        let object = get(&mut conn, "some_id", "some_pipeline_id", "some_id")
            .await
            .expect("Failed to get object_store_pipeline_key");

        assert_eq!(object.size, 25);
        assert_eq!(object.created, "some_new_time");
    }

    #[tokio::test]
    async fn test_total_size_object_store_pipeline_keys() {
        let (_harness, mut conn) = setup().await.expect("Failed to set up DB");

        upsert(
            &mut conn,
            &ObjectStorePipelineKey {
                namespace_id: "some_id".into(),
                pipeline_id: "other_pipeline_id".into(),
                key: "some_id".into(),
                size: 5,
                created: "some_time".into(),
            },
        )
        .await
        .expect("Failed to upsert object_store_pipeline_key");

        let pipeline_total = total_size(&mut conn, "some_id", "some_pipeline_id")
            .await
            .expect("Failed to get total size");
        assert_eq!(pipeline_total, 10);

        let empty_total = total_size(&mut conn, "some_id", "missing_pipeline_id")
            .await
            .expect("Failed to get total size");
        assert_eq!(empty_total, 0);

        let total = total_size_all(&mut conn)
            .await
            .expect("Failed to get total size");
        assert_eq!(total, 15);
    }

    #[tokio::test]
    async fn test_delete_object_store_pipeline_key() {
        let (_harness, mut conn) = setup().await.expect("Failed to set up DB");

        delete(&mut conn, "some_id", "some_pipeline_id", "some_id")
            .await
            .expect("Failed to delete object_store_pipeline_key");
    }
}
