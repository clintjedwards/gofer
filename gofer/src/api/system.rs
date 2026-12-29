use super::permissioning::{Action, GlobalResource, Requirement};
use crate::api::{
    ApiState, BUILD_COMMIT, BUILD_SEMVER, PreflightOptions, epoch_milli, extensions, objects, runs,
    storage,
};
use crate::conf::api::{ApiConfig, DEFAULT_SECRET_ENCRYPTION_KEY};
use crate::http_error;
use anyhow::Result;
use dropshot::{HttpError, HttpResponseOk, RequestContext, TypedBody, endpoint};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tracing::info;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GetSystemMetadataResponse {
    /// The commit of the current build.
    pub commit: String,

    /// The semver version of the current build.
    pub semver: String,

    /// Whether Gofer is starting new runs. While it isn't, new runs are refused and queued ones wait.
    pub accepting_runs: bool,
}

/// Describe current system meta-information.
///
/// Return a number of internal metadata about the Gofer service itself.
#[endpoint(
    method = GET,
    path = "/api/system/metadata",
    tags = ["System"],
)]
pub async fn get_system_metadata(
    rqctx: RequestContext<Arc<ApiState>>,
) -> Result<HttpResponseOk<GetSystemMetadataResponse>, HttpError> {
    let api_state = rqctx.context();
    let _req_metadata = api_state
        .preflight_check(
            &rqctx,
            PreflightOptions {
                bypass_auth: true, // Anyone can query for the version/commit of the system.
                admin_only: false,
                allow_anonymous: false,
                requires: Requirement::Global(GlobalResource::System),
                action: Action::Read,
            },
        )
        .await?;

    let resp = GetSystemMetadataResponse {
        commit: BUILD_COMMIT.to_string(),
        semver: BUILD_SEMVER.to_string(),
        accepting_runs: !api_state
            .ignore_pipeline_run_events
            .load(std::sync::atomic::Ordering::Relaxed),
    };
    Ok(HttpResponseOk(resp))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
/// System preferences
#[allow(dead_code)]
pub struct System {
    pub bootstrap_token_created: bool,
    pub ignore_pipeline_run_events: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GetSystemPreferencesResponse {
    pub bootstrap_token_created: bool,
    pub ignore_pipeline_run_events: bool,
}

/// Get system parameters.
#[endpoint(
    method = GET,
    path = "/api/system",
    tags = ["System"],
)]
pub async fn get_system_preferences(
    rqctx: RequestContext<Arc<ApiState>>,
) -> Result<HttpResponseOk<GetSystemPreferencesResponse>, HttpError> {
    let api_state = rqctx.context();
    let _req_metadata = api_state
        .preflight_check(
            &rqctx,
            PreflightOptions {
                bypass_auth: false,
                admin_only: true,
                allow_anonymous: false,
                requires: Requirement::Global(GlobalResource::System),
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

    let system_preferences = match storage::system::get_system_parameters(&mut conn).await {
        Ok(perf) => perf,
        Err(e) => match e {
            storage::StorageError::NotFound => {
                return Err(HttpError::for_not_found(None, String::new()));
            }
            _ => {
                return Err(http_error!(
                    "Could not get objects from database",
                    hyper::StatusCode::INTERNAL_SERVER_ERROR,
                    rqctx.request_id.clone(),
                    Some(e.into())
                ));
            }
        },
    };

    let resp = GetSystemPreferencesResponse {
        bootstrap_token_created: system_preferences.bootstrap_token_created,
        ignore_pipeline_run_events: system_preferences.ignore_pipeline_run_events,
    };
    Ok(HttpResponseOk(resp))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ObjectStoreUsage {
    /// Bytes taken up by every pipeline's and extension's objects.
    pub used_bytes: u64,

    /// The most objects can take up together, in bytes. Missing when there's no limit.
    pub limit_bytes: Option<u64>,

    /// The server's `object_store.max_size` setting, which `limit_bytes` is worked out from.
    pub max_size: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StorageUsage {
    pub object_store: ObjectStoreUsage,

    /// Bytes taken up by the images tasks and extensions run as. Pipelines and extensions share image layers, so
    /// each layer counts once.
    pub images_bytes: u64,

    /// Size of Gofer's main and events databases, including their write-ahead logs.
    pub database_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunCounts {
    /// Every run Gofer has a record of.
    pub total: u64,

    pub running: u64,

    /// Runs waiting for a free slot.
    pub queued: u64,

    /// The most runs that can be in progress at once across Gofer, from `api.global_run_concurrency_limit`. 0 is
    /// unlimited.
    pub global_limit: u64,

    /// Runs that finished in the last 24 hours, by how they went.
    pub successful_last_day: u64,
    pub failed_last_day: u64,
    pub cancelled_last_day: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PipelineCounts {
    pub total: u64,
    pub disabled: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExtensionSummary {
    pub id: String,
    pub state: extensions::State,

    /// Why the extension is in its current state; set when it failed to start or was stopped.
    pub state_reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GetSystemStatusResponse {
    /// The semver version of the server.
    pub semver: String,

    /// The commit the server was built from.
    pub commit: String,

    /// When the server started, in epoch milliseconds.
    pub started: u64,

    /// Whether Gofer is starting new runs; false while `ignore_pipeline_run_events` is set in the system preferences.
    pub accepting_runs: bool,

    pub namespaces: u64,
    pub pipelines: PipelineCounts,
    pub runs: RunCounts,

    /// User tokens that can still be used; tokens Gofer makes for runs and extensions aren't counted.
    pub user_tokens: u64,

    /// Every installed extension, sorted by id.
    pub extensions: Vec<ExtensionSummary>,

    pub storage: StorageUsage,

    /// Server settings an operator probably didn't mean to leave on.
    pub warnings: Vec<String>,
}

/// Get an overview of how Gofer is doing.
///
/// Meant for operators: version, uptime, runs, extension health, disk use, and settings worth a second look.
#[endpoint(
    method = GET,
    path = "/api/system/status",
    tags = ["System"],
)]
pub async fn get_system_status(
    rqctx: RequestContext<Arc<ApiState>>,
) -> Result<HttpResponseOk<GetSystemStatusResponse>, HttpError> {
    let api_state = rqctx.context();
    let _req_metadata = api_state
        .preflight_check(
            &rqctx,
            PreflightOptions {
                bypass_auth: false,
                admin_only: true,
                allow_anonymous: false,
                requires: Requirement::Global(GlobalResource::System),
                action: Action::Read,
            },
        )
        .await?;

    let mut conn = api_state.storage.read_conn().await.map_err(|e| {
        http_error!(
            "Could not open connection to database",
            hyper::StatusCode::INTERNAL_SERVER_ERROR,
            rqctx.request_id.clone(),
            Some(e.into())
        )
    })?;

    let used_bytes = objects::object_store_usage(&mut conn).await.map_err(|e| {
        http_error!(
            "Could not get object store usage from database",
            hyper::StatusCode::INTERNAL_SERVER_ERROR,
            rqctx.request_id.clone(),
            Some(e.into())
        )
    })?;

    let limit_bytes = objects::object_store_limit(api_state).await.map_err(|e| {
        http_error!(
            "Could not work out the object store's size limit",
            hyper::StatusCode::INTERNAL_SERVER_ERROR,
            rqctx.request_id.clone(),
            Some(e.into())
        )
    })?;

    let now = epoch_milli();
    let counts = storage::system::get_counts(&mut conn, now, now.saturating_sub(DAY_MILLIS))
        .await
        .map_err(|e| {
            http_error!(
                "Could not get counts from database",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(e.into())
            )
        })?;

    let storage_path = &api_state.config.server.storage_path;
    let mut database_bytes = 0;
    for path in [storage_path.clone(), storage::events_path(storage_path)] {
        database_bytes += database_size(&path).await.map_err(|e| {
            http_error!(
                "Could not read the size of the database",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(e.into())
            )
        })?;
    }

    let mut extensions: Vec<ExtensionSummary> = api_state
        .extensions
        .iter()
        .map(|extension| ExtensionSummary {
            id: extension.key().clone(),
            state: extension.state.clone(),
            state_reason: extension.state_reason.clone(),
        })
        .collect();
    extensions.sort_by(|a, b| a.id.cmp(&b.id));

    // Counts can't be negative, so these casts never lose anything.
    let count = |value: i64| value.max(0) as u64;

    Ok(HttpResponseOk(GetSystemStatusResponse {
        semver: BUILD_SEMVER.to_string(),
        commit: BUILD_COMMIT.to_string(),
        started: api_state.started,
        accepting_runs: !api_state
            .ignore_pipeline_run_events
            .load(std::sync::atomic::Ordering::Relaxed),
        namespaces: count(counts.namespaces),
        pipelines: PipelineCounts {
            total: count(counts.pipelines),
            disabled: count(counts.disabled_pipelines),
        },
        runs: RunCounts {
            total: count(counts.runs),
            running: count(counts.running_runs),
            queued: count(counts.queued_runs),
            global_limit: api_state.config.api.global_run_concurrency_limit,
            successful_last_day: count(counts.successful_runs_since),
            failed_last_day: count(counts.failed_runs_since),
            cancelled_last_day: count(counts.cancelled_runs_since),
        },
        user_tokens: count(counts.user_tokens),
        extensions,
        storage: StorageUsage {
            object_store: ObjectStoreUsage {
                used_bytes,
                limit_bytes,
                max_size: api_state.config.object_store.max_size.to_string(),
            },
            images_bytes: count(counts.image_bytes),
            database_bytes,
        },
        warnings: config_warnings(&api_state.config),
    }))
}

const DAY_MILLIS: u64 = 24 * 60 * 60 * 1000;

/// A database file plus the write-ahead log SQLite keeps next to it. Between checkpoints the log can grow well past
/// the database itself, so leaving it out would undercount.
async fn database_size(path: &str) -> std::io::Result<u64> {
    let mut total = 0;

    for file in [path.to_string(), format!("{path}-wal")] {
        match tokio::fs::metadata(&file).await {
            Ok(metadata) => total += metadata.len(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }

    Ok(total)
}

/// Settings that are fine while developing but easy to carry into a real install by accident.
fn config_warnings(config: &ApiConfig) -> Vec<String> {
    let mut warnings = vec![];

    if config.development.bypass_auth {
        warnings.push(
            "Authentication is off ('development.bypass_auth'); anyone who can reach Gofer can do anything".into(),
        );
    }

    if !config.server.use_tls {
        warnings.push(
            "TLS is off ('server.use_tls'); make sure something in front of Gofer, like a proxy, handles it".into(),
        );
    } else if config.development.use_included_certs {
        warnings.push(
            "Gofer is serving the localhost certificates it ships with ('development.use_included_certs')".into(),
        );
    }

    if let Some(sqlite) = &config.secret_store.sqlite
        && sqlite.encryption_key == DEFAULT_SECRET_ENCRYPTION_KEY
    {
        warnings.push(
            "Secrets are encrypted with the default key ('secret_store.sqlite.encryption_key'), which anyone can \
             look up"
                .into(),
        );
    }

    warnings
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ListActiveRunsResponse {
    /// Every run in progress across all namespaces and pipelines.
    pub running: Vec<runs::Run>,

    /// Runs waiting in the queue.
    pub queued: u64,
}

/// List the runs in progress across all of Gofer.
///
/// Meant for operators, like `gofer service drain` waiting for runs to finish before Gofer is stopped.
#[endpoint(
    method = GET,
    path = "/api/system/runs",
    tags = ["System"],
)]
pub async fn list_active_runs(
    rqctx: RequestContext<Arc<ApiState>>,
) -> Result<HttpResponseOk<ListActiveRunsResponse>, HttpError> {
    let api_state = rqctx.context();
    let _req_metadata = api_state
        .preflight_check(
            &rqctx,
            PreflightOptions {
                bypass_auth: false,
                admin_only: true,
                allow_anonymous: false,
                requires: Requirement::Global(GlobalResource::System),
                action: Action::Read,
            },
        )
        .await?;

    let mut conn = api_state.storage.read_conn().await.map_err(|e| {
        http_error!(
            "Could not open connection to database",
            hyper::StatusCode::INTERNAL_SERVER_ERROR,
            rqctx.request_id.clone(),
            Some(e.into())
        )
    })?;

    let mut stored_runs = vec![];
    let page_size = 100;
    loop {
        let page = storage::runs::list_running(&mut conn, stored_runs.len() as i64, page_size)
            .await
            .map_err(|e| {
                http_error!(
                    "Could not list running runs from database",
                    hyper::StatusCode::INTERNAL_SERVER_ERROR,
                    rqctx.request_id.clone(),
                    Some(e.into())
                )
            })?;

        let last_page = (page.len() as i64) < page_size;
        stored_runs.extend(page);

        if last_page {
            break;
        }
    }

    let mut running = vec![];
    for stored_run in stored_runs {
        let run = runs::Run::try_from(stored_run).map_err(|e| {
            http_error!(
                "Could not parse run from database",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(e.into())
            )
        })?;
        running.push(run);
    }

    let queued = storage::runs::count_queued(&mut conn).await.map_err(|e| {
        http_error!(
            "Could not count queued runs from database",
            hyper::StatusCode::INTERNAL_SERVER_ERROR,
            rqctx.request_id.clone(),
            Some(e.into())
        )
    })?;

    Ok(HttpResponseOk(ListActiveRunsResponse {
        running,
        queued: queued.max(0) as u64,
    }))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UpdateSystemPreferencesRequest {
    pub ignore_pipeline_run_events: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UpdateSystemPreferencesResponse {}

/// Update system parameters.
#[endpoint(
    method = PATCH,
    path = "/api/system",
    tags = ["System"],
)]
pub async fn update_system_preferences(
    rqctx: RequestContext<Arc<ApiState>>,
    body: TypedBody<UpdateSystemPreferencesRequest>,
) -> Result<HttpResponseOk<UpdateSystemPreferencesResponse>, HttpError> {
    let api_state = rqctx.context();
    let body = body.into_inner();
    let _req_metadata = api_state
        .preflight_check(
            &rqctx,
            PreflightOptions {
                bypass_auth: false,
                admin_only: true,
                allow_anonymous: false,
                requires: Requirement::Global(GlobalResource::System),
                action: Action::Write,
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
        storage::system::update_system_parameters(&mut conn, None, body.ignore_pipeline_run_events)
            .await
    {
        match e {
            storage::StorageError::NotFound => {
                return Err(HttpError::for_not_found(
                    None,
                    "Extension entry for id given does not exist".into(),
                ));
            }
            storage::StorageError::NoFieldsUpdated => {}
            _ => {
                return Err(http_error!(
                    "Could not update object in database",
                    hyper::StatusCode::INTERNAL_SERVER_ERROR,
                    rqctx.request_id.clone(),
                    Some(e.into())
                ));
            }
        }
    };

    // This is set while we still hold the write connection; the dispatcher's comment on its own check explains why.
    if let Some(value) = body.ignore_pipeline_run_events {
        let was = api_state
            .ignore_pipeline_run_events
            .swap(value, std::sync::atomic::Ordering::SeqCst);

        if value && !was {
            info!(
                "Gofer drained; new runs are refused and queued runs are held until it's undrained"
            );
        }

        // Queued runs were held while Gofer was drained, so they can start now.
        if !value {
            if was {
                info!("Gofer undrained; accepting new runs and starting queued ones");
            }
            api_state.orchestrator.notify_dispatcher();
        }
    }

    drop(conn);

    Ok(HttpResponseOk(UpdateSystemPreferencesResponse {}))
}
