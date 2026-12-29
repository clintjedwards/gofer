use super::{ObjectStore, ObjectStoreError};
use anyhow::Result;
use async_trait::async_trait;
use bytes::Bytes;
use futures::{StreamExt, TryStreamExt};
use object_store::{ObjectStore as _, ObjectStoreExt, WriteMultipart, local::LocalFileSystem};
use serde::Deserialize;
use std::pin::Pin;
use tokio_stream::Stream;

impl From<object_store::Error> for ObjectStoreError {
    fn from(err: object_store::Error) -> Self {
        match err {
            object_store::Error::NotFound { .. } => ObjectStoreError::NotFound,
            _ => ObjectStoreError::Internal("Unexpected error occurred".into()),
        }
    }
}

#[derive(Deserialize, Default, Debug, Clone)]
pub struct Config {
    /// The path of the directory that should contain the object files.
    pub path: String,
}

#[derive(Debug)]
pub struct Engine {
    store: LocalFileSystem,
    path: String,
}

impl Engine {
    pub async fn new(config: &Config) -> Self {
        let config = config.clone();

        std::fs::create_dir_all(&config.path).unwrap();

        // Keys are `/` separated, so each pipeline, run, and extension gets its own directory. Cleanup removes them
        // once they're empty, otherwise every expired run would leave an empty directory behind.
        let store = LocalFileSystem::new_with_prefix(&config.path)
            .unwrap()
            .with_automatic_cleanup(true);

        Engine {
            store,
            path: config.path,
        }
    }
}

/// The total size of the filesystem `path` is on, in bytes.
fn filesystem_size(path: &str) -> std::io::Result<u64> {
    let c_path = std::ffi::CString::new(path)?;

    // SAFETY: `c_path` is a valid C string that outlives the call, and statvfs only writes into `stat`.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) } != 0 {
        return Err(std::io::Error::last_os_error());
    }

    // The field types differ between platforms, so the casts aren't always no-ops.
    #[allow(clippy::unnecessary_cast)]
    Ok(stat.f_blocks as u64 * stat.f_frsize as u64)
}

#[async_trait]
impl ObjectStore for Engine {
    async fn get(&self, key: &str) -> Result<Bytes, ObjectStoreError> {
        let path = object_store::path::Path::from(key);

        let result = self
            .store
            .get(&path)
            .await
            .map_err(ObjectStoreError::from)?;

        let object = result.bytes().await.map_err(ObjectStoreError::from)?;

        Ok(object)
    }

    async fn get_stream(
        &self,
        key: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Result<Bytes, ObjectStoreError>> + Send>>, ObjectStoreError>
    {
        let path = object_store::path::Path::from(key);

        let object_stream = self
            .store
            .get(&path)
            .await
            .map_err(ObjectStoreError::from)?
            .into_stream();

        let object_stream = object_stream.map(|item| item.map_err(ObjectStoreError::from));

        Ok(Box::pin(object_stream))
    }

    async fn put(&self, key: &str, content: Bytes, force: bool) -> Result<(), ObjectStoreError> {
        let path = object_store::path::Path::from(key);

        let meta = self.store.head(&path).await;

        // We've found an object, but the user did not pass force, return an error.
        if meta.is_ok() && !force {
            return Err(ObjectStoreError::Exists);
        }

        let payload = object_store::PutPayload::from_bytes(content);

        self.store
            .put(&path, payload)
            .await
            .map_err(ObjectStoreError::from)?;

        Ok(())
    }

    async fn put_stream(
        &self,
        key: &str,
        mut content: Pin<Box<dyn Stream<Item = Result<Bytes, ObjectStoreError>> + Send>>,
    ) -> Result<u64, ObjectStoreError> {
        let path = object_store::path::Path::from(key);

        // The upload is written to a temporary file and only moved to `path` by `finish`, so aborting leaves
        // whatever was at `path` before untouched.
        let upload = self
            .store
            .put_multipart(&path)
            .await
            .map_err(ObjectStoreError::from)?;

        let mut writer = WriteMultipart::new(upload);
        let mut written: u64 = 0;

        while let Some(chunk) = content.next().await {
            match chunk {
                Ok(chunk) => {
                    written += chunk.len() as u64;
                    writer.write(&chunk);
                }
                Err(e) => {
                    let _ = writer.abort().await;
                    return Err(e);
                }
            }
        }

        writer.finish().await.map_err(ObjectStoreError::from)?;

        Ok(written)
    }

    async fn rename(&self, from: &str, to: &str) -> Result<(), ObjectStoreError> {
        let from = object_store::path::Path::from(from);
        let to = object_store::path::Path::from(to);

        self.store
            .rename(&from, &to)
            .await
            .map_err(ObjectStoreError::from)
    }

    async fn delete(&self, key: &str) -> Result<(), ObjectStoreError> {
        let path = object_store::path::Path::from(key);

        self.store
            .delete(&path)
            .await
            .map_err(ObjectStoreError::from)?;

        Ok(())
    }

    async fn list(&self, prefix: &str) -> Result<Vec<String>, ObjectStoreError> {
        let path = object_store::path::Path::from(prefix);

        self.store
            .list(Some(&path))
            .map_ok(|object| object.location.to_string())
            .try_collect()
            .await
            .map_err(ObjectStoreError::from)
    }

    async fn delete_prefix(&self, prefix: &str) -> Result<(), ObjectStoreError> {
        let path = std::path::Path::new(&self.path).join(prefix);

        match tokio::fs::remove_dir_all(&path).await {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(ObjectStoreError::Internal(format!(
                "Could not delete '{}'; {e}",
                path.display()
            ))),
        }
    }

    async fn capacity(&self) -> Result<Option<u64>, ObjectStoreError> {
        filesystem_size(&self.path).map(Some).map_err(|e| {
            ObjectStoreError::Internal(format!(
                "Could not read the size of the filesystem at '{}'; {e}",
                self.path
            ))
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use bytes::{BufMut, BytesMut};
    use futures::stream;
    use std::ops::Deref;
    use tokio_stream::StreamExt;

    pub struct TestHarness {
        pub db: Engine,
        pub storage_path: String,
    }

    impl TestHarness {
        pub async fn new() -> Self {
            // Tests run at the same time, so each one needs a name that no other test will pick.
            let storage_path = format!(
                "/tmp/gofer_tests_object_store_{}",
                uuid::Uuid::now_v7().simple()
            );

            let db = Engine::new(&Config {
                path: storage_path.clone(),
            })
            .await;

            Self { db, storage_path }
        }
    }

    impl Deref for TestHarness {
        type Target = Engine;

        fn deref(&self) -> &Self::Target {
            &self.db
        }
    }

    impl Drop for TestHarness {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.storage_path).unwrap();
        }
    }

    async fn setup() -> Result<TestHarness, Box<dyn std::error::Error>> {
        let harness = TestHarness::new().await;

        let test_key = "test_key";
        let test_value = Bytes::from("test_value");

        harness.db.put(test_key, test_value, false).await?;

        let test_key = "test_key_stream";
        let test_value = Bytes::from("test_value_stream");
        let written = harness
            .db
            .put_stream(test_key, byte_stream(vec![Ok(test_value)]))
            .await?;
        assert_eq!(written, 17);

        Ok(harness)
    }

    fn byte_stream(
        chunks: Vec<Result<Bytes, ObjectStoreError>>,
    ) -> Pin<Box<dyn Stream<Item = Result<Bytes, ObjectStoreError>> + Send>> {
        Box::pin(stream::iter(chunks))
    }

    #[tokio::test]
    /// A stream that ends in an error must not replace what was already stored, or a client that disconnects
    /// halfway through an upload would leave a truncated object behind.
    async fn failed_stream_keeps_old_object() {
        let harness = setup().await.unwrap();

        let err = harness
            .put_stream(
                "test_key",
                byte_stream(vec![
                    Ok(Bytes::from("partial")),
                    Err(ObjectStoreError::TooLarge),
                ]),
            )
            .await
            .unwrap_err();
        assert_eq!(err, ObjectStoreError::TooLarge);

        assert_eq!(
            harness.get("test_key").await.unwrap(),
            Bytes::from("test_value")
        );
    }

    #[tokio::test]
    async fn rename_replaces_target() {
        let harness = setup().await.unwrap();

        harness.rename("test_key_stream", "test_key").await.unwrap();

        assert_eq!(
            harness.get("test_key").await.unwrap(),
            Bytes::from("test_value_stream")
        );
        assert_eq!(
            harness.get("test_key_stream").await.unwrap_err(),
            ObjectStoreError::NotFound
        );
    }

    #[tokio::test]
    async fn list_only_returns_keys_under_prefix() {
        let harness = setup().await.unwrap();

        for key in ["pipeline/a/one", "pipeline/a/two", "pipeline/ab/one"] {
            harness.put(key, Bytes::from("x"), false).await.unwrap();
        }

        let mut keys = harness.list("pipeline/a/").await.unwrap();
        keys.sort();
        assert_eq!(keys, ["pipeline/a/one", "pipeline/a/two"]);

        assert_eq!(harness.list("").await.unwrap().len(), 5);
        assert!(harness.list("missing/").await.unwrap().is_empty());
    }

    #[tokio::test]
    /// A crash in the middle of an upload leaves a partial file that `list` doesn't return.
    async fn delete_prefix_removes_unfinished_uploads() {
        let harness = setup().await.unwrap();

        let staging = std::path::Path::new(&harness.storage_path).join("staging");
        std::fs::create_dir(&staging).unwrap();
        std::fs::write(staging.join("upload#1"), "partial").unwrap();
        assert!(harness.list("staging/").await.unwrap().is_empty());

        harness.delete_prefix("staging/").await.unwrap();
        assert!(!staging.exists());
        assert!(harness.get("test_key").await.is_ok());

        // There's nothing there now, which is fine.
        harness.delete_prefix("staging/").await.unwrap();
    }

    #[tokio::test]
    async fn capacity_is_reported() {
        let harness = setup().await.unwrap();

        assert!(harness.capacity().await.unwrap().unwrap() > 0);
    }

    #[tokio::test]
    /// Basic CRUD can be accomplished.
    async fn crud() {
        let harness = setup().await.unwrap();

        let test_key = "test_key";
        let test_value = Bytes::from("test_value");

        let returned_value = harness.get(test_key).await.unwrap();
        assert_eq!(test_value, returned_value);

        let test_value_2 = Bytes::from("test_value_2");

        harness
            .db
            .put(test_key, test_value_2.clone(), true)
            .await
            .unwrap();

        let returned_value = harness.get(test_key).await.unwrap();
        assert_eq!(test_value_2, returned_value);

        let test_key = "test_key_stream";
        let test_value = Bytes::from("test_value_stream");

        let mut returned_value_stream = harness.get_stream(test_key).await.unwrap();
        let mut returned_bytes = BytesMut::new();

        while let Some(chunk) = returned_value_stream.next().await {
            let chunk = chunk.unwrap();
            returned_bytes.put(chunk);
        }

        assert_eq!(test_value, returned_bytes);

        harness.delete(test_key).await.unwrap();

        let returned_err = harness.get(test_key).await.unwrap_err();
        assert_eq!(super::ObjectStoreError::NotFound, returned_err);
    }
}
