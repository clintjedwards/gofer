use super::permissioning::{Action, AuthContext, NamespaceResource, Requirement, forbidden};
use crate::{
    api::{
        ApiState, PreflightOptions, Variable, ensure_pipeline_exists, epoch_milli, event_utils,
        orchestrator::{NewRunOptions, OrchestratorError},
        pipeline_configs::{Config, ConfigState},
        tokens::TokenKind,
    },
    http_error, storage,
};

use anyhow::{Context, Result};
use dropshot::{
    ClientErrorStatusCode, HttpError, HttpResponseCreated, HttpResponseDeleted, HttpResponseOk,
    Path, Query, RequestContext, TypedBody, endpoint,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, str::FromStr, sync::Arc};
use strum::{Display, EnumString};
use tracing::error;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunPathArgsRoot {
    /// The unique identifier for the target namespace.
    pub namespace_id: String,

    /// The unique identifier for the target pipeline.
    pub pipeline_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunPathArgs {
    /// The unique identifier for the target namespace.
    pub namespace_id: String,

    /// The unique identifier for the target pipeline.
    pub pipeline_id: String,

    /// The unique identifier for the target run.
    pub run_id: u64,
}

/// The current state of the run. The state is described as the progress of the run towards completion.
#[derive(
    Debug, Clone, Display, Default, PartialEq, EnumString, Eq, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
#[schemars(rename = "run_state")]
#[strum(serialize_all = "snake_case")]
#[strum(ascii_case_insensitive)]
pub enum State {
    #[default]
    Unknown,

    /// Queued and waiting to start. A run stays pending until its pipeline is under its parallelism limit and Gofer is
    /// under its global limit, and while run events are paused.
    Pending,

    /// Currently running.
    Running,

    /// All tasks have been resolved and the run is no longer being executed.
    Complete,
}

/// The current status of the run. Status is described as if the run succeeded or not.
#[derive(
    Debug, Clone, Display, Default, PartialEq, EnumString, Eq, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
#[schemars(rename = "run_status")]
#[strum(serialize_all = "snake_case")]
#[strum(ascii_case_insensitive)]
pub enum Status {
    /// Could not determine the current state of the status. Should only be in this state
    /// if the run has not yet completed.
    #[default]
    Unknown,

    /// One or more tasks in run have failed.
    Failed,

    /// All tasks in a run have completed with a non-failure state.
    Successful,

    /// One or more tasks in a run have been cancelled.
    Cancelled,

    /// The run was never started since it was asked for on one of the pipeline's skip dates.
    Skipped,
}

#[derive(
    Debug, Clone, Display, Default, PartialEq, EnumString, Eq, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
#[schemars(rename = "run_status_reason_type")]
#[strum(serialize_all = "snake_case")]
#[strum(ascii_case_insensitive)]
pub enum StatusReasonType {
    /// Gofer has no fucking clue how the run got into this state.
    #[default]
    Unknown,

    /// While executing the run, one or more tasks exited with an abnormal exit code.
    AbnormalExit,

    /// While executing the run, one or more tasks' images couldn't be loaded, or their containers couldn't be started.
    ContainerError,

    /// The run could not be executed as requested due to user defined attributes given.
    FailedPrecondition,

    /// One or more tasks could not be completed due to a user cancelling the run.
    UserCancelled,

    /// One or more tasks could not be completed due to the system or admin cancelling the run.
    AdminCancelled,

    /// One or more tasks ran longer than their timeout and were stopped.
    Timeout,

    /// The run was asked for on one of the pipeline's skip dates.
    SkipDate,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[schemars(rename = "run_status_reason")]
pub struct StatusReason {
    /// The specific type of run failure.
    pub reason: StatusReasonType,

    /// A description of why the run might have failed and what was going on at the time.
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
pub struct Initiator {
    /// The unique identifier for the token that initiated the request.
    pub id: String,

    /// The plaintext username for of the token.
    pub user: String,

    /// What kind of token started the run; a person, an extension, another run, or `anonymous` when no token was
    /// used (only possible with `bypass_auth` on).
    pub kind: TokenKind,
}

/// A run is one or more tasks being executed on behalf of some extension.
/// Run is a third level unit containing tasks and being contained in a pipeline.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
pub struct Run {
    /// Unique identifier of the target namespace.
    pub namespace_id: String,

    /// Unique identifier of the target pipeline.
    pub pipeline_id: String,

    /// Which version of the pipeline did this run execute.
    pub pipeline_config_version: u64,

    /// Unique identifier of the target run.
    pub run_id: u64,

    /// Time the run was created in epoch milliseconds. A run can sit queued behind the pipeline's parallelism limit
    /// for a while, so this can be well before `started`.
    pub created: u64,

    /// Time the run left the queue and started launching tasks, in epoch milliseconds. 0 while still queued.
    pub started: u64,

    /// Time of run end in epoch milliseconds.
    pub ended: u64,

    /// The current state of the run within the Gofer execution model. Describes if the run is in progress or not.
    pub state: State,

    /// The final result of the run.
    pub status: Status,

    /// More information on the circumstances around a particular run's status.
    pub status_reason: Option<StatusReason>,

    /// Information about what started the run.
    pub initiator: Initiator,

    /// Run level environment variables to be passed to each task execution.
    pub variables: Vec<Variable>,

    /// The unique identifier for Gofer's auto-inject token. This feature is so that users can easily use Gofer's API
    /// with a ready injected token into the run just-in-time. If this is None this run had no tasks with the
    /// `inject_api_token` setting enabled.
    ///
    /// The token is deleted when the run ends, since only the run's own tasks use it.
    pub token_id: Option<String>,

    /// Where this run starts in the event stream. Every event about the run has an id that sorts after this one. It
    /// isn't the id of an event itself.
    ///
    /// This is used internally to help with run recovery.
    pub event_id: Option<String>,
}

impl Run {
    pub fn new(
        namespace_id: &str,
        pipeline_id: &str,
        version: u64,
        run_id: u64,
        initiator: Initiator,
        variables: Vec<Variable>,
        token_id: Option<String>,
    ) -> Self {
        Run {
            namespace_id: namespace_id.into(),
            pipeline_id: pipeline_id.into(),
            pipeline_config_version: version,
            run_id,
            created: epoch_milli(),
            started: 0,
            ended: 0,
            state: State::Pending,
            status: Status::Unknown,
            status_reason: None,
            initiator,
            variables,
            token_id,
            event_id: None,
        }
    }
}

impl TryFrom<storage::runs::Run> for Run {
    type Error = anyhow::Error;

    fn try_from(value: storage::runs::Run) -> Result<Self> {
        let created = value.created.parse::<u64>().with_context(|| {
            format!(
                "Could not parse field 'created' from storage value '{}'",
                value.created
            )
        })?;

        let started = value.started.parse::<u64>().with_context(|| {
            format!(
                "Could not parse field 'started' from storage value '{}'",
                value.started
            )
        })?;

        let ended = value.ended.parse::<u64>().with_context(|| {
            format!(
                "Could not parse field 'ended' from storage value '{}'",
                value.ended
            )
        })?;

        let state = State::from_str(&value.state).with_context(|| {
            format!(
                "Could not parse field 'state' from storage value '{}'",
                value.state
            )
        })?;

        let status = Status::from_str(&value.status).with_context(|| {
            format!(
                "Could not parse field 'status' from storage value '{}'",
                value.state
            )
        })?;

        let status_reason = serde_json::from_str(&value.status_reason).with_context(|| {
            format!(
                "Could not parse field 'status_reason' from storage value; '{:#?}'",
                value.status_reason
            )
        })?;

        let initiator = serde_json::from_str(&value.initiator).with_context(|| {
            format!(
                "Could not parse field 'initiator' from storage value; '{:#?}'",
                value.initiator
            )
        })?;

        let variables = serde_json::from_str(&value.variables).with_context(|| {
            format!(
                "Could not parse field 'variables' from storage value; '{:#?}'",
                value.variables
            )
        })?;

        Ok(Run {
            namespace_id: value.namespace_id,
            pipeline_id: value.pipeline_id,
            pipeline_config_version: value.pipeline_config_version.try_into()?,
            run_id: value.run_id.try_into()?,
            created,
            started,
            ended,
            state,
            status,
            status_reason,
            initiator,
            variables,
            token_id: value.token_id,
            event_id: value.event_id,
        })
    }
}

impl TryFrom<Run> for storage::runs::Run {
    type Error = anyhow::Error;

    fn try_from(value: Run) -> Result<Self> {
        let status_reason = serde_json::to_string(&value.status_reason).with_context(|| {
            format!(
                "Could not parse field 'status_reason' to storage value; '{:#?}'",
                value.status_reason
            )
        })?;

        let initiator = serde_json::to_string(&value.initiator).with_context(|| {
            format!(
                "Could not parse field 'initiator' to storage value; '{:#?}'",
                value.initiator
            )
        })?;

        let variables = serde_json::to_string(&value.variables).with_context(|| {
            format!(
                "Could not parse field 'variables' to storage value; '{:#?}'",
                value.variables
            )
        })?;

        Ok(Self {
            namespace_id: value.namespace_id,
            pipeline_id: value.pipeline_id,
            pipeline_config_version: value.pipeline_config_version.try_into()?,
            run_id: value.run_id.try_into()?,
            created: value.created.to_string(),
            started: value.started.to_string(),
            ended: value.ended.to_string(),
            state: value.state.to_string(),
            status: value.status.to_string(),
            status_reason,
            initiator,
            variables,
            token_id: value.token_id,
            event_id: value.event_id,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ListRunsResponse {
    /// A list of all runs.
    pub runs: Vec<Run>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ListRunsQueryArgs {
    pub limit: Option<u64>,
    pub offset: Option<u64>,
    pub reverse: Option<bool>,

    /// Only return runs created at or after this time, in epoch milliseconds.
    pub since: Option<u64>,
}

/// List all runs.
///
/// Returns a list of all runs by pipeline id.
#[endpoint(
    method = GET,
    path = "/api/namespaces/{namespace_id}/pipelines/{pipeline_id}/runs",
    tags = ["Runs"],
)]
pub async fn list_runs(
    rqctx: RequestContext<Arc<ApiState>>,
    path_params: Path<RunPathArgsRoot>,
    query_params: Query<ListRunsQueryArgs>,
) -> Result<HttpResponseOk<ListRunsResponse>, HttpError> {
    let api_state = rqctx.context();
    let path = path_params.into_inner();
    let query = query_params.into_inner();
    let _req_metadata = api_state
        .preflight_check(
            &rqctx,
            PreflightOptions {
                bypass_auth: false,
                admin_only: false,
                allow_anonymous: true,
                requires: Requirement::pipeline(
                    &path.namespace_id,
                    &path.pipeline_id,
                    NamespaceResource::Runs,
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

    let storage_runs = match storage::runs::list(
        &mut conn,
        &path.namespace_id,
        &path.pipeline_id,
        query.offset.unwrap_or_default() as i64,
        query.limit.unwrap_or(50) as i64,
        query.reverse.unwrap_or_default(),
        query.since.unwrap_or_default().try_into().map_err(|err| {
            HttpError::for_bad_request(
                None,
                format!("Could not successfully parse 'since'. Must be epoch milliseconds; {err}"),
            )
        })?,
    )
    .await
    {
        Ok(runs) => runs,
        Err(e) => {
            return Err(http_error!(
                "Could not get objects from database",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(e.into())
            ));
        }
    };

    let mut runs: Vec<Run> = vec![];

    for storage_run in storage_runs {
        let run = Run::try_from(storage_run).map_err(|e| {
            http_error!(
                "Could not parse object from database",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(e.into())
            )
        })?;

        runs.push(run);
    }

    let resp = ListRunsResponse { runs };
    Ok(HttpResponseOk(resp))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GetRunResponse {
    /// The run requested.
    pub run: Run,
}

/// Get run by id.
#[endpoint(
    method = GET,
    path = "/api/namespaces/{namespace_id}/pipelines/{pipeline_id}/runs/{run_id}",
    tags = ["Runs"],
)]
pub async fn get_run(
    rqctx: RequestContext<Arc<ApiState>>,
    path_params: Path<RunPathArgs>,
) -> Result<HttpResponseOk<GetRunResponse>, HttpError> {
    let api_state = rqctx.context();
    let path = path_params.into_inner();
    let _req_metadata = api_state
        .preflight_check(
            &rqctx,
            PreflightOptions {
                bypass_auth: false,
                allow_anonymous: true,
                admin_only: false,
                requires: Requirement::pipeline(
                    &path.namespace_id,
                    &path.pipeline_id,
                    NamespaceResource::Runs,
                ),
                action: Action::Read,
            },
        )
        .await?;

    let run_id = path.run_id.try_into().map_err(|err| {
        HttpError::for_bad_request(
            None,
            format!("Could not successfully parse 'run_id'. Must be a positive integer; {err}"),
        )
    })?;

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

    let storage_runs =
        match storage::runs::get(&mut conn, &path.namespace_id, &path.pipeline_id, run_id).await {
            Ok(run) => run,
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

    let run = Run::try_from(storage_runs).map_err(|err| {
        error!(message = "Could not serialize run from storage", error = %err);
        http_error!(
            "Could not parse object from database",
            hyper::StatusCode::INTERNAL_SERVER_ERROR,
            rqctx.request_id.clone(),
            Some(err.into())
        )
    })?;

    let resp = GetRunResponse { run };
    Ok(HttpResponseOk(resp))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StartRunRequest {
    /// Environment variables for the run's tasks. They override variables of the same name from the pipeline config
    /// and from Gofer itself, except `GOFER_API_BASE_URL` and `GOFER_TOKEN`, which a run can't set.
    pub variables: HashMap<String, String>,

    /// Environment variables for the run's tasks whose values are never stored or shown. Gofer only keeps them in
    /// memory until the run ends; the run's variables list each one as `run_secret{{KEY}}` instead of its value. They
    /// follow the same rules as `variables`, and a key can't be in both.
    ///
    /// Because they're only in memory, they don't survive Gofer restarting: any of the run's tasks that hadn't started
    /// yet fail, and the run has to be started again. Re-running a run doesn't bring them back either.
    #[serde(default)]
    pub secret_variables: HashMap<String, String>,

    /// Start the run even if today is one of the pipeline's skip dates. It doesn't start runs of a disabled pipeline.
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StartRunResponse {
    /// Information about the run started.
    pub run: Run,
}

/// The system variables a run can't override. A task with `inject_api_token` sends its token to `GOFER_API_BASE_URL`,
/// so letting whoever starts a run point it somewhere else hands them a token that can rewrite the pipeline's config.
/// Through `allow_runs_from`, that would let one pipeline take over another.
const PROTECTED_RUN_VARIABLES: [&str; 2] = ["GOFER_API_BASE_URL", "GOFER_TOKEN"];

/// Variable names are uppercased before they reach a task, so the check ignores case.
fn is_protected_run_variable(key: &str) -> bool {
    PROTECTED_RUN_VARIABLES.contains(&key.to_uppercase().as_str())
}

/// Whether a run token may start runs of the target pipeline because the target's live config lists the calling
/// run's pipeline in `allow_runs_from`. The calling run's namespace, pipeline, and run id come from its token's
/// metadata, which only Gofer writes for `run` tokens.
///
/// Run tokens outlive their runs by weeks, so the calling run also has to still be going. Otherwise a token copied
/// out of an old run's logs could keep starting runs in other namespaces long after the run that earned it ended.
async fn run_token_allowed(
    api_state: &ApiState,
    request_id: &str,
    auth: &AuthContext,
    namespace_id: &str,
    pipeline_id: &str,
) -> Result<bool, HttpError> {
    if auth.token_kind != TokenKind::Run {
        return Ok(false);
    }

    let mut conn = match api_state.storage.read_conn().await {
        Ok(conn) => conn,
        Err(e) => {
            return Err(http_error!(
                "Could not open connection to database",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                request_id.into(),
                Some(e.into())
            ));
        }
    };

    let metadata = &auth.token_metadata;
    let (Some(caller_namespace), Some(caller_pipeline), Some(caller_run)) = (
        metadata.get("namespace"),
        metadata.get("pipeline"),
        metadata.get("run").and_then(|run| run.parse::<i64>().ok()),
    ) else {
        return Ok(false);
    };

    let caller_run =
        match storage::runs::get(&mut conn, caller_namespace, caller_pipeline, caller_run).await {
            Ok(run) => run,
            Err(storage::StorageError::NotFound) => return Ok(false),
            Err(e) => {
                return Err(http_error!(
                    "Could not query database for run",
                    hyper::StatusCode::INTERNAL_SERVER_ERROR,
                    request_id.into(),
                    Some(e.into())
                ));
            }
        };

    if caller_run.state == State::Complete.to_string() {
        return Ok(false);
    }

    let live_config = match storage::pipeline_configs::get_latest_w_state(
        &mut conn,
        namespace_id,
        pipeline_id,
        &ConfigState::Live.to_string(),
    )
    .await
    {
        Ok(config) => config,
        Err(storage::StorageError::NotFound) => return Ok(false),
        Err(e) => {
            return Err(http_error!(
                "Could not query database for pipeline config",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                request_id.into(),
                Some(e.into())
            ));
        }
    };

    let live_config = Config::from_storage(live_config, vec![]).map_err(|e| {
        http_error!(
            "Could not parse pipeline config from database",
            hyper::StatusCode::INTERNAL_SERVER_ERROR,
            request_id.into(),
            Some(e.into())
        )
    })?;

    Ok(live_config.allows_runs_from(caller_namespace, caller_pipeline))
}

/// Start a run of a particular pipeline.
///
/// Besides tokens with a grant for the pipeline's runs, a run's injected token can start runs of any pipeline whose
/// live config lists the calling pipeline in `allow_runs_from`.
///
/// On one of the pipeline's skip dates the run is recorded as `skipped` and never starts, unless `force` is set.
#[endpoint(
    method = POST,
    path = "/api/namespaces/{namespace_id}/pipelines/{pipeline_id}/runs",
    tags = ["Runs"],
)]
pub async fn start_run(
    rqctx: RequestContext<Arc<ApiState>>,
    path_params: Path<RunPathArgsRoot>,
    body: TypedBody<StartRunRequest>,
) -> Result<HttpResponseCreated<StartRunResponse>, HttpError> {
    let api_state = rqctx.context();
    let path = path_params.into_inner();
    let body = body.into_inner();

    // The grant check happens below instead of in preflight, since a run token without a matching grant can still
    // be let in by the target pipeline's `allow_runs_from`.
    let req_metadata = api_state
        .preflight_check(
            &rqctx,
            PreflightOptions {
                bypass_auth: false,
                admin_only: false,
                allow_anonymous: false,
                requires: Requirement::Authenticated,
                action: Action::Write,
            },
        )
        .await?;

    let requires = Requirement::pipeline(
        &path.namespace_id,
        &path.pipeline_id,
        NamespaceResource::Runs,
    );

    if !req_metadata.allows(&requires, &Action::Write)
        && !run_token_allowed(
            api_state,
            &rqctx.request_id,
            &req_metadata.auth,
            &path.namespace_id,
            &path.pipeline_id,
        )
        .await?
    {
        return Err(forbidden(&requires, &Action::Write));
    }

    // Run variables can override most of the GOFER_ vars, but they still have to be usable as environment variable
    // names.
    for key in body.variables.keys().chain(body.secret_variables.keys()) {
        if let Err(e) = gofer_sdk::config::validate_variable_key("variable name", key) {
            return Err(HttpError::for_bad_request(None, e.to_string()));
        }

        if is_protected_run_variable(key) {
            return Err(HttpError::for_bad_request(
                None,
                format!(
                    "variable '{key}' is set by Gofer and can't be overridden when starting a run"
                ),
            ));
        }
    }

    // Otherwise it's unclear which value the tasks get, and the plain one would show the secret's name next to a
    // value that may not be what the tasks see.
    if let Some(key) = body
        .secret_variables
        .keys()
        .find(|key| body.variables.contains_key(*key))
    {
        return Err(HttpError::for_bad_request(
            None,
            format!("variable '{key}' can't be both a variable and a secret variable"),
        ));
    }

    let new_run = match api_state
        .orchestrator
        .launch_new_run(
            api_state.clone(),
            &path.namespace_id,
            &path.pipeline_id,
            Initiator {
                id: req_metadata.auth.token_id,
                user: req_metadata.auth.token_user,
                kind: req_metadata.auth.token_kind,
            },
            NewRunOptions {
                variables: body.variables,
                secret_variables: body.secret_variables,
                force: body.force,
            },
        )
        .await
    {
        Ok(run) => run,
        Err(err) => match err {
            OrchestratorError::PipelineRunIgnored => {
                return Err(http_error!(
                    "Gofer isn't accepting new runs right now; try again later",
                    hyper::StatusCode::SERVICE_UNAVAILABLE,
                    rqctx.request_id,
                    Some(err.into())
                ));
            }
            OrchestratorError::DatabaseGeneralError(storage_error) => {
                return Err(http_error!(
                    "Could not communicate with database",
                    hyper::StatusCode::INTERNAL_SERVER_ERROR,
                    rqctx.request_id,
                    Some(storage_error.into())
                ));
            }
            OrchestratorError::DatabaseSerializationError(error) => {
                return Err(http_error!(
                    "Could not successfully serialize response",
                    hyper::StatusCode::INTERNAL_SERVER_ERROR,
                    rqctx.request_id,
                    Some(error.into())
                ));
            }
            OrchestratorError::PipelineMetadataNotFound => {
                return Err(HttpError::for_client_error(
                    None,
                    ClientErrorStatusCode::NOT_FOUND,
                    format!(
                        "pipeline '{}' does not exist in namespace '{}'",
                        path.pipeline_id, path.namespace_id
                    ),
                ));
            }
            OrchestratorError::PipelineInactive => {
                return Err(http_error!(
                    "Pipeline is currently inactive",
                    hyper::StatusCode::SERVICE_UNAVAILABLE,
                    rqctx.request_id,
                    Some(err.into())
                ));
            }
            OrchestratorError::NoLiveConfig => {
                return Err(HttpError::for_client_error(
                    None,
                    ClientErrorStatusCode::CONFLICT,
                    format!(
                        "pipeline '{}' has no deployed config; deploy one with 'gofer up' before starting a run",
                        path.pipeline_id
                    ),
                ));
            }
            OrchestratorError::UnrecoverableError(err) => {
                return Err(http_error!(
                    "Could not process run due to unforeseen circumstances",
                    hyper::StatusCode::INTERNAL_SERVER_ERROR,
                    rqctx.request_id,
                    Some(err.into())
                ));
            }
            OrchestratorError::ObjectStoreGeneralError(error) => {
                return Err(http_error!(
                    "Could not process run due to error in communication with object store",
                    hyper::StatusCode::INTERNAL_SERVER_ERROR,
                    rqctx.request_id,
                    Some(error.into())
                ));
            }
            OrchestratorError::SecretStoreGeneralError(secret_store_error) => {
                return Err(http_error!(
                    "Could not process run due to error in communication with secret store",
                    hyper::StatusCode::INTERNAL_SERVER_ERROR,
                    rqctx.request_id,
                    Some(secret_store_error.into())
                ));
            }
        },
    };

    let resp = StartRunResponse { run: new_run };

    Ok(HttpResponseCreated(resp))
}

/// Cancel a run by id.
#[endpoint(
    method = DELETE,
    path = "/api/namespaces/{namespace_id}/pipelines/{pipeline_id}/runs/{run_id}",
    tags = ["Runs"],
)]
pub async fn cancel_run(
    rqctx: RequestContext<Arc<ApiState>>,
    path_params: Path<RunPathArgs>,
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
                    NamespaceResource::Runs,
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

    if let Err(e) = storage::runs::get(
        &mut conn,
        &path.namespace_id,
        &path.pipeline_id,
        path.run_id as i64,
    )
    .await
    {
        match e {
            storage::StorageError::NotFound => {
                return Err(HttpError::for_not_found(None, String::new()));
            }
            _ => {
                return Err(http_error!(
                    "Could not get task execution from database",
                    hyper::StatusCode::INTERNAL_SERVER_ERROR,
                    rqctx.request_id.clone(),
                    Some(e.into())
                ));
            }
        }
    };

    // A run that's still queued has nothing running to stop, so it's finished right here. If the dispatcher started it
    // first, this changes nothing and the run is cancelled below like any other running run.
    let cancelled_while_queued = super::orchestrator::complete_queued_run(
        api_state,
        &mut conn,
        &path.namespace_id,
        &path.pipeline_id,
        path.run_id,
        Status::Cancelled,
        StatusReason {
            reason: StatusReasonType::UserCancelled,
            description: "Cancelled before it started".into(),
        },
    )
    .await
    .map_err(|e| {
        http_error!(
            "Could not cancel queued run",
            hyper::StatusCode::INTERNAL_SERVER_ERROR,
            rqctx.request_id.clone(),
            Some(e.into())
        )
    })?;

    if cancelled_while_queued {
        return Ok(HttpResponseDeleted());
    }

    // Send an event to the run monitor so it can start the process of cancellations.
    api_state
        .event_bus
        .clone()
        .publish(event_utils::Kind::StartedRunCancellation {
            namespace_id: path.namespace_id,
            pipeline_id: path.pipeline_id,
            run_id: path.run_id,
            reason: StatusReason {
                reason: StatusReasonType::UserCancelled,
                description: "Cancelled while it was running".into(),
            },
        });

    Ok(HttpResponseDeleted())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_run_variables_ignore_case() {
        assert!(is_protected_run_variable("GOFER_API_BASE_URL"));
        assert!(is_protected_run_variable("gofer_api_base_url"));
        assert!(is_protected_run_variable("Gofer_Token"));
        assert!(!is_protected_run_variable("GOFER_NAMESPACE"));
        assert!(!is_protected_run_variable("LOG_LEVEL"));
    }
}
