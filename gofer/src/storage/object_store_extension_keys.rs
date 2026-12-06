use crate::storage::{StorageError, map_sqlx_error};
use futures::TryFutureExt;
use sqlx::{FromRow, SqliteConnection};

#[derive(Clone, Debug, Default, FromRow)]
pub struct ObjectStoreExtensionKey {
    pub extension_id: String,
    pub key: String,
    pub size: i64,
    pub created: String,
}

/// Inserts the object, or replaces the size and created time of one already stored under the same key.
pub async fn upsert(
    conn: &mut SqliteConnection,
    object_store_extension_key: &ObjectStoreExtensionKey,
) -> Result<(), StorageError> {
    let sql = "INSERT INTO object_store_extension_keys (extension_id, key, size, created) VALUES (?, ?, ?, ?) \
        ON CONFLICT (extension_id, key) DO UPDATE SET size = excluded.size, created = excluded.created;";

    let query = sqlx::query(sql)
        .bind(&object_store_extension_key.extension_id)
        .bind(&object_store_extension_key.key)
        .bind(object_store_extension_key.size)
        .bind(&object_store_extension_key.created);

    query
        .execute(conn)
        .map_ok(|_| ())
        .map_err(|e| map_sqlx_error(e, sql))
        .await
}

pub async fn list(
    conn: &mut SqliteConnection,
    extension_id: &str,
) -> Result<Vec<ObjectStoreExtensionKey>, StorageError> {
    let sql = "SELECT extension_id, key, size, created FROM object_store_extension_keys \
        WHERE extension_id = ? ORDER BY created ASC;";

    let query = sqlx::query_as::<_, ObjectStoreExtensionKey>(sql).bind(extension_id);

    query
        .fetch_all(conn)
        .map_err(|e| map_sqlx_error(e, sql))
        .await
}

pub async fn get(
    conn: &mut SqliteConnection,
    extension_id: &str,
    key: &str,
) -> Result<ObjectStoreExtensionKey, StorageError> {
    let sql = "SELECT extension_id, key, size, created FROM object_store_extension_keys \
        WHERE extension_id = ? AND key = ?;";

    let query = sqlx::query_as::<_, ObjectStoreExtensionKey>(sql)
        .bind(extension_id)
        .bind(key);

    query
        .fetch_one(conn)
        .map_err(|e| map_sqlx_error(e, sql))
        .await
}

/// How many bytes every extension's objects take up together.
pub async fn total_size_all(conn: &mut SqliteConnection) -> Result<i64, StorageError> {
    let sql = "SELECT COALESCE(SUM(size), 0) FROM object_store_extension_keys;";

    sqlx::query_scalar::<_, i64>(sql)
        .fetch_one(conn)
        .map_err(|e| map_sqlx_error(e, sql))
        .await
}

pub async fn delete(
    conn: &mut SqliteConnection,
    extension_id: &str,
    key: &str,
) -> Result<(), StorageError> {
    let sql = "DELETE FROM object_store_extension_keys WHERE extension_id = ? AND key = ?;";

    let query = sqlx::query(sql).bind(extension_id).bind(key);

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

        let extension = crate::storage::extension_registrations::ExtensionRegistration {
            extension_id: "some_id".into(),
            image: "some_image".into(),
            registry_auth: "some_auth".into(),
            settings: "some_settings".into(),
            created: "some_date".into(),
            modified: "some_modified".into(),
            status: "some_status".into(),
            additional_roles: "some_role".into(),
            key_id: "some_key_id".into(),
        };

        crate::storage::extension_registrations::insert(&mut conn, &extension).await?;

        let object_store_extension_key = ObjectStoreExtensionKey {
            extension_id: "some_id".into(),
            key: "some_id".into(),
            size: 10,
            created: "some_time".into(),
        };

        upsert(&mut conn, &object_store_extension_key).await?;

        Ok((harness, conn))
    }

    #[tokio::test]
    async fn test_list_object_store_extension_keys() {
        let (_harness, mut conn) = setup().await.expect("Failed to set up DB");

        let object_store_extension_keys = list(&mut conn, "some_id")
            .await
            .expect("Failed to list object_store_extension_keys");

        // Assert that we got at least one object_store_extension_key back
        assert!(
            !object_store_extension_keys.is_empty(),
            "No object_store_extension_keys returned"
        );

        // Assuming you want to check if the inserted object_store_extension_key is in the list
        let some_object_store_extension_key = object_store_extension_keys
            .iter()
            .find(|n| n.key == "some_id")
            .expect("ObjectStoreExtensionKey not found");
        assert_eq!(some_object_store_extension_key.created, "some_time");
    }

    #[tokio::test]
    async fn test_upsert_replaces_object_store_extension_key() {
        let (_harness, mut conn) = setup().await.expect("Failed to set up DB");

        upsert(
            &mut conn,
            &ObjectStoreExtensionKey {
                extension_id: "some_id".into(),
                key: "some_id".into(),
                size: 25,
                created: "some_new_time".into(),
            },
        )
        .await
        .expect("Failed to upsert object_store_extension_key");

        let object = get(&mut conn, "some_id", "some_id")
            .await
            .expect("Failed to get object_store_extension_key");
        assert_eq!(object.size, 25);
        assert_eq!(object.created, "some_new_time");

        let total = total_size_all(&mut conn)
            .await
            .expect("Failed to get total size");
        assert_eq!(total, 25);
    }

    #[tokio::test]
    async fn test_delete_object_store_extension_key() {
        let (_harness, mut conn) = setup().await.expect("Failed to set up DB");

        delete(&mut conn, "some_id", "some_key_id")
            .await
            .expect("Failed to delete object_store_extension_key");
    }
}
