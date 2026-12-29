pub mod filesystem;

use crate::conf::size::SizeLimit;
use async_trait::async_trait;
use bytes::Bytes;
use serde::Deserialize;
use std::{fmt::Debug, pin::Pin};
use strum::{Display, EnumString};
use tokio_stream::Stream;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)]
pub struct Object {
    pub key: String,
    pub content: Bytes,
}

/// Represents different object store failure possibilities.
#[derive(thiserror::Error, Debug, PartialEq, Eq)]
pub enum ObjectStoreError {
    #[allow(dead_code)]
    #[error("could not establish connection to object store; {0}")]
    Connection(String),

    #[error("requested entity not found")]
    NotFound,

    #[error("entity already exists")]
    Exists,

    /// The upload was bigger than the space left for it. Callers put this in the stream they hand to `put_stream`.
    #[error("upload is larger than the space left for it")]
    TooLarge,

    #[error("unexpected storage error occurred")]
    Internal(String),

    /// Failed to start due to misconfigured settings, usually from a misconfigured settings file.
    #[error("could not init object store; {0}")]
    FailedPrecondition(String),
}

#[async_trait]
pub trait ObjectStore: Debug + Send + Sync + 'static {
    async fn get(&self, key: &str) -> Result<Bytes, ObjectStoreError>;
    async fn get_stream(
        &self,
        key: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Result<Bytes, ObjectStoreError>> + Send>>, ObjectStoreError>;

    #[allow(dead_code)]
    async fn put(&self, key: &str, content: Bytes, force: bool) -> Result<(), ObjectStoreError>;

    /// Writes the stream to `key` and returns how many bytes were written. An error in the stream throws away what
    /// was written so far and leaves anything already at `key` as it was.
    async fn put_stream(
        &self,
        key: &str,
        mut content: Pin<Box<dyn Stream<Item = Result<Bytes, ObjectStoreError>> + Send>>,
    ) -> Result<u64, ObjectStoreError>;

    /// Moves an object to a new key, replacing anything already there.
    async fn rename(&self, from: &str, to: &str) -> Result<(), ObjectStoreError>;

    #[allow(dead_code)]
    async fn delete(&self, key: &str) -> Result<(), ObjectStoreError>;

    /// Every key that starts with `prefix`, which has to be empty or end in `/`. Uploads that haven't finished aren't
    /// included.
    async fn list(&self, prefix: &str) -> Result<Vec<String>, ObjectStoreError>;

    /// Deletes everything that starts with `prefix`, which has to end in `/`. Unlike deleting what `list` returns, this
    /// also gets what's left of uploads that never finished, so nothing can be uploading there.
    async fn delete_prefix(&self, prefix: &str) -> Result<(), ObjectStoreError>;

    /// The total space the store has, in bytes, or `None` for stores that don't have a fixed size, like a bucket
    /// that just keeps billing. Asked on every upload, so a store that grows is picked up without a restart.
    async fn capacity(&self) -> Result<Option<u64>, ObjectStoreError>;
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq, Display, EnumString)]
#[serde(rename_all = "snake_case")] // This handles case insensitivity during deserialization
pub enum Engine {
    #[default]
    Filesystem,
}

pub async fn new(
    config: &crate::conf::api::ObjectStore,
) -> Result<Box<dyn ObjectStore>, ObjectStoreError> {
    if config.pipeline_max_size == SizeLimit::Auto {
        return Err(ObjectStoreError::FailedPrecondition(
            "'object_store.pipeline_max_size' can't be 'auto'; set a size like '20gb' or 'unlimited'".into(),
        ));
    }

    #[allow(clippy::match_single_binding)]
    match config.engine {
        Engine::Filesystem => {
            if config.filesystem.is_none() {
                return Err(ObjectStoreError::FailedPrecondition(
                    "Filesystem engine settings not found in config".into(),
                ));
            }

            let engine = filesystem::Engine::new(&config.clone().filesystem.unwrap()).await;
            Ok(Box::new(engine))
        }
    }
}
