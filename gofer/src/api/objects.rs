use super::permissioning::{Action, ExtensionResource, NamespaceResource, Requirement};
use crate::{
    api::{ApiState, PreflightOptions, ensure_pipeline_exists, epoch_milli, is_valid_store_key},
    conf::size::{SizeLimit, format_bytes},
    http_error,
    object_store::{self, ObjectStoreError},
    storage,
};
use anyhow::{Context, Result};
use bytes::Bytes;
use dropshot::{
    Body, ClientErrorStatusCode, FreeformBody, HttpError, HttpResponseCreated, HttpResponseDeleted,
    HttpResponseOk, Path, Query, RequestContext, StreamingBody, endpoint,
};
use futures::{StreamExt, TryFutureExt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sqlx::SqliteConnection;
use std::sync::Arc;
use tracing::error;

const LARGE_REQUEST_BODY_MAX_BYTES: usize = 50 * 1_000_000_000; // 50GB

// Every object type shares one store, so keys start with their type and use `/` as the separator. Ids and keys
// can't contain `/`, so two different objects can never map to the same store key.

pub fn pipeline_object_store_key(namespace_id: &str, pipeline_id: &str, key: &str) -> String {
    format!("pipeline/{namespace_id}/{pipeline_id}/{key}")
}

pub fn extension_object_store_key(extension_id: &str, key: &str) -> String {
    format!("extension/{extension_id}/{key}")
}

/// Where uploads are kept until they're known to fit. Emptied when Gofer starts, since anything still there then was
/// cut off by a crash.
pub const STAGING_PREFIX: &str = "staging/";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PipelineObjectPathArgsRoot {
    /// The unique identifier for the target namespace.
    pub namespace_id: String,

    /// The unique identifier for the target pipeline.
    pub pipeline_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PipelineObjectPathArgs {
    /// The unique identifier for the target namespace.
    pub namespace_id: String,

    /// The unique identifier for the target pipeline.
    pub pipeline_id: String,

    /// The unique identifier for the target object.
    pub key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExtensionObjectPathArgsRoot {
    /// The unique identifier for the target extension.
    pub extension_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExtensionObjectPathArgs {
    /// The unique identifier for the target extension.
    pub extension_id: String,

    /// The unique identifier for the target object.
    pub key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
pub struct Object {
    /// The identifier for the object value.
    pub key: String,

    /// How big the object is, in bytes.
    pub size: u64,

    /// Time in epoch milliseconds that this object was registered.
    pub created: u64,
}

impl TryFrom<storage::object_store_pipeline_keys::ObjectStorePipelineKey> for Object {
    type Error = anyhow::Error;

    fn try_from(
        value: storage::object_store_pipeline_keys::ObjectStorePipelineKey,
    ) -> Result<Self> {
        let created = value.created.parse::<u64>().with_context(|| {
            format!(
                "Could not parse field 'created' from storage value '{}'",
                value.created
            )
        })?;

        Ok(Object {
            key: value.key,
            size: value.size.try_into().unwrap_or_default(),
            created,
        })
    }
}

impl TryFrom<storage::object_store_extension_keys::ObjectStoreExtensionKey> for Object {
    type Error = anyhow::Error;

    fn try_from(
        value: storage::object_store_extension_keys::ObjectStoreExtensionKey,
    ) -> Result<Self> {
        let created = value.created.parse::<u64>().with_context(|| {
            format!(
                "Could not parse field 'created' from storage value '{}'",
                value.created
            )
        })?;

        Ok(Object {
            key: value.key,
            size: value.size.try_into().unwrap_or_default(),
            created,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ListPipelineObjectsResponse {
    /// A list of all pipeline objects.
    pub objects: Vec<Object>,
}

/// List all pipeline objects.
#[endpoint(
    method = GET,
    path = "/api/namespaces/{namespace_id}/pipelines/{pipeline_id}/objects",
    tags = ["Objects"],
)]
pub async fn list_pipeline_objects(
    rqctx: RequestContext<Arc<ApiState>>,
    path_params: Path<PipelineObjectPathArgsRoot>,
) -> Result<HttpResponseOk<ListPipelineObjectsResponse>, HttpError> {
    let api_state = rqctx.context();
    let path = path_params.into_inner();
    let _req_metadata = api_state
        .preflight_check(
            &rqctx,
            PreflightOptions {
                bypass_auth: false,
                allow_anonymous: false,
                admin_only: false,
                requires: Requirement::pipeline(
                    &path.namespace_id,
                    &path.pipeline_id,
                    NamespaceResource::Objects,
                ),
                action: Action::Read,
            },
        )
        .await?;

    let mut conn = match api_state.storage.read_conn().await {
        Ok(conn) => conn,
        Err(e) => {
            return Err(http_error!(
                "Could not open connection to database",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id,
                Some(e.into())
            ));
        }
    };

    ensure_pipeline_exists(
        &mut conn,
        &rqctx.request_id,
        &path.namespace_id,
        &path.pipeline_id,
    )
    .await?;

    let storage_objects = match storage::object_store_pipeline_keys::list(
        &mut conn,
        &path.namespace_id,
        &path.pipeline_id,
    )
    .await
    {
        Ok(objects) => objects,
        Err(e) => {
            return Err(http_error!(
                "Could not get objects from database",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(e.into())
            ));
        }
    };

    let mut objects: Vec<Object> = vec![];

    for storage_object in storage_objects {
        let object = Object::try_from(storage_object).map_err(|e| {
            http_error!(
                "Could not parse object from database",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(e.into())
            )
        })?;

        objects.push(object);
    }

    let resp = ListPipelineObjectsResponse { objects };
    Ok(HttpResponseOk(resp))
}

/// Get pipeline object by key.
#[endpoint(
    method = GET,
    path = "/api/namespaces/{namespace_id}/pipelines/{pipeline_id}/objects/{key}",
    tags = ["Objects"],
)]
pub async fn get_pipeline_object(
    rqctx: RequestContext<Arc<ApiState>>,
    path_params: Path<PipelineObjectPathArgs>,
) -> Result<HttpResponseOk<FreeformBody>, HttpError> {
    let api_state = rqctx.context();
    let path = path_params.into_inner();
    let _req_metadata = api_state
        .preflight_check(
            &rqctx,
            PreflightOptions {
                allow_anonymous: false,
                bypass_auth: false,
                admin_only: false,
                requires: Requirement::pipeline(
                    &path.namespace_id,
                    &path.pipeline_id,
                    NamespaceResource::Objects,
                ),
                action: Action::Read,
            },
        )
        .await?;

    let mut object_stream = api_state
        .object_store
        .get_stream(&pipeline_object_store_key(
            &path.namespace_id,
            &path.pipeline_id,
            &path.key,
        ))
        .map_err(|err| {
            if err == object_store::ObjectStoreError::NotFound {
                return HttpError::for_not_found(None, "Object not found".into());
            };

            http_error!(
                "Could not get object from store",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(err.into())
            )
        })
        .await?;

    // I'm not quite sure how to solve the problem that the stream itself is send only but the dropshot body
    // requires that it be sync + send.
    // To mitigate this I'm going to instead use an intermediate channel to use as the output end for our
    // stream.
    let (tx, rx) = tokio::sync::mpsc::channel(3);

    // The errors here are http_error but they never actually get back to the main thread, so maybe it's better
    // we remove that. For now we'll keep it since http_error allows us to log internally.
    tokio::spawn(async move {
        while let Some(chunk) = object_stream.next().await {
            let chunk = match chunk {
                Ok(chunk) => chunk,
                Err(e) => {
                    return Err(http_error!(
                        "Error reading object chunk",
                        hyper::StatusCode::INTERNAL_SERVER_ERROR,
                        rqctx.request_id.clone(),
                        Some(e.into())
                    ));
                }
            };

            if let Err(e) = tx.send(chunk).await {
                return Err(http_error!(
                    "Internal error sending chunks",
                    hyper::StatusCode::INTERNAL_SERVER_ERROR,
                    rqctx.request_id.clone(),
                    Some(e.into())
                ));
            };
        }

        Ok(())
    });

    // This incantation is also very confusing but all we're doing is massaging the stream type into a type that can
    // actually be used by dropshot. This requires meeting the requirements of `http_body::Body`.
    let stream_body_test = tokio_stream::wrappers::ReceiverStream::new(rx).map(|chunk| {
        Ok::<hyper::body::Frame<Bytes>, std::convert::Infallible>(hyper::body::Frame::data(chunk))
    });

    let stream_body = http_body_util::StreamBody::new(stream_body_test);

    Ok(HttpResponseOk(FreeformBody(Body::wrap(stream_body))))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PutPipelineObjectResponse {
    /// Information about the object created.
    pub object: Object,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PutPipelineObjectParams {
    /// Overwrite a value of a object if it already exists.
    #[serde(default)]
    pub force: bool,
}

/// Insert a new object into the pipeline object store.
#[endpoint(
    method = POST,
    path = "/api/namespaces/{namespace_id}/pipelines/{pipeline_id}/objects/{key}",
    tags = ["Objects"],
    request_body_max_bytes = LARGE_REQUEST_BODY_MAX_BYTES,
)]
pub async fn put_pipeline_object(
    rqctx: RequestContext<Arc<ApiState>>,
    path_params: Path<PipelineObjectPathArgs>,
    query_params: Query<PutPipelineObjectParams>,
    body: StreamingBody,
) -> Result<HttpResponseCreated<PutPipelineObjectResponse>, HttpError> {
    let api_state = rqctx.context();
    let path = path_params.into_inner();
    let query = query_params.into_inner();
    let _req_metadata = api_state
        .preflight_check(
            &rqctx,
            PreflightOptions {
                bypass_auth: false,
                admin_only: false,
                allow_anonymous: false,
                requires: Requirement::pipeline(
                    &path.namespace_id,
                    &path.pipeline_id,
                    NamespaceResource::Objects,
                ),
                action: Action::Write,
            },
        )
        .await?;

    // Check the pipeline exists before uploading, otherwise the object lands in the store and only fails at the
    // database insert, leaving it orphaned.
    {
        let mut conn = api_state.storage.read_conn().await.map_err(|e| {
            http_error!(
                "Could not open connection to database",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(e.into())
            )
        })?;

        ensure_pipeline_exists(
            &mut conn,
            &rqctx.request_id,
            &path.namespace_id,
            &path.pipeline_id,
        )
        .await?;
    }

    let object = store_object(
        &rqctx,
        ObjectOwner::Pipeline {
            namespace_id: &path.namespace_id,
            pipeline_id: &path.pipeline_id,
        },
        &path.key,
        query.force,
        body,
    )
    .await?;

    Ok(HttpResponseCreated(PutPipelineObjectResponse { object }))
}

/// Who an object belongs to. Pipeline and extension objects are stored and limited the same way apart from this.
enum ObjectOwner<'a> {
    Pipeline {
        namespace_id: &'a str,
        pipeline_id: &'a str,
    },
    Extension {
        extension_id: &'a str,
    },
}

impl ObjectOwner<'_> {
    fn store_key(&self, key: &str) -> String {
        match self {
            ObjectOwner::Pipeline {
                namespace_id,
                pipeline_id,
            } => pipeline_object_store_key(namespace_id, pipeline_id, key),
            ObjectOwner::Extension { extension_id } => {
                extension_object_store_key(extension_id, key)
            }
        }
    }

    /// The size of the object already stored under `key`, if there is one.
    async fn existing_size(
        &self,
        conn: &mut SqliteConnection,
        key: &str,
    ) -> Result<Option<u64>, storage::StorageError> {
        let size = match self {
            ObjectOwner::Pipeline {
                namespace_id,
                pipeline_id,
            } => storage::object_store_pipeline_keys::get(conn, namespace_id, pipeline_id, key)
                .await
                .map(|object| object.size),
            ObjectOwner::Extension { extension_id } => {
                storage::object_store_extension_keys::get(conn, extension_id, key)
                    .await
                    .map(|object| object.size)
            }
        };

        match size {
            Ok(size) => Ok(Some(size.try_into().unwrap_or_default())),
            Err(storage::StorageError::NotFound) => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn upsert(
        &self,
        conn: &mut SqliteConnection,
        object: &Object,
    ) -> Result<(), storage::StorageError> {
        let size = i64::try_from(object.size).unwrap_or(i64::MAX);

        match self {
            ObjectOwner::Pipeline {
                namespace_id,
                pipeline_id,
            } => {
                storage::object_store_pipeline_keys::upsert(
                    conn,
                    &storage::object_store_pipeline_keys::ObjectStorePipelineKey {
                        namespace_id: namespace_id.to_string(),
                        pipeline_id: pipeline_id.to_string(),
                        key: object.key.clone(),
                        size,
                        created: object.created.to_string(),
                    },
                )
                .await
            }
            ObjectOwner::Extension { extension_id } => {
                storage::object_store_extension_keys::upsert(
                    conn,
                    &storage::object_store_extension_keys::ObjectStoreExtensionKey {
                        extension_id: extension_id.to_string(),
                        key: object.key.clone(),
                        size,
                        created: object.created.to_string(),
                    },
                )
                .await
            }
        }
    }
}

/// How much of `object_store.max_size` the auto setting takes from the store's capacity. The rest is left for the
/// filesystem's own bookkeeping and whatever else shares the disk.
const AUTO_MAX_SIZE_PERCENT: u64 = 90;

/// The most space all objects can take up together, in bytes, or `None` when there's no limit. The capacity is
/// asked for every time, so a disk that's been grown counts without a restart.
pub async fn object_store_limit(api_state: &ApiState) -> Result<Option<u64>, ObjectStoreError> {
    match api_state.config.object_store.max_size {
        SizeLimit::Bytes(limit) => Ok(Some(limit)),
        SizeLimit::Unlimited => Ok(None),
        SizeLimit::Auto => Ok(api_state
            .object_store
            .capacity()
            .await?
            .map(|capacity| capacity / 100 * AUTO_MAX_SIZE_PERCENT)),
    }
}

/// How many bytes all pipeline and extension objects take up together.
pub async fn object_store_usage(conn: &mut SqliteConnection) -> Result<u64, storage::StorageError> {
    let pipelines = storage::object_store_pipeline_keys::total_size_all(conn).await?;
    let extensions = storage::object_store_extension_keys::total_size_all(conn).await?;

    Ok((pipelines + extensions).try_into().unwrap_or_default())
}

/// The tightest size limit an upload has to fit under.
struct Room {
    /// How big the upload can be, in bytes.
    left: u64,

    /// Which limit this is and how full it is, for telling the user why their upload was refused.
    description: String,
}

impl Room {
    fn too_large(&self) -> HttpError {
        HttpError::for_client_error(
            None,
            ClientErrorStatusCode::PAYLOAD_TOO_LARGE,
            format!(
                "{}; this upload is bigger than the {} left",
                self.description,
                format_bytes(self.left)
            ),
        )
    }
}

/// Works out how big an upload can be, or `None` when no limit applies. `replaced` is the size of the object the
/// upload overwrites, since that space is freed once it lands. Without that, re-uploading a cache that barely
/// changed would be refused once a pipeline got close to its limit.
async fn room_for_upload(
    api_state: &ApiState,
    conn: &mut SqliteConnection,
    owner: &ObjectOwner<'_>,
    replaced: u64,
) -> Result<Option<Room>> {
    let mut rooms = vec![];

    if let ObjectOwner::Pipeline {
        namespace_id,
        pipeline_id,
    } = owner
        && let SizeLimit::Bytes(limit) = api_state.config.object_store.pipeline_max_size
    {
        let used: u64 =
            storage::object_store_pipeline_keys::total_size(conn, namespace_id, pipeline_id)
                .await?
                .try_into()
                .unwrap_or_default();

        rooms.push(Room {
            left: limit.saturating_sub(used.saturating_sub(replaced)),
            description: format!(
                "Pipeline '{pipeline_id}' is using {} of its {} object limit",
                format_bytes(used),
                format_bytes(limit)
            ),
        });
    }

    if let Some(limit) = object_store_limit(api_state).await? {
        let used = object_store_usage(conn).await?;

        rooms.push(Room {
            left: limit.saturating_sub(used.saturating_sub(replaced)),
            description: format!(
                "Gofer's object store is using {} of its {} limit, set by the server's 'object_store.max_size'",
                format_bytes(used),
                format_bytes(limit)
            ),
        });
    }

    Ok(rooms.into_iter().min_by_key(|room| room.left))
}

/// Streams an upload into the object store and records it, refusing it if it would go over a size limit.
///
/// The upload is written to a staging key first and only moved to its real key once it's known to fit. Otherwise an
/// overwrite that turned out to be too big, or a client that disconnected halfway, would already have replaced the
/// object it was overwriting.
async fn store_object(
    rqctx: &RequestContext<Arc<ApiState>>,
    owner: ObjectOwner<'_>,
    key: &str,
    force: bool,
    body: StreamingBody,
) -> Result<Object, HttpError> {
    let api_state = rqctx.context();

    if let Err(e) = is_valid_store_key(key) {
        return Err(HttpError::for_bad_request(
            None,
            format!("'{key}' is not a valid key; {e}"),
        ));
    };

    // Checked before reading the body so an upload that can't be stored fails before the client sends something big.
    // This is only a first pass; `commit_object` checks again once the upload's size is known.
    let room = {
        let mut conn = api_state.storage.read_conn().await.map_err(|e| {
            http_error!(
                "Could not open connection to database",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(e.into())
            )
        })?;

        let existing = owner.existing_size(&mut conn, key).await.map_err(|e| {
            http_error!(
                "Could not get object from database",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(e.into())
            )
        })?;

        if existing.is_some() && !force {
            return Err(HttpError::for_bad_request(
                None,
                format!("Object '{key}' already exists; pass 'force' to replace it"),
            ));
        }

        room_for_upload(api_state, &mut conn, &owner, existing.unwrap_or(0))
            .await
            .map_err(|e| {
                http_error!(
                    "Could not work out how much space is left for objects",
                    hyper::StatusCode::INTERNAL_SERVER_ERROR,
                    rqctx.request_id.clone(),
                    Some(e.into())
                )
            })?
    };

    // Stops the upload as soon as it goes over the space left, so a client sending far too much isn't read to the
    // end first.
    let left = room.as_ref().map(|room| room.left);
    let mut received: u64 = 0;
    let content = body.into_stream().map(move |chunk| {
        let chunk =
            chunk.map_err(|e| ObjectStoreError::Internal(format!("Could not read upload; {e}")))?;

        received += chunk.len() as u64;
        if left.is_some_and(|left| received > left) {
            return Err(ObjectStoreError::TooLarge);
        }

        Ok(chunk)
    });

    let staging_key = format!("{STAGING_PREFIX}{}", uuid::Uuid::now_v7().simple());

    let size = match api_state
        .object_store
        .put_stream(&staging_key, Box::pin(content))
        .await
    {
        Ok(size) => size,
        Err(e) => {
            if let (ObjectStoreError::TooLarge, Some(room)) = (&e, &room) {
                return Err(room.too_large());
            }

            return Err(http_error!(
                "Could not successfully upload object; Object store reported errors",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(e.into())
            ));
        }
    };

    let result = commit_object(rqctx, &owner, key, force, &staging_key, size).await;

    // Once the upload has been moved into place this finds nothing, which is fine.
    if result.is_err()
        && let Err(e) = api_state.object_store.delete(&staging_key).await
        && e != ObjectStoreError::NotFound
    {
        error!(key = staging_key, error = %e, "Could not delete staged object upload");
    }

    result
}

/// Moves a staged upload into place and records it, if it still fits.
///
/// The limits are checked again here because other uploads may have landed while this one was streaming. There's
/// only one write connection, so holding it from the check through recording the object means no other upload can
/// take the same space in between.
async fn commit_object(
    rqctx: &RequestContext<Arc<ApiState>>,
    owner: &ObjectOwner<'_>,
    key: &str,
    force: bool,
    staging_key: &str,
    size: u64,
) -> Result<Object, HttpError> {
    let api_state = rqctx.context();

    let mut conn = api_state.storage.write_conn().await.map_err(|e| {
        http_error!(
            "Could not open connection to database",
            hyper::StatusCode::INTERNAL_SERVER_ERROR,
            rqctx.request_id.clone(),
            Some(e.into())
        )
    })?;

    let existing = owner.existing_size(&mut conn, key).await.map_err(|e| {
        http_error!(
            "Could not get object from database",
            hyper::StatusCode::INTERNAL_SERVER_ERROR,
            rqctx.request_id.clone(),
            Some(e.into())
        )
    })?;

    // Another upload stored this key while ours was streaming.
    if existing.is_some() && !force {
        return Err(HttpError::for_client_error(
            None,
            ClientErrorStatusCode::CONFLICT,
            "object entry already exists".into(),
        ));
    }

    let room = room_for_upload(api_state, &mut conn, owner, existing.unwrap_or(0))
        .await
        .map_err(|e| {
            http_error!(
                "Could not work out how much space is left for objects",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(e.into())
            )
        })?;

    if let Some(room) = room
        && size > room.left
    {
        return Err(room.too_large());
    }

    api_state
        .object_store
        .rename(staging_key, &owner.store_key(key))
        .await
        .map_err(|e| {
            http_error!(
                "Could not move uploaded object into place",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(e.into())
            )
        })?;

    let object = Object {
        key: key.into(),
        size,
        created: epoch_milli(),
    };

    owner.upsert(&mut conn, &object).await.map_err(|e| {
        http_error!(
            "Could not insert object into database",
            hyper::StatusCode::INTERNAL_SERVER_ERROR,
            rqctx.request_id.clone(),
            Some(e.into())
        )
    })?;

    Ok(object)
}

/// Delete pipeline object by key.
#[endpoint(
    method = DELETE,
    path = "/api/namespaces/{namespace_id}/pipelines/{pipeline_id}/objects/{key}",
    tags = ["Objects"],
)]
pub async fn delete_pipeline_object(
    rqctx: RequestContext<Arc<ApiState>>,
    path_params: Path<PipelineObjectPathArgs>,
) -> Result<HttpResponseDeleted, HttpError> {
    let api_state = rqctx.context();
    let path = path_params.into_inner();
    let _req_metadata = api_state
        .preflight_check(
            &rqctx,
            PreflightOptions {
                bypass_auth: false,
                admin_only: false,
                allow_anonymous: false,
                requires: Requirement::pipeline(
                    &path.namespace_id,
                    &path.pipeline_id,
                    NamespaceResource::Objects,
                ),
                action: Action::Delete,
            },
        )
        .await?;

    let mut conn = match api_state.storage.write_conn().await {
        Ok(conn) => conn,
        Err(e) => {
            return Err(http_error!(
                "Could not open connection to database",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id,
                Some(e.into())
            ));
        }
    };

    if let Err(e) = storage::object_store_pipeline_keys::delete(
        &mut conn,
        &path.namespace_id,
        &path.pipeline_id,
        &path.key,
    )
    .await
    {
        match e {
            storage::StorageError::NotFound => {
                return Err(HttpError::for_client_error(
                    None,
                    ClientErrorStatusCode::NOT_FOUND,
                    "object for key given does not exist".into(),
                ));
            }
            _ => {
                return Err(http_error!(
                    "Could not delete object from database",
                    hyper::StatusCode::INTERNAL_SERVER_ERROR,
                    rqctx.request_id.clone(),
                    Some(e.into())
                ));
            }
        }
    };

    if let Err(e) = api_state
        .object_store
        .delete(&pipeline_object_store_key(
            &path.namespace_id,
            &path.pipeline_id,
            &path.key,
        ))
        .await
    {
        return Err(http_error!(
            "Could not delete object from store",
            hyper::StatusCode::INTERNAL_SERVER_ERROR,
            rqctx.request_id.clone(),
            Some(e.into())
        ));
    };

    Ok(HttpResponseDeleted())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ListExtensionObjectsResponse {
    /// A list of all extension objects.
    pub objects: Vec<Object>,
}

/// List all extension objects.
#[endpoint(
    method = GET,
    path = "/api/extensions/{extension_id}/objects",
    tags = ["Objects"],
)]
pub async fn list_extension_objects(
    rqctx: RequestContext<Arc<ApiState>>,
    path_params: Path<ExtensionObjectPathArgsRoot>,
) -> Result<HttpResponseOk<ListExtensionObjectsResponse>, HttpError> {
    let api_state = rqctx.context();
    let path = path_params.into_inner();
    let _req_metadata = api_state
        .preflight_check(
            &rqctx,
            PreflightOptions {
                bypass_auth: false,
                admin_only: false,
                allow_anonymous: false,
                requires: Requirement::extension(&path.extension_id, ExtensionResource::Objects),
                action: Action::Read,
            },
        )
        .await?;

    let mut conn = match api_state.storage.read_conn().await {
        Ok(conn) => conn,
        Err(e) => {
            return Err(http_error!(
                "Could not open connection to database",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id,
                Some(e.into())
            ));
        }
    };

    let storage_objects =
        match storage::object_store_extension_keys::list(&mut conn, &path.extension_id).await {
            Ok(objects) => objects,
            Err(e) => {
                return Err(http_error!(
                    "Could not get objects from database",
                    hyper::StatusCode::INTERNAL_SERVER_ERROR,
                    rqctx.request_id.clone(),
                    Some(e.into())
                ));
            }
        };

    let mut objects: Vec<Object> = vec![];

    for storage_object in storage_objects {
        let object = Object::try_from(storage_object).map_err(|e| {
            http_error!(
                "Could not parse object from database",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(e.into())
            )
        })?;

        objects.push(object);
    }

    let resp = ListExtensionObjectsResponse { objects };
    Ok(HttpResponseOk(resp))
}

/// Get extension object by key.
#[endpoint(
    method = GET,
    path = "/api/extensions/{extension_id}/objects/{key}",
    tags = ["Objects"],
)]
pub async fn get_extension_object(
    rqctx: RequestContext<Arc<ApiState>>,
    path_params: Path<ExtensionObjectPathArgs>,
) -> Result<HttpResponseOk<FreeformBody>, HttpError> {
    let api_state = rqctx.context();
    let path = path_params.into_inner();
    let _req_metadata = api_state
        .preflight_check(
            &rqctx,
            PreflightOptions {
                bypass_auth: false,
                admin_only: false,
                allow_anonymous: false,
                requires: Requirement::extension(&path.extension_id, ExtensionResource::Objects),
                action: Action::Read,
            },
        )
        .await?;

    let mut object_stream = api_state
        .object_store
        .get_stream(&extension_object_store_key(&path.extension_id, &path.key))
        .map_err(|err| {
            if err == object_store::ObjectStoreError::NotFound {
                return HttpError::for_not_found(None, "Object not found".into());
            };

            http_error!(
                "Could not get object from store",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(err.into())
            )
        })
        .await?;

    // I'm not quite sure how to solve the problem that the stream itself is send only but the dropshot body
    // requires that it be sync + send.
    // To mitigate this I'm going to instead use an intermediate channel to use as the output end for our
    // stream.
    let (tx, rx) = tokio::sync::mpsc::channel(3);

    // The errors here are http_error but they never actually get back to the main thread, so maybe it's better
    // we remove that. For now we'll keep it since http_error allows us to log internally.
    tokio::spawn(async move {
        while let Some(chunk) = object_stream.next().await {
            let chunk = match chunk {
                Ok(chunk) => chunk,
                Err(e) => {
                    return Err(http_error!(
                        "Error reading object chunk",
                        hyper::StatusCode::INTERNAL_SERVER_ERROR,
                        rqctx.request_id.clone(),
                        Some(e.into())
                    ));
                }
            };

            if let Err(e) = tx.send(chunk).await {
                return Err(http_error!(
                    "Internal error sending chunks",
                    hyper::StatusCode::INTERNAL_SERVER_ERROR,
                    rqctx.request_id.clone(),
                    Some(e.into())
                ));
            };
        }

        Ok(())
    });

    // This incantation is also very confusing but all we're doing is massaging the stream type into a type that can
    // actually be used by dropshot. This requires meeting the requirements of `http_body::Body`.
    let stream_body_test = tokio_stream::wrappers::ReceiverStream::new(rx).map(|chunk| {
        Ok::<hyper::body::Frame<Bytes>, std::convert::Infallible>(hyper::body::Frame::data(chunk))
    });

    let stream_body = http_body_util::StreamBody::new(stream_body_test);

    Ok(HttpResponseOk(FreeformBody(Body::wrap(stream_body))))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PutExtensionObjectResponse {
    /// Information about the object created.
    pub object: Object,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PutExtensionObjectParams {
    /// Overwrite a value of a object if it already exists.
    pub force: bool,
}

/// Insert a new object into the extension object store.
#[endpoint(
    method = POST,
    path = "/api/extensions/{extension_id}/objects/{key}",
    tags = ["Objects"],
    request_body_max_bytes = LARGE_REQUEST_BODY_MAX_BYTES,
)]
pub async fn put_extension_object(
    rqctx: RequestContext<Arc<ApiState>>,
    path_params: Path<ExtensionObjectPathArgs>,
    query_params: Query<PutExtensionObjectParams>,
    body: StreamingBody,
) -> Result<HttpResponseCreated<PutExtensionObjectResponse>, HttpError> {
    let api_state = rqctx.context();
    let path = path_params.into_inner();
    let query = query_params.into_inner();
    let _req_metadata = api_state
        .preflight_check(
            &rqctx,
            PreflightOptions {
                bypass_auth: false,
                admin_only: false,
                allow_anonymous: false,
                requires: Requirement::extension(&path.extension_id, ExtensionResource::Objects),
                action: Action::Write,
            },
        )
        .await?;

    let object = store_object(
        &rqctx,
        ObjectOwner::Extension {
            extension_id: &path.extension_id,
        },
        &path.key,
        query.force,
        body,
    )
    .await?;

    Ok(HttpResponseCreated(PutExtensionObjectResponse { object }))
}

/// Delete extension object by key.
#[endpoint(
    method = DELETE,
    path = "/api/extensions/{extension_id}/objects/{key}",
    tags = ["Objects"],
)]
pub async fn delete_extension_object(
    rqctx: RequestContext<Arc<ApiState>>,
    path_params: Path<ExtensionObjectPathArgs>,
) -> Result<HttpResponseDeleted, HttpError> {
    let api_state = rqctx.context();
    let path = path_params.into_inner();
    let _req_metadata = api_state
        .preflight_check(
            &rqctx,
            PreflightOptions {
                bypass_auth: false,
                admin_only: false,
                allow_anonymous: false,
                requires: Requirement::extension(&path.extension_id, ExtensionResource::Objects),
                action: Action::Delete,
            },
        )
        .await?;

    let mut conn = match api_state.storage.write_conn().await {
        Ok(conn) => conn,
        Err(e) => {
            return Err(http_error!(
                "Could not open connection to database",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id,
                Some(e.into())
            ));
        }
    };

    if let Err(e) =
        storage::object_store_extension_keys::delete(&mut conn, &path.extension_id, &path.key).await
    {
        match e {
            storage::StorageError::NotFound => {
                return Err(HttpError::for_not_found(
                    None,
                    "object for key given does not exist".into(),
                ));
            }
            _ => {
                return Err(http_error!(
                    "Could not delete object from database",
                    hyper::StatusCode::INTERNAL_SERVER_ERROR,
                    rqctx.request_id.clone(),
                    Some(e.into())
                ));
            }
        }
    };

    if let Err(e) = api_state
        .object_store
        .delete(&extension_object_store_key(&path.extension_id, &path.key))
        .await
    {
        return Err(http_error!(
            "Could not delete object from store",
            hyper::StatusCode::INTERNAL_SERVER_ERROR,
            rqctx.request_id.clone(),
            Some(e.into())
        ));
    };

    Ok(HttpResponseDeleted())
}
