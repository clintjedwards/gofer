//! Removes what the object and secret stores hold that no database row points to anymore.
//!
//! Deleting a pipeline, namespace, or extension takes its object and secret rows with it, but the stores aren't part of
//! the database, so the files and values those rows pointed to have to be deleted separately. That happens right after
//! the delete. A sweep when Gofer starts and every hour after catches what that missed, like a delete that was cut
//! short, or an upload that was stored right before a crash and never got its row.
//!
//! Everything that writes to a store holds Gofer's one database write connection from the write until its row is saved.
//! So does this, from checking that there's no row until the delete. Otherwise a pipeline that's deleted and made again
//! with the same name could lose a secret it had just been given.

use crate::{
    api::ApiState,
    object_store::{ObjectStore, ObjectStoreError},
    secret_store::SecretStore,
    storage::{self, StorageError},
};
use anyhow::{Context, Result};
use sqlx::SqliteConnection;
use std::{sync::Arc, time::Duration};
use tracing::{error, info};

/// How often the sweep runs.
const SWEEP_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// Sweeps both stores now, and then every hour for as long as Gofer runs.
pub async fn sweep(api_state: Arc<ApiState>) {
    let mut interval = tokio::time::interval(SWEEP_INTERVAL);

    loop {
        interval.tick().await;
        clean_prefix(&api_state, "").await;
    }
}

/// Cleans up after a pipeline that was just deleted.
pub async fn clean_pipeline(api_state: Arc<ApiState>, namespace_id: String, pipeline_id: String) {
    clean_prefix(
        &api_state,
        &format!("pipeline/{namespace_id}/{pipeline_id}/"),
    )
    .await;
}

/// Cleans up after a namespace that was just deleted, which took all of its pipelines with it.
pub async fn clean_namespace(api_state: Arc<ApiState>, namespace_id: String) {
    clean_prefix(&api_state, &format!("pipeline/{namespace_id}/")).await;
}

/// Cleans up after an extension that was just deleted.
pub async fn clean_extension(api_state: Arc<ApiState>, extension_id: String) {
    clean_prefix(&api_state, &format!("extension/{extension_id}/")).await;
}

/// Cleans up everything under a prefix in both stores, which name their keys the same way. Nothing waits for this, so
/// problems are only logged; the next sweep tries again.
async fn clean_prefix(api_state: &ApiState, prefix: &str) {
    if let Err(e) = clean_objects(&api_state.storage, api_state.object_store.as_ref(), prefix).await
    {
        error!(
            prefix,
            error = format!("{e:#}"),
            "Could not clean up the object store"
        );
    }

    if let Err(e) = clean_secrets(&api_state.storage, api_state.secret_store.as_ref(), prefix).await
    {
        error!(
            prefix,
            error = format!("{e:#}"),
            "Could not clean up the secret store"
        );
    }
}

async fn clean_objects(
    storage: &storage::Db,
    object_store: &dyn ObjectStore,
    prefix: &str,
) -> Result<()> {
    let keys = (object_store.list(prefix).await).context("Could not list the stored objects")?;
    let mut read_conn = storage.read_conn().await?;
    let mut removed = 0;

    for key in keys {
        // Nearly every key has its row, so check without holding up writes first.
        if !object_is_orphaned(&mut read_conn, &key).await? {
            continue;
        }

        let mut write_conn = storage.write_conn().await?;
        if !object_is_orphaned(&mut write_conn, &key).await? {
            continue;
        }

        // One that can't be deleted shouldn't stop the rest.
        match object_store.delete(&key).await {
            Ok(()) => removed += 1,
            Err(ObjectStoreError::NotFound) => {}
            Err(e) => error!(key, error = %e, "Could not delete an object that has no owner"),
        }
    }

    if removed > 0 {
        info!(removed, "Removed stored objects that have no owner");
    }

    Ok(())
}

async fn clean_secrets(
    storage: &storage::Db,
    secret_store: &dyn SecretStore,
    prefix: &str,
) -> Result<()> {
    let keys = (secret_store.list(prefix).await).context("Could not list the stored secrets")?;
    let mut read_conn = storage.read_conn().await?;
    let mut removed = 0;

    for key in keys {
        // Nearly every key has its row, so check without holding up writes first.
        if !secret_is_orphaned(&mut read_conn, &key).await? {
            continue;
        }

        let mut write_conn = storage.write_conn().await?;
        if !secret_is_orphaned(&mut write_conn, &key).await? {
            continue;
        }

        // One that can't be deleted shouldn't stop the rest.
        match secret_store.delete(&key).await {
            Ok(()) => removed += 1,
            Err(e) => error!(key, error = %e, "Could not delete a secret that has no owner"),
        }
    }

    if removed > 0 {
        info!(removed, "Removed stored secrets that have no owner");
    }

    Ok(())
}

/// Whether an object's row is gone. Keys that aren't named the way Gofer names objects are never orphaned, since
/// there's no telling whose they are. That includes uploads still in staging.
async fn object_is_orphaned(conn: &mut SqliteConnection, store_key: &str) -> Result<bool> {
    let parts: Vec<&str> = store_key.split('/').collect();

    match parts[..] {
        ["pipeline", namespace_id, pipeline_id, key] => is_missing(
            storage::object_store_pipeline_keys::get(conn, namespace_id, pipeline_id, key).await,
        ),
        ["extension", extension_id, key] => {
            is_missing(storage::object_store_extension_keys::get(conn, extension_id, key).await)
        }
        _ => Ok(false),
    }
}

/// The same as [`object_is_orphaned`], for secrets.
async fn secret_is_orphaned(conn: &mut SqliteConnection, store_key: &str) -> Result<bool> {
    let parts: Vec<&str> = store_key.split('/').collect();

    match parts[..] {
        ["pipeline", namespace_id, pipeline_id, key] => is_missing(
            storage::secret_store_pipeline_keys::get(conn, namespace_id, pipeline_id, key).await,
        ),
        ["global", key] => is_missing(storage::secret_store_global_keys::get(conn, key).await),
        _ => Ok(false),
    }
}

/// Any error besides "not found" is passed on, so a database problem is never taken to mean the row is gone.
fn is_missing<T>(row: Result<T, StorageError>) -> Result<bool> {
    match row {
        Ok(_) => Ok(false),
        Err(StorageError::NotFound) => Ok(true),
        Err(e) => Err(e).context("Could not check whether a stored key is still used"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        api::{objects, secrets},
        object_store::filesystem::tests::TestHarness as ObjectHarness,
        secret_store::sqlite::tests::TestHarness as SecretHarness,
        storage::tests::TestHarness,
    };
    use bytes::Bytes;

    const NAMESPACE: &str = "default";

    struct Harness {
        db: TestHarness,
        objects: ObjectHarness,
        secrets: SecretHarness,
    }

    impl Harness {
        /// Two pipelines, an extension and a global secret. Each owner has one object and one secret, where it can.
        async fn new() -> Self {
            let harness = Harness {
                db: TestHarness::new().await,
                objects: ObjectHarness::new().await,
                secrets: SecretHarness::new().await,
            };

            let mut conn = harness.db.write_conn().await.unwrap();

            let namespace = storage::namespaces::Namespace {
                id: NAMESPACE.into(),
                ..Default::default()
            };
            storage::namespaces::insert(&mut conn, &namespace)
                .await
                .unwrap();

            // One name starts with the other, so a prefix that's cut too short would match both.
            for pipeline_id in ["build", "build-docs"] {
                let pipeline = storage::pipeline_metadata::PipelineMetadata {
                    namespace_id: NAMESPACE.into(),
                    pipeline_id: pipeline_id.into(),
                    ..Default::default()
                };
                storage::pipeline_metadata::insert(&mut conn, &pipeline)
                    .await
                    .unwrap();

                let object = storage::object_store_pipeline_keys::ObjectStorePipelineKey {
                    namespace_id: NAMESPACE.into(),
                    pipeline_id: pipeline_id.into(),
                    key: "cache.tar.gz".into(),
                    ..Default::default()
                };
                storage::object_store_pipeline_keys::upsert(&mut conn, &object)
                    .await
                    .unwrap();

                let secret = storage::secret_store_pipeline_keys::SecretStorePipelineKey {
                    namespace_id: NAMESPACE.into(),
                    pipeline_id: pipeline_id.into(),
                    key: "deploy_key".into(),
                    ..Default::default()
                };
                storage::secret_store_pipeline_keys::insert(&mut conn, &secret)
                    .await
                    .unwrap();

                harness.put_object(&object_key(pipeline_id)).await;
                harness.put_secret(&secret_key(pipeline_id)).await;
            }

            let extension = storage::extension_registrations::ExtensionRegistration {
                extension_id: "cron".into(),
                ..Default::default()
            };
            storage::extension_registrations::insert(&mut conn, &extension)
                .await
                .unwrap();

            let object = storage::object_store_extension_keys::ObjectStoreExtensionKey {
                extension_id: "cron".into(),
                key: "state".into(),
                ..Default::default()
            };
            storage::object_store_extension_keys::upsert(&mut conn, &object)
                .await
                .unwrap();
            harness
                .put_object(&objects::extension_object_store_key("cron", "state"))
                .await;

            let secret = storage::secret_store_global_keys::SecretStoreGlobalKey {
                key: "slack_token".into(),
                ..Default::default()
            };
            storage::secret_store_global_keys::insert(&mut conn, &secret)
                .await
                .unwrap();
            harness
                .put_secret(&secrets::global_secret_store_key("slack_token"))
                .await;

            drop(conn);
            harness
        }

        async fn put_object(&self, key: &str) {
            let content = Bytes::from("content");
            self.objects.put(key, content, false).await.unwrap();
        }

        async fn put_secret(&self, key: &str) {
            self.secrets.put(key, b"value".into(), false).await.unwrap();
        }

        async fn clean(&self, prefix: &str) {
            clean_objects(&self.db, &self.objects.db, prefix)
                .await
                .unwrap();
            clean_secrets(&self.db, &self.secrets.db, prefix)
                .await
                .unwrap();
        }

        async fn stored_objects(&self) -> Vec<String> {
            let mut keys = self.objects.list("").await.unwrap();
            keys.sort();
            keys
        }

        async fn stored_secrets(&self) -> Vec<String> {
            let mut keys = self.secrets.list("").await.unwrap();
            keys.sort();
            keys
        }
    }

    fn object_key(pipeline_id: &str) -> String {
        objects::pipeline_object_store_key(NAMESPACE, pipeline_id, "cache.tar.gz")
    }

    fn secret_key(pipeline_id: &str) -> String {
        secrets::pipeline_secret_store_key(NAMESPACE, pipeline_id, "deploy_key")
    }

    #[tokio::test]
    async fn sweep_keeps_everything_with_a_row() {
        let harness = Harness::new().await;
        let objects = harness.stored_objects().await;
        let secrets = harness.stored_secrets().await;
        assert_eq!((objects.len(), secrets.len()), (3, 3));

        harness.clean("").await;

        assert_eq!(harness.stored_objects().await, objects);
        assert_eq!(harness.stored_secrets().await, secrets);
    }

    #[tokio::test]
    async fn deleted_pipeline_is_cleaned_up() {
        let harness = Harness::new().await;

        let mut conn = harness.db.write_conn().await.unwrap();
        storage::pipeline_metadata::delete(&mut conn, NAMESPACE, "build")
            .await
            .unwrap();
        drop(conn);

        // Left behind by someone else, so cleaning up after this pipeline shouldn't touch it.
        harness.put_object("pipeline/default/other/file").await;
        harness.put_secret("pipeline/default/other/secret").await;

        harness.clean("pipeline/default/build/").await;

        assert_eq!(
            harness.stored_objects().await,
            [
                "extension/cron/state",
                &object_key("build-docs"),
                "pipeline/default/other/file"
            ]
        );
        assert_eq!(
            harness.stored_secrets().await,
            [
                "global/slack_token",
                &secret_key("build-docs"),
                "pipeline/default/other/secret"
            ]
        );
    }

    #[tokio::test]
    async fn deleted_namespace_is_cleaned_up() {
        let harness = Harness::new().await;

        let mut conn = harness.db.write_conn().await.unwrap();
        storage::namespaces::delete(&mut conn, NAMESPACE)
            .await
            .unwrap();
        drop(conn);

        harness.clean("pipeline/default/").await;

        assert_eq!(harness.stored_objects().await, ["extension/cron/state"]);
        assert_eq!(harness.stored_secrets().await, ["global/slack_token"]);
    }

    #[tokio::test]
    async fn deleted_extension_is_cleaned_up() {
        let harness = Harness::new().await;

        let mut conn = harness.db.write_conn().await.unwrap();
        storage::extension_registrations::delete(&mut conn, "cron")
            .await
            .unwrap();
        drop(conn);

        harness.clean("extension/cron/").await;

        assert_eq!(
            harness.stored_objects().await,
            [object_key("build-docs"), object_key("build")]
        );
    }

    #[tokio::test]
    async fn sweep_only_removes_keys_it_understands() {
        let harness = Harness::new().await;

        harness.put_object("pipeline/default/gone/file").await;
        harness.put_object("extension/gone/file").await;
        harness.put_object("staging/upload").await;
        harness.put_object("unrelated").await;
        harness.put_secret("pipeline/default/gone/secret").await;
        harness.put_secret("global/gone").await;
        harness.put_secret("unrelated").await;

        harness.clean("").await;

        assert_eq!(
            harness.stored_objects().await,
            [
                "extension/cron/state",
                &object_key("build-docs"),
                &object_key("build"),
                "staging/upload",
                "unrelated"
            ]
        );
        assert_eq!(
            harness.stored_secrets().await,
            [
                "global/slack_token",
                &secret_key("build-docs"),
                &secret_key("build"),
                "unrelated"
            ]
        );
    }

    #[test]
    fn database_errors_do_not_count_as_missing() {
        assert!(!is_missing(Ok(())).unwrap());
        assert!(is_missing::<()>(Err(StorageError::NotFound)).unwrap());
        assert!(is_missing::<()>(Err(StorageError::Connection("broken".into()))).is_err());
    }
}
