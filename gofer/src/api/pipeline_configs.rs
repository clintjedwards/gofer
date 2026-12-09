use super::permissioning::{
    Action, GlobalGrant, GlobalResource, Grants, NamespaceGrant, NamespaceResource, Requirement,
    Role,
};
use crate::{
    api::{
        ApiState, PreflightOptions, deployments, ensure_namespace_exists, ensure_pipeline_exists,
        epoch_milli, event_utils, generate_inject_api_token_role_id, image_retention, pipelines,
        tasks,
    },
    http_error,
    storage::{self, StorageError},
};
use anyhow::{Context, Result};
use chrono::{Datelike, NaiveDate};
use dropshot::{
    ClientErrorStatusCode, HttpError, HttpResponseCreated, HttpResponseDeleted, HttpResponseOk,
    Path, RequestContext, TypedBody, endpoint,
};
use gofer_sdk::config;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::{collections::HashMap, str::FromStr};
use strum::{Display, EnumString};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PipelineConfigPathArgsRoot {
    /// The unique identifier for the target namespace.
    pub namespace_id: String,

    /// The unique identifier for the target pipeline.
    pub pipeline_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PipelineConfigPathArgs {
    /// The unique identifier for the target namespace.
    pub namespace_id: String,

    /// The unique identifier for the target pipeline.
    pub pipeline_id: String,

    /// The version of the configuration you want to target. 0 means return the latest.
    pub version: i64,
}

#[derive(
    Debug, Clone, Display, Default, PartialEq, EnumString, Eq, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
#[strum(ascii_case_insensitive)]
pub enum ConfigState {
    #[default]
    Unknown,

    /// Has never been deployed.
    Unreleased,

    /// Currently deployed.
    Live,

    /// Has previously been deployed and is now defunct.
    Deprecated,
}

/// A representation of the user's configuration settings for a particular pipeline.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
pub struct Config {
    /// Unique identifier of the target namespace.
    pub namespace_id: String,

    /// Unique identifier of the target pipeline.
    pub pipeline_id: String,

    /// The iteration number for this pipeline's configs.
    pub version: u64,

    /// The amount of runs allowed to happen at any given time.
    pub parallelism: u64,

    /// When the pipeline is at its parallelism limit, a new run cancels the oldest one instead of waiting for it, so
    /// only the newest runs are kept.
    pub cancel_oldest_runs: bool,

    /// Other pipelines whose runs may start runs of this one, as `namespace/pipeline` patterns. Each half is a regex
    /// that has to match the whole id.
    pub allow_runs_from: Vec<String>,

    /// Days the pipeline doesn't run, as `MM/DD` or `MM/DD-MM/DD` with an optional weekday like `:thu`. Dates repeat
    /// every year and are in UTC.
    pub skip_dates: Vec<String>,

    /// Human readable name for pipeline.
    pub name: String,

    /// Description of pipeline's purpose and other details.
    pub description: String,

    /// Tasks associated with this pipeline.
    pub tasks: HashMap<String, tasks::Task>,

    /// The deployment state of the config. This is used to determine the state of this particular config and if it
    /// is currently being used or not.
    pub state: ConfigState,

    /// Time in epoch milliseconds when this pipeline config was registered.
    pub registered: u64,

    /// Time in epoch milliseconds when this pipeline config was not longer used.
    pub deprecated: u64,
}

impl Config {
    pub fn new(
        namespace_id: &str,
        pipeline_id: &str,
        version: u64,
        config: gofer_sdk::config::Pipeline,
    ) -> Result<Self> {
        Ok(Config {
            namespace_id: namespace_id.into(),
            pipeline_id: pipeline_id.into(),
            version,
            parallelism: config.parallelism.try_into()?,
            cancel_oldest_runs: config.cancel_oldest_runs,
            allow_runs_from: config.allow_runs_from,
            skip_dates: config.skip_dates,
            name: config.name,
            description: config.description.unwrap_or_default(),
            tasks: config
                .tasks
                .into_iter()
                .map(|task| Ok((task.id.clone(), tasks::Task::try_from(task)?)))
                .collect::<Result<_>>()?,
            state: ConfigState::Unreleased,
            registered: epoch_milli(),
            deprecated: 0,
        })
    }

    /// Whether runs of the given pipeline are allowed to start runs of this one.
    pub fn allows_runs_from(&self, namespace_id: &str, pipeline_id: &str) -> bool {
        self.allow_runs_from
            .iter()
            .any(|pattern| config::run_source_matches(pattern, namespace_id, pipeline_id))
    }

    /// The first of the config's skip dates that covers the given day, if any do.
    pub fn skip_date_on(&self, day: NaiveDate) -> Option<&str> {
        self.skip_dates
            .iter()
            .find(|skip_date| {
                config::skip_date_matches(
                    skip_date,
                    day.month(),
                    day.day(),
                    day.weekday().num_days_from_sunday(),
                )
            })
            .map(String::as_str)
    }
}

impl Config {
    pub fn to_storage(
        &self,
    ) -> Result<(
        storage::pipeline_configs::PipelineConfig,
        Vec<storage::tasks::Task>,
    )> {
        let allow_runs_from = serde_json::to_string(&self.allow_runs_from).with_context(|| {
            format!(
                "Could not parse field 'allow_runs_from' to storage value; '{:#?}'",
                self.allow_runs_from
            )
        })?;

        let skip_dates = serde_json::to_string(&self.skip_dates).with_context(|| {
            format!(
                "Could not parse field 'skip_dates' to storage value; '{:#?}'",
                self.skip_dates
            )
        })?;

        let config = storage::pipeline_configs::PipelineConfig {
            namespace_id: self.namespace_id.clone(),
            pipeline_id: self.pipeline_id.clone(),
            version: self.version.try_into()?,
            parallelism: self.parallelism.try_into()?,
            cancel_oldest_runs: self.cancel_oldest_runs,
            allow_runs_from,
            skip_dates,
            name: self.name.clone(),
            description: self.description.clone(),
            registered: self.registered.to_string(),
            deprecated: self.deprecated.to_string(),
            state: self.state.to_string(),
        };

        let mut tasks: Vec<storage::tasks::Task> = vec![];
        for task in self.tasks.values() {
            let storage_task = task
                .to_storage(
                    self.namespace_id.clone(),
                    self.pipeline_id.clone(),
                    self.version.try_into()?,
                )
                .context("Could not properly serialize task to DB")?;

            tasks.push(storage_task);
        }

        Ok((config, tasks))
    }

    pub fn from_storage(
        config: storage::pipeline_configs::PipelineConfig,
        tasks: Vec<storage::tasks::Task>,
    ) -> Result<Self> {
        let registered = config.registered.parse::<u64>().with_context(|| {
            format!(
                "Could not parse field 'registered' from storage value '{}'",
                config.registered
            )
        })?;

        let deprecated = config.deprecated.parse::<u64>().with_context(|| {
            format!(
                "Could not parse field 'deprecated' from storage value '{}'",
                config.deprecated
            )
        })?;

        let state = ConfigState::from_str(&config.state).with_context(|| {
            format!(
                "Could not parse field 'state' from storage value '{}'",
                config.state
            )
        })?;

        let allow_runs_from: Vec<String> = serde_json::from_str(&config.allow_runs_from)
            .with_context(|| {
                format!(
                    "Could not parse field 'allow_runs_from' from storage value '{}'",
                    config.allow_runs_from
                )
            })?;

        let skip_dates: Vec<String> =
            serde_json::from_str(&config.skip_dates).with_context(|| {
                format!(
                    "Could not parse field 'skip_dates' from storage value '{}'",
                    config.skip_dates
                )
            })?;

        Ok(Config {
            namespace_id: config.namespace_id,
            pipeline_id: config.pipeline_id,
            version: config.version.try_into()?,
            parallelism: config.parallelism.try_into()?,
            cancel_oldest_runs: config.cancel_oldest_runs,
            allow_runs_from,
            skip_dates,
            name: config.name,
            description: config.description,
            tasks: tasks
                .into_iter()
                .map(|task| {
                    (
                        task.task_id.clone(),
                        tasks::Task::from_storage(task).unwrap(),
                    )
                })
                .collect(),
            state,
            registered,
            deprecated,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ListPipelineConfigsResponse {
    /// A list of all pipelines configs.
    pub configs: Vec<Config>,
}

/// List all pipeline configs.
///
/// A pipeline's config is the small program you write to configure how you want your pipeline to run.
#[endpoint(
    method = GET,
    path = "/api/namespaces/{namespace_id}/pipelines/{pipeline_id}/configs",
    tags = ["Configs"],
)]
pub async fn list_configs(
    rqctx: RequestContext<Arc<ApiState>>,
    path_params: Path<PipelineConfigPathArgsRoot>,
) -> Result<HttpResponseOk<ListPipelineConfigsResponse>, HttpError> {
    let api_state = rqctx.context();
    let path = path_params.into_inner();
    api_state
        .preflight_check(
            &rqctx,
            PreflightOptions {
                bypass_auth: false,
                admin_only: false,
                allow_anonymous: false,
                requires: Requirement::pipeline(
                    &path.namespace_id,
                    &path.pipeline_id,
                    NamespaceResource::Configs,
                ),
                action: Action::Read,
            },
        )
        .await?;

    let mut tx = match api_state.storage.open_tx().await {
        Ok(conn) => conn,
        Err(e) => {
            return Err(http_error!(
                "Could not open connection to database",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(e.into())
            ));
        }
    };

    ensure_pipeline_exists(
        &mut tx,
        &rqctx.request_id,
        &path.namespace_id,
        &path.pipeline_id,
    )
    .await?;

    let storage_configs =
        match storage::pipeline_configs::list(&mut tx, &path.namespace_id, &path.pipeline_id).await
        {
            Ok(pipelines) => pipelines,
            Err(e) => {
                return Err(http_error!(
                    "Could not get config objects from database",
                    hyper::StatusCode::INTERNAL_SERVER_ERROR,
                    rqctx.request_id.clone(),
                    Some(e.into())
                ));
            }
        };

    let mut configs: Vec<Config> = vec![];

    for storage_config in storage_configs {
        let tasks = match storage::tasks::list(
            &mut tx,
            &path.namespace_id,
            &path.pipeline_id,
            storage_config.version,
        )
        .await
        {
            Ok(tasks) => tasks,
            Err(e) => {
                return Err(http_error!(
                    "Could not get task objects from database",
                    hyper::StatusCode::INTERNAL_SERVER_ERROR,
                    rqctx.request_id.clone(),
                    Some(e.into())
                ));
            }
        };

        let config = Config::from_storage(storage_config, tasks).map_err(|e| {
            http_error!(
                "Could not parse object from database",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(e.into())
            )
        })?;

        configs.push(config);
    }

    if let Err(e) = tx.commit().await {
        return Err(http_error!(
            "Could not close database transaction",
            hyper::StatusCode::INTERNAL_SERVER_ERROR,
            rqctx.request_id.clone(),
            Some(e.into())
        ));
    };

    let resp = ListPipelineConfigsResponse { configs };
    Ok(HttpResponseOk(resp))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GetPipelineConfigResponse {
    /// The target pipeline config.
    pub config: Config,
}

/// Get a specific version of a pipeline configuration.
///
/// A version of 0 indicates to return the latest pipeline config.
#[endpoint(
    method = GET,
    path = "/api/namespaces/{namespace_id}/pipelines/{pipeline_id}/configs/{version}",
    tags = ["Configs"],
)]
pub async fn get_config(
    rqctx: RequestContext<Arc<ApiState>>,
    path_params: Path<PipelineConfigPathArgs>,
) -> Result<HttpResponseOk<GetPipelineConfigResponse>, HttpError> {
    let api_state = rqctx.context();
    let path = path_params.into_inner();
    api_state
        .preflight_check(
            &rqctx,
            PreflightOptions {
                bypass_auth: false,
                allow_anonymous: false,
                admin_only: false,
                requires: Requirement::pipeline(
                    &path.namespace_id,
                    &path.pipeline_id,
                    NamespaceResource::Configs,
                ),
                action: Action::Read,
            },
        )
        .await?;

    let mut version = path.version;

    let mut tx = match api_state.storage.open_tx().await {
        Ok(conn) => conn,
        Err(e) => {
            return Err(http_error!(
                "Could not open connection to database",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(e.into())
            ));
        }
    };

    if version == 0 {
        let latest_config = match storage::pipeline_configs::get_latest(
            &mut tx,
            &path.namespace_id,
            &path.pipeline_id,
        )
        .await
        {
            Ok(pipeline) => pipeline,
            Err(e) => match e {
                storage::StorageError::NotFound => {
                    return Err(HttpError::for_not_found(None, String::new()));
                }
                _ => {
                    return Err(http_error!(
                        "Could not get latest object from database",
                        hyper::StatusCode::INTERNAL_SERVER_ERROR,
                        rqctx.request_id.clone(),
                        Some(e.into())
                    ));
                }
            },
        };

        version = latest_config.version
    }

    let storage_pipeline_config = match storage::pipeline_configs::get(
        &mut tx,
        &path.namespace_id,
        &path.pipeline_id,
        version,
    )
    .await
    {
        Ok(pipeline) => pipeline,
        Err(e) => match e {
            storage::StorageError::NotFound => {
                return Err(HttpError::for_not_found(None, String::new()));
            }
            _ => {
                return Err(http_error!(
                    "Could not get config objects from database",
                    hyper::StatusCode::INTERNAL_SERVER_ERROR,
                    rqctx.request_id.clone(),
                    Some(e.into())
                ));
            }
        },
    };

    let storage_tasks =
        match storage::tasks::list(&mut tx, &path.namespace_id, &path.pipeline_id, version).await {
            Ok(tasks) => tasks,
            Err(e) => {
                return Err(http_error!(
                    "Could not get task objects from database",
                    hyper::StatusCode::INTERNAL_SERVER_ERROR,
                    rqctx.request_id.clone(),
                    Some(e.into())
                ));
            }
        };

    let config = Config::from_storage(storage_pipeline_config, storage_tasks).map_err(|err| {
        http_error!(
            "Could not parse object from database",
            hyper::StatusCode::INTERNAL_SERVER_ERROR,
            rqctx.request_id.clone(),
            Some(err.into())
        )
    })?;

    if let Err(e) = tx.commit().await {
        return Err(http_error!(
            "Could not close database transaction",
            hyper::StatusCode::INTERNAL_SERVER_ERROR,
            rqctx.request_id.clone(),
            Some(e.into())
        ));
    };

    let resp = GetPipelineConfigResponse { config };
    Ok(HttpResponseOk(resp))
}

/// Checks every task's image with [`crate::images::Images::verify`]: that it's an image Gofer can run, and that this
/// pipeline uploaded every part of it. Tasks that built the same image only have it checked once.
async fn verify_images(
    api_state: &ApiState,
    request_id: &str,
    path: &PipelineConfigPathArgsRoot,
    config: &config::Pipeline,
) -> Result<(), HttpError> {
    let mut conn = api_state.storage.read_conn().await.map_err(|e| {
        http_error!(
            "Could not open connection to database",
            hyper::StatusCode::INTERNAL_SERVER_ERROR,
            request_id.to_string(),
            Some(e.into())
        )
    })?;

    let mut checked = std::collections::HashSet::new();

    for task in &config.tasks {
        let Some(image) = &task.image else {
            continue;
        };
        if !checked.insert(&image.digest) {
            continue;
        }

        let result = match image.digest.parse::<crate::images::Digest>() {
            Ok(digest) => {
                (api_state.images)
                    .verify(
                        &mut conn,
                        crate::images::Owner::Pipeline {
                            namespace_id: &path.namespace_id,
                            pipeline_id: &path.pipeline_id,
                        },
                        &digest,
                    )
                    .await
            }
            Err(e) => Err(e),
        };

        match result {
            Ok(()) => {}
            Err(crate::images::ImageError::Invalid(e)) => {
                return Err(HttpError::for_bad_request(
                    None,
                    format!("the image for task '{}' can't be used; {e}", task.id),
                ));
            }
            Err(e) => {
                return Err(http_error!(
                    "Could not check a task's image",
                    hyper::StatusCode::INTERNAL_SERVER_ERROR,
                    request_id.to_string(),
                    Some(e.into())
                ));
            }
        }
    }

    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RegisterPipelineConfigRequest {
    /// The pipeline configuration. This is usually supplied by the CLI which translates written code into
    /// this format.
    pub config: config::Pipeline,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RegisterPipelineConfigResponse {
    /// The current pipeline.
    pub pipeline: pipelines::Pipeline,
}

/// The role given to tokens created by the 'inject_api_token' feature. Each pipeline gets its own copy, so all tokens
/// generated for that pipeline's runs share it.
///
/// Some may be wondering why do we generate a token per run but give tokens permission to act on all
/// runs. This is subject to change in the future, but to sum it up:
///
/// * Generating tokens per run is nice because we can revoke tokens at the run boundary. This gives us
///   slightly better security than generating a single token for all pipeline runs.
/// * Generating per token roles (which is what is required to make sure each token only has access to it's
///   specific run context) is cumbersome right now and not well supported.
pub fn inject_api_token_role(namespace_id: &str, pipeline_id: &str) -> Role {
    Role {
        id: generate_inject_api_token_role_id(namespace_id, pipeline_id),
        description: "Automatically created role to aid in 'inject_api_token' feature. All tokens generated from \
        this feature will use this role/permissions."
            .into(),
        grants: Grants {
            namespaces: vec![
                // Allow tokens to perform write actions on things only belonging to their own pipeline.
                NamespaceGrant {
                    namespace: regex::escape(namespace_id),
                    pipeline: Some(regex::escape(pipeline_id)),
                    resources: vec![
                        NamespaceResource::Pipelines,
                        NamespaceResource::Configs,
                        NamespaceResource::Objects,
                        NamespaceResource::Runs,
                        NamespaceResource::TaskExecutions,
                    ],
                    actions: vec![Action::Read, Action::Write],
                },
                // Read access to pipelines in the default namespace and the pipeline's own namespace.
                NamespaceGrant {
                    namespace: format!("default|{}", regex::escape(namespace_id)),
                    pipeline: None,
                    resources: vec![
                        NamespaceResource::Pipelines,
                        NamespaceResource::Configs,
                        NamespaceResource::Deployments,
                        NamespaceResource::Runs,
                        NamespaceResource::TaskExecutions,
                        NamespaceResource::Objects,
                        NamespaceResource::Subscriptions,
                    ],
                    actions: vec![Action::Read],
                },
            ],
            extensions: vec![],
            global: vec![GlobalGrant {
                resources: vec![GlobalResource::Events],
                actions: vec![Action::Read],
            }],
        },
        system_role: true,
    }
}

/// Register a new pipeline configuration.
///
/// This creates both the pipeline metadata and the initial config object.
#[endpoint(
    method = POST,
    path = "/api/namespaces/{namespace_id}/pipelines/{pipeline_id}/configs",
    tags = ["Configs"],
)]
pub async fn register_config(
    rqctx: RequestContext<Arc<ApiState>>,
    path_params: Path<PipelineConfigPathArgsRoot>,
    body: TypedBody<RegisterPipelineConfigRequest>,
) -> Result<HttpResponseCreated<RegisterPipelineConfigResponse>, HttpError> {
    let api_state = rqctx.context();
    let path = path_params.into_inner();
    let body = body.into_inner();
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
                    NamespaceResource::Configs,
                ),
                action: Action::Write,
            },
        )
        .await?;

    // The SDKs run this same check before sending, but configs can come from anywhere, so we check again here. A bad
    // dependency graph in particular would otherwise leave runs waiting forever.
    if let Err(e) = body.config.validate() {
        return Err(HttpError::for_bad_request(None, e.to_string()));
    };

    // Gofer can't build images itself; `gofer up` builds them on the user's machine and uploads them first.
    let without_images: Vec<&str> = (body.config.tasks.iter())
        .filter(|task| task.image.is_none())
        .map(|task| task.id.as_str())
        .collect();
    if !without_images.is_empty() {
        return Err(HttpError::for_bad_request(
            None,
            format!(
                "these tasks have no image: {}. `gofer up` builds them before it registers a config",
                without_images.join(", ")
            ),
        ));
    }

    if path.pipeline_id != body.config.id {
        return Err(HttpError::for_bad_request(
            None,
            "pipeline_id in URL path does not match pipeline id in configuration".into(),
        ));
    };

    // Before the write transaction, since this reads every blob's file.
    verify_images(api_state, &rqctx.request_id, &path, &body.config).await?;

    let mut tx = match api_state.storage.open_tx().await {
        Ok(conn) => conn,
        Err(e) => {
            return Err(http_error!(
                "Could not open connection to database",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(e.into())
            ));
        }
    };

    ensure_namespace_exists(&mut tx, &rqctx.request_id, &path.namespace_id).await?;

    let new_pipeline_metadata = pipelines::Metadata::new(&path.namespace_id, &path.pipeline_id);

    if let Err(e) =
        storage::pipeline_metadata::insert(&mut tx, &new_pipeline_metadata.clone().into()).await
    {
        match e {
            storage::StorageError::Exists => {
                // If the pipeline already exists that just means we shouldn't create a new one from scratch.
            }
            _ => {
                return Err(http_error!(
                    "Could not insert object into database",
                    hyper::StatusCode::INTERNAL_SERVER_ERROR,
                    rqctx.request_id.clone(),
                    Some(e.into())
                ));
            }
        }
    };

    // We generate a system created role for each pipeline to aid in the `inject_api_token` feature.
    let new_role = inject_api_token_role(&path.namespace_id, &path.pipeline_id);

    let new_role_storage = match new_role.clone().try_into() {
        Ok(role) => role,
        Err(e) => {
            return Err(http_error!(
                "Could not parse role into storage type while creating role",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(anyhow::anyhow!("{}", e).into())
            ));
        }
    };

    if let Err(e) = storage::roles::insert(&mut tx, &new_role_storage).await {
        match e {
            storage::StorageError::Exists => {
                // If the role already exists that just means we shouldn't create a new one from scratch.
            }
            _ => {
                return Err(http_error!(
                    "Could not insert role into database",
                    hyper::StatusCode::INTERNAL_SERVER_ERROR,
                    rqctx.request_id.clone(),
                    Some(e.into())
                ));
            }
        }
    };

    let latest_config: Option<storage::pipeline_configs::PipelineConfig> =
        match storage::pipeline_configs::get_latest(&mut tx, &path.namespace_id, &path.pipeline_id)
            .await
        {
            Ok(pipeline) => Some(pipeline),
            Err(e) => match e {
                storage::StorageError::NotFound => None,
                _ => {
                    return Err(http_error!(
                        "Could not get latest config object from database",
                        hyper::StatusCode::INTERNAL_SERVER_ERROR,
                        rqctx.request_id.clone(),
                        Some(e.into())
                    ));
                }
            },
        };

    let last_version = match latest_config {
        Some(latest_config) => latest_config.version,
        None => 0,
    };
    let last_version: u64 = last_version
        .try_into()
        .map_err(|err: std::num::TryFromIntError| {
            http_error!(
                "Could not serialize last_version while attempting to determine next version",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(err.into())
            )
        })?;

    let new_pipeline_config = Config::new(
        &path.namespace_id,
        &path.pipeline_id,
        last_version + 1,
        body.config,
    )
    .map_err(|err| {
        http_error!(
            "Could not create new pipeline config object",
            hyper::StatusCode::INTERNAL_SERVER_ERROR,
            rqctx.request_id.clone(),
            Some(err.into())
        )
    })?;

    let (storage_config, storage_task_configs) =
        new_pipeline_config.to_storage().map_err(|err| {
            http_error!(
                "Could not parse object from database",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(err.into())
            )
        })?;

    if let Err(e) = storage::pipeline_configs::insert(&mut tx, &storage_config).await {
        match e {
            storage::StorageError::Exists => {
                return Err(HttpError::for_client_error(
                    None,
                    ClientErrorStatusCode::CONFLICT,
                    "pipeline config entry already exists".into(),
                ));
            }
            _ => {
                return Err(http_error!(
                    "Could not insert object into database",
                    hyper::StatusCode::INTERNAL_SERVER_ERROR,
                    rqctx.request_id.clone(),
                    Some(e.into())
                ));
            }
        }
    };

    for storage_task_config in storage_task_configs {
        if let Err(e) = storage::tasks::insert(&mut tx, &storage_task_config).await {
            match e {
                storage::StorageError::Exists => {
                    return Err(HttpError::for_client_error(
                        None,
                        ClientErrorStatusCode::CONFLICT,
                        "pipeline task entry already exists".into(),
                    ));
                }
                _ => {
                    return Err(http_error!(
                        "Could not insert task object into database",
                        hyper::StatusCode::INTERNAL_SERVER_ERROR,
                        rqctx.request_id.clone(),
                        Some(e.into())
                    ));
                }
            }
        };
    }

    if let Err(e) = tx.commit().await {
        return Err(http_error!(
            "Could not close database transaction",
            hyper::StatusCode::INTERNAL_SERVER_ERROR,
            rqctx.request_id,
            Some(e.into())
        ));
    };

    api_state
        .event_bus
        .clone()
        .publish(event_utils::Kind::CreatedPipeline {
            namespace_id: new_pipeline_metadata.namespace_id.clone(),
            pipeline_id: new_pipeline_metadata.pipeline_id.clone(),
        });

    // A new version can push an old one out of the versions that keep their images.
    tokio::spawn(image_retention::clean_pipeline(
        api_state.clone(),
        new_pipeline_metadata.namespace_id.clone(),
        new_pipeline_metadata.pipeline_id.clone(),
    ));

    let resp = RegisterPipelineConfigResponse {
        pipeline: pipelines::Pipeline {
            metadata: new_pipeline_metadata,
            config: new_pipeline_config,
        },
    };

    Ok(HttpResponseCreated(resp))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeployPipelineConfigResponse {
    /// Information about the pipeline created.
    pub deployment: deployments::Deployment,
}

/// Deploy pipeline config.
#[endpoint(
    method = POST,
    path = "/api/namespaces/{namespace_id}/pipelines/{pipeline_id}/configs/{version}",
    tags = ["Configs"],
)]
pub async fn deploy_config(
    rqctx: RequestContext<Arc<ApiState>>,
    path_params: Path<PipelineConfigPathArgs>,
) -> Result<HttpResponseCreated<DeployPipelineConfigResponse>, HttpError> {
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
                    NamespaceResource::Configs,
                ),
                action: Action::Write,
            },
        )
        .await?;

    let mut tx = match api_state.storage.open_tx().await {
        Ok(conn) => conn,
        Err(e) => {
            return Err(http_error!(
                "Could not open connection to database",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(e.into())
            ));
        }
    };

    ensure_pipeline_exists(
        &mut tx,
        &rqctx.request_id,
        &path.namespace_id,
        &path.pipeline_id,
    )
    .await?;

    // Without this a version that doesn't exist would still deprecate the live config below, leaving the pipeline
    // with nothing live.
    match storage::pipeline_configs::get(
        &mut tx,
        &path.namespace_id,
        &path.pipeline_id,
        path.version,
    )
    .await
    {
        Ok(_) => {}
        Err(StorageError::NotFound) => {
            return Err(HttpError::for_client_error(
                None,
                ClientErrorStatusCode::NOT_FOUND,
                format!("Config version '{}' does not exist", path.version),
            ));
        }
        Err(err) => {
            return Err(http_error!(
                "Could not get config from database",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(err.into())
            ));
        }
    };

    // An old version's images may have been removed, and deploying it anyway would make every run of it fail. This is
    // checked inside the deploy's transaction, so cleanup can't remove them between the check and the deploy starting.
    let version_tasks =
        storage::tasks::list(&mut tx, &path.namespace_id, &path.pipeline_id, path.version)
            .await
            .map_err(|e| {
                http_error!(
                    "Could not get tasks from database",
                    hyper::StatusCode::INTERNAL_SERVER_ERROR,
                    rqctx.request_id.clone(),
                    Some(e.into())
                )
            })?;

    for task in version_tasks {
        let result = match task.image_digest.parse::<crate::images::Digest>() {
            Ok(digest) => {
                (api_state.images)
                    .verify(
                        &mut tx,
                        crate::images::Owner::Pipeline {
                            namespace_id: &path.namespace_id,
                            pipeline_id: &path.pipeline_id,
                        },
                        &digest,
                    )
                    .await
            }
            Err(e) => Err(e),
        };

        match result {
            Ok(()) => {}
            // Registration checked these, so one that fails now has been removed since.
            Err(crate::images::ImageError::Invalid(_)) => {
                return Err(HttpError::for_bad_request(
                    None,
                    format!(
                        "version {} can't be deployed, because the image for task '{}' is no longer stored. Gofer \
                         keeps the images of a pipeline's newest {} versions, and of any version that's live, being \
                         deployed or has runs that haven't finished. Running `gofer up` with this version's config \
                         registers it again with new images",
                        path.version, task.task_id, api_state.images.retention_versions
                    ),
                ));
            }
            Err(e) => {
                return Err(http_error!(
                    "Could not check a task's image",
                    hyper::StatusCode::INTERNAL_SERVER_ERROR,
                    rqctx.request_id.clone(),
                    Some(e.into())
                ));
            }
        }
    }

    let end_version = path.version;

    // Step 1: Insert the new deployment

    // First we check that there are no currently running deployments
    match storage::deployments::list_running(&mut tx, &path.namespace_id, &path.pipeline_id).await {
        Ok(running) => {
            if !running.is_empty() {
                return Err(HttpError::for_client_error(
                    None,
                    ClientErrorStatusCode::CONFLICT,
                    format!(
                        "Deployment '{}' is already in progress",
                        running.first().unwrap().deployment_id
                    ),
                ));
            }
        }
        Err(err) => {
            return Err(http_error!(
                "Could not get objects from database",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(err.into())
            ));
        }
    };

    // Get the latest live config so we can deprecate it.
    let latest_live_config = match storage::pipeline_configs::get_latest_w_state(
        &mut tx,
        &path.namespace_id,
        &path.pipeline_id,
        &ConfigState::Live.to_string(),
    )
    .await
    {
        Ok(config) => Some(config),
        Err(err) => {
            if err == StorageError::NotFound {
                None
            } else {
                return Err(http_error!(
                    "Could not get latest live config object from database",
                    hyper::StatusCode::INTERNAL_SERVER_ERROR,
                    rqctx.request_id.clone(),
                    Some(err.into())
                ));
            }
        }
    };

    // Set start version; if there are no live pipeline configurations set the one being deployed to be the starting
    // version.
    let start_version = match latest_live_config {
        Some(config) => config.version,
        None => path.version,
    };

    // Finally get the latest deployment so we can increment the id by one.
    let mut latest_deployment_id = 0;

    let latest_deployment = match storage::deployments::get_latest(
        &mut tx,
        &path.namespace_id,
        &path.pipeline_id,
    )
    .await
    {
        Ok(deployment) => Some(deployment),
        Err(err) => {
            if err == StorageError::NotFound {
                None
            } else {
                return Err(http_error!(
                    "Could not retrieve latest config while attempting to deploy new config",
                    hyper::StatusCode::INTERNAL_SERVER_ERROR,
                    rqctx.request_id.clone(),
                    Some(err.into())
                ));
            }
        }
    };

    if let Some(deployment) = latest_deployment {
        latest_deployment_id = deployment.deployment_id;
    };
    let latest_deployment_id = latest_deployment_id; // Return immutability for latest_deployment_id variable.
    let new_deployment_id = latest_deployment_id + 1;

    // I'm sorry about the fallible casting, I'm lazy.
    let new_deployment = deployments::Deployment::new(
        &path.namespace_id,
        &path.pipeline_id,
        new_deployment_id as u64,
        start_version as u64,
        end_version as u64,
    );

    let storage_deployment = new_deployment
        .clone()
        .try_into()
        .map_err(|err: anyhow::Error| {
            http_error!(
                "Could not parse object from database",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(err.into())
            )
        })?;

    storage::deployments::insert(&mut tx, &storage_deployment)
        .await
        .map_err(|err| {
            http_error!(
                "Could not insert object into database",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(err.into())
            )
        })?;

    if let Err(e) = tx.commit().await {
        return Err(http_error!(
            "Could not database transaction",
            hyper::StatusCode::INTERNAL_SERVER_ERROR,
            rqctx.request_id.clone(),
            Some(e.into())
        ));
    };

    // Step 2: Officially start the deployment.
    api_state
        .event_bus
        .clone()
        .publish(event_utils::Kind::StartedDeployment {
            namespace_id: path.namespace_id.clone(),
            pipeline_id: path.pipeline_id.clone(),
            start_version: start_version as u64,
            end_version: end_version as u64,
        });

    // Step 3: We mark the new pipeline config as Live and Active, signifying that it is ready to take traffic.
    // If this wasn't a same version upgrade. We mark the old pipeline config as Deprecated and Disabled.
    //
    //  Eventually this will become a more intricate function which will allow for more
    // complex deployment types.

    let mut tx = match api_state.storage.open_tx().await {
        Ok(tx) => tx,
        Err(e) => {
            return Err(http_error!(
                "Could not open database transaction",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(e.into())
            ));
        }
    };

    // Update end version config
    storage::pipeline_configs::update(
        &mut tx,
        &path.namespace_id,
        &path.pipeline_id,
        end_version,
        storage::pipeline_configs::UpdatableFields {
            state: Some(ConfigState::Live.to_string()),
            ..Default::default()
        },
    )
    .await
    .map_err(|err| {
        http_error!(
            "Could not update end_version pipeline config",
            hyper::StatusCode::INTERNAL_SERVER_ERROR,
            rqctx.request_id.clone(),
            Some(err.into())
        )
    })?;

    // Update start version config
    if start_version != end_version {
        storage::pipeline_configs::update(
            &mut tx,
            &path.namespace_id,
            &path.pipeline_id,
            start_version,
            storage::pipeline_configs::UpdatableFields {
                state: Some(ConfigState::Deprecated.to_string()),
                deprecated: Some(epoch_milli().to_string()),
            },
        )
        .await
        .map_err(|err| {
            http_error!(
                "Could not update start_version pipeline config",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(err.into())
            )
        })?;
    }

    if let Err(e) = tx.commit().await {
        let mut conn = match api_state.storage.write_conn().await {
            Ok(conn) => conn,
            Err(e) => {
                return Err(http_error!(
                    "Could not open connection to database",
                    hyper::StatusCode::INTERNAL_SERVER_ERROR,
                    rqctx.request_id.clone(),
                    Some(e.into())
                ));
            }
        };

        let status_reason_json = serde_json::to_string(&deployments::StatusReason {
            reason: deployments::StatusReasonType::Unknown,
            description: format!("Deployment has failed due to an internal error; {:#?}", e),
        })
        .ok();

        // Mark deployment as failed
        storage::deployments::update(
            &mut conn,
            &path.namespace_id,
            &path.pipeline_id,
            new_deployment_id,
            storage::deployments::UpdatableFields {
                ended: Some(epoch_milli().to_string()),
                state: Some(deployments::State::Complete.to_string()),
                status: Some(deployments::Status::Failed.to_string()),
                status_reason: status_reason_json,
                ..Default::default()
            },
        )
        .await
        .ok();

        return Err(http_error!(
            "Could not close database transaction",
            hyper::StatusCode::INTERNAL_SERVER_ERROR,
            rqctx.request_id.clone(),
            Some(e.into())
        ));
    };

    let mut conn = match api_state.storage.write_conn().await {
        Ok(conn) => conn,
        Err(e) => {
            return Err(http_error!(
                "Could not open connection to database",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(e.into())
            ));
        }
    };

    // Complete deployment
    storage::deployments::update(
        &mut conn,
        &path.namespace_id,
        &path.pipeline_id,
        new_deployment_id,
        storage::deployments::UpdatableFields {
            ended: Some(epoch_milli().to_string()),
            state: Some(deployments::State::Complete.to_string()),
            status: Some(deployments::Status::Successful.to_string()),
            ..Default::default()
        },
    )
    .await
    .map_err(|err| {
        http_error!(
            "Could not update object to database",
            hyper::StatusCode::INTERNAL_SERVER_ERROR,
            rqctx.request_id.clone(),
            Some(err.into())
        )
    })?;

    // Lastly: We're done. So now we just need to complete the deployment.
    api_state
        .event_bus
        .clone()
        .publish(event_utils::Kind::CompletedDeployment {
            namespace_id: path.namespace_id.clone(),
            pipeline_id: path.pipeline_id.clone(),
            start_version: start_version as u64,
            end_version: end_version as u64,
        });

    let resp = DeployPipelineConfigResponse {
        deployment: new_deployment,
    };

    Ok(HttpResponseCreated(resp))
}

/// Delete pipeline config by version.
#[endpoint(
    method = DELETE,
    path = "/api/namespaces/{namespace_id}/pipelines/{pipeline_id}/configs/{version}",
    tags = ["Configs"],
)]
pub async fn delete_config(
    rqctx: RequestContext<Arc<ApiState>>,
    path_params: Path<PipelineConfigPathArgs>,
) -> Result<HttpResponseDeleted, HttpError> {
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
                    NamespaceResource::Configs,
                ),
                action: Action::Delete,
            },
        )
        .await?;

    let mut tx = match api_state.storage.open_tx().await {
        Ok(conn) => conn,
        Err(e) => {
            return Err(http_error!(
                "Could not open connection to database",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(e.into())
            ));
        }
    };

    let latest_config =
        match storage::pipeline_configs::get_latest(&mut tx, &path.namespace_id, &path.pipeline_id)
            .await
        {
            Ok(pipeline) => pipeline,
            Err(e) => match e {
                storage::StorageError::NotFound => {
                    return Err(HttpError::for_not_found(None, String::new()));
                }
                _ => {
                    return Err(http_error!(
                        "Could not get object from database",
                        hyper::StatusCode::INTERNAL_SERVER_ERROR,
                        rqctx.request_id.clone(),
                        Some(e.into())
                    ));
                }
            },
        };

    if latest_config.version == path.version {
        return Err(HttpError::for_bad_request(None,
            "Cannot delete latest config version; please upload a new one and then delete an older one.".into()));
    }

    let config = match storage::pipeline_configs::get(
        &mut tx,
        &path.namespace_id,
        &path.pipeline_id,
        path.version,
    )
    .await
    {
        Ok(pipeline) => pipeline,
        Err(e) => match e {
            storage::StorageError::NotFound => {
                return Err(HttpError::for_not_found(None, String::new()));
            }
            _ => {
                return Err(http_error!(
                    "Could not get object from database",
                    hyper::StatusCode::INTERNAL_SERVER_ERROR,
                    rqctx.request_id.clone(),
                    Some(e.into())
                ));
            }
        },
    };

    let config_state = ConfigState::from_str(&config.state).map_err(|err| {
        http_error!(
            "Could not parse object from database",
            hyper::StatusCode::INTERNAL_SERVER_ERROR,
            rqctx.request_id.clone(),
            Some(err.into())
        )
    })?;

    if config_state == ConfigState::Live {
        return Err(HttpError::for_bad_request(None,
            "Cannot delete a live configuration; Please deploy a new config and then delete the old one.".into()));
    }

    if let Err(e) = storage::pipeline_configs::delete(
        &mut tx,
        &path.namespace_id,
        &path.pipeline_id,
        path.version,
    )
    .await
    {
        match e {
            storage::StorageError::NotFound => {
                return Err(HttpError::for_not_found(
                    None,
                    "pipeline config for version given does not exist".into(),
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

    if let Err(e) = tx.commit().await {
        return Err(http_error!(
            "Could not close database transaction",
            hyper::StatusCode::INTERNAL_SERVER_ERROR,
            rqctx.request_id.clone(),
            Some(e.into())
        ));
    };

    api_state
        .event_bus
        .clone()
        .publish(event_utils::Kind::DeletedPipeline {
            namespace_id: path.namespace_id,
            pipeline_id: path.pipeline_id,
        });

    Ok(HttpResponseDeleted())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(skip_dates: &[&str]) -> Config {
        let pipeline =
            gofer_sdk::config::Pipeline::new("test", "Test").skip_dates(skip_dates.iter().copied());
        pipeline.validate().unwrap();
        Config::new("default", "test", 1, pipeline).unwrap()
    }

    #[test]
    fn skip_date_on_returns_the_entry_that_covers_the_day() {
        let config = config(&["12/25", "11/22-11/28:thu"]);
        let on =
            |month, day| config.skip_date_on(NaiveDate::from_ymd_opt(2026, month, day).unwrap());

        assert_eq!(on(12, 25), Some("12/25"));
        assert_eq!(on(11, 26), Some("11/22-11/28:thu"));
        assert_eq!(on(11, 25), None);
    }

    // The lists from the "Skipping Runs" docs page, checked against the real holidays. Keep them the same as the page.
    #[test]
    fn documented_federal_holidays_are_right() {
        let config = config(&[
            "01/01",
            "01/15-01/21:mon",
            "02/15-02/21:mon",
            "05/25-05/31:mon",
            "06/19",
            "07/04",
            "09/01-09/07:mon",
            "10/08-10/14:mon",
            "11/11",
            "11/22-11/28:thu",
            "12/25",
            // Observed days.
            "12/31:fri",
            "01/02:mon",
            "06/18:fri",
            "06/20:mon",
            "07/03:fri",
            "07/05:mon",
            "11/10:fri",
            "11/12:mon",
            "12/24:fri",
            "12/26:mon",
        ]);

        let skipped = |year| -> Vec<(u32, u32)> {
            NaiveDate::from_ymd_opt(year, 1, 1)
                .unwrap()
                .iter_days()
                .take_while(|day| day.year() == year)
                .filter(|day| config.skip_date_on(*day).is_some())
                .map(|day| (day.month(), day.day()))
                .collect()
        };

        // July 4th is a Saturday.
        assert_eq!(
            skipped(2026),
            [
                (1, 1),
                (1, 19),
                (2, 16),
                (5, 25),
                (6, 19),
                (7, 3),
                (7, 4),
                (9, 7),
                (10, 12),
                (11, 11),
                (11, 26),
                (12, 25)
            ]
        );

        // Juneteenth and Christmas are Saturdays, July 4th is a Sunday, and so New Year's Day 2028 is a Saturday.
        assert_eq!(
            skipped(2027),
            [
                (1, 1),
                (1, 18),
                (2, 15),
                (5, 31),
                (6, 18),
                (6, 19),
                (7, 4),
                (7, 5),
                (9, 6),
                (10, 11),
                (11, 11),
                (11, 25),
                (12, 24),
                (12, 25),
                (12, 31)
            ]
        );
    }
}
