use crate::{
    api::{
        ApiState, PreflightOptions, RegistryAuth, StreamEnd, Variable, VariableSource,
        close_websocket_stream, epoch_milli, event_utils, format_duration,
        listen_for_terminate_signal, load_tls,
        permissioning::{
            Action, ExtensionGrant, ExtensionResource, GlobalGrant, GlobalResource, Grants,
            NamespaceGrant, NamespaceResource, Requirement, Role,
        },
        store_cleanup, subscriptions, tokens, websocket_error,
    },
    containers::{self, GetLogsRequest},
    http_error, storage,
};
use anyhow::{Context, Result, anyhow, bail};
use dropshot::{
    HttpError, HttpResponseDeleted, HttpResponseOk, Path, Query, RequestContext,
    WebsocketChannelResult, WebsocketConnection, channel, endpoint,
};
use futures::{SinkExt, StreamExt};
use reqwest::{Client, header};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, str::FromStr, sync::Arc};
use strum::{Display, EnumString};
use tracing::{debug, error, info};
use tungstenite::Message;
use tungstenite::protocol::{Role as WebsocketRole, frame::coding::CloseCode};

pub mod builtin;
pub mod health;
pub mod reconcile;

/// The address Gofer tells the extension it should bind to on startup.
const EXTENSION_BIND_ADDRESS: &str = "0.0.0.0:8082";

/// Whether a registry image is named by its digest, like `ghcr.io/example/ext@sha256:...`, rather than only by a tag.
fn is_pinned_by_digest(image: &str) -> bool {
    image.contains('@')
}

fn extension_container_id(id: &str) -> String {
    format!("extension_{id}")
}

fn extension_role_id(extension_id: &str) -> String {
    format!("extension_{extension_id}")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExtensionPathArgs {
    /// The unique identifier for the target extension.
    pub extension_id: String,
}

#[derive(
    Debug, Clone, Display, Default, PartialEq, EnumString, Eq, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
#[strum(ascii_case_insensitive)]
#[schemars(rename = "extension_state")]
pub enum State {
    /// Should never be in this state.
    #[default]
    Unknown,

    /// Being checked and prepared before its container starts.
    Processing,

    /// Its container is running, as Docker reports it.
    Running,

    /// Running, but it stopped answering health checks. Gofer keeps sending it work and restarts it if it doesn't
    /// recover. The extension's `state_reason` has the last error.
    Degraded,

    /// Extension has exited; usually because of an error.
    Exited,

    /// Not running on purpose, because it's disabled or no longer in the config.
    Stopped,

    /// Gofer couldn't start the extension. The extension's `state_reason` says why.
    Failed,
}

#[derive(
    Debug, Clone, Display, Default, PartialEq, EnumString, Eq, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
#[strum(ascii_case_insensitive)]
#[schemars(rename = "extension_status")]
pub enum Status {
    /// Cannot determine status of Extension; should never be in this status.
    #[default]
    Unknown,

    /// Installed and able to be used by pipelines.
    Enabled,

    /// Turned off in Gofer's config with `enabled = false`.
    Disabled,

    /// Installed at some point but no longer listed in Gofer's config. Its subscriptions and data are kept so adding
    /// it back to the config picks up where it left off; `gofer extension purge` deletes them for good.
    Unconfigured,
}

/// When installing a new extension, we allow the extension installer to pass a bunch of settings that allow us to
/// go get that extension on future startups.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
pub struct Registration {
    /// Unique identifier for the extension.
    pub extension_id: String,

    /// Which container image this extension should run.
    pub image: String,

    /// Auth credentials for the image's registry. The password is a global secret reference.
    pub registry_auth: Option<RegistryAuth>,

    /// The extension's settings from Gofer's config, passed to the extension as env vars. Secrets are stored as
    /// global secret references, never the values themselves, so settings are safe to show.
    pub settings: Vec<Variable>,

    /// Time of registration creation in epoch milliseconds.
    pub created: u64,

    /// Time of last modification in epoch milliseconds.
    pub modified: u64,

    /// Whether the extension is enabled or not; extensions can be disabled to prevent use by admins.
    pub status: Status,

    /// Additional roles allow the operator to add additional roles to the extension token. This allow extensions to
    /// have greater ranges of permissioning than the default.
    pub additional_roles: Vec<String>,

    /// Gofer creates an API key that it passes to extensions on start up in order to facilitate extensions talking
    /// back to the Gofer API. This is the identifier for that key.
    #[serde(skip)]
    key_id: String,
}

impl TryFrom<storage::extension_registrations::ExtensionRegistration> for Registration {
    type Error = anyhow::Error;

    fn try_from(value: storage::extension_registrations::ExtensionRegistration) -> Result<Self> {
        let created = value.created.parse::<u64>().with_context(|| {
            format!(
                "Could not parse field 'created' from storage value '{}'",
                value.created
            )
        })?;

        let modified = value.modified.parse::<u64>().with_context(|| {
            format!(
                "Could not parse field 'modified' from storage value '{}'",
                value.modified
            )
        })?;

        let status = Status::from_str(&value.status).with_context(|| {
            format!(
                "Could not parse field 'status' from storage value '{}'",
                value.status
            )
        })?;

        let registry_auth = serde_json::from_str(&value.registry_auth).with_context(|| {
            format!(
                "Could not parse field 'registry_auth' from storage value; '{:#?}'",
                value.registry_auth
            )
        })?;

        let settings = serde_json::from_str(&value.settings).with_context(|| {
            format!(
                "Could not parse field 'settings' from storage value; '{:#?}'",
                value.settings
            )
        })?;

        let additional_roles =
            serde_json::from_str(&value.additional_roles).with_context(|| {
                format!(
                    "Could not parse field 'additional_roles' from storage value; '{:#?}'",
                    value.additional_roles
                )
            })?;

        Ok(Registration {
            extension_id: value.extension_id,
            image: value.image,
            registry_auth,
            settings,
            created,
            modified,
            status,
            additional_roles,
            key_id: value.key_id,
        })
    }
}

impl TryFrom<Registration> for storage::extension_registrations::ExtensionRegistration {
    type Error = anyhow::Error;

    fn try_from(value: Registration) -> Result<Self> {
        let registry_auth = serde_json::to_string(&value.registry_auth).with_context(|| {
            format!(
                "Could not parse field 'registry_auth' to storage value; '{:#?}'",
                value.registry_auth
            )
        })?;

        let settings = serde_json::to_string(&value.settings).with_context(|| {
            format!(
                "Could not parse field 'settings' to storage value; '{:#?}'",
                value.settings
            )
        })?;

        let additional_roles =
            serde_json::to_string(&value.additional_roles).with_context(|| {
                format!(
                    "Could not parse field 'additional_roles' to storage value; '{:#?}'",
                    value.additional_roles
                )
            })?;

        Ok(Self {
            extension_id: value.extension_id,
            image: value.image,
            registry_auth,
            settings,
            created: value.created.to_string(),
            modified: value.modified.to_string(),
            status: value.status.to_string(),
            additional_roles,
            key_id: value.key_id,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Parameter {
    pub key: String,
    pub required: bool,
    pub documentation: String,

    /// Secret params only accept a global secret reference (`global_secret{{key}}`).
    #[serde(default)]
    pub secret: bool,

    /// The value used when the operator doesn't set one. Empty means there is no default.
    #[serde(default)]
    pub default: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Documentation {
    /// Each extension has configuration parameters that can be passed in at extension startup. These parameters
    /// should control extension behavior for it's entire lifetime.
    pub config_params: Vec<Parameter>,

    /// Each extension has pipeline subscription parameters that are passed in by a pipeline when it attempts to
    /// subscribe to an extension. This controls how the extension treats that specific pipeline subscription.
    pub pipeline_subscription_params: Vec<Parameter>,

    /// Anything the extension wants to explain to the user. This text is inserted into the documentation a user
    /// can look up about the extension. Supports AsciiDoc.
    pub body: String,
}

/// An Extension is the way that pipelines add extra functionality to themselves. Pipelines can "subscribe" to
/// extensions and extensions then act on behalf of that pipeline.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
pub struct Extension {
    /// Metadata about the extension as it is registered within Gofer.
    pub registration: Registration,

    /// The network address used to communicate with the extension by the main process.
    pub url: String,

    /// The start time of the extension in epoch milliseconds.
    pub started: u64,

    /// The current state of the extension as it exists within Gofer's operating model.
    pub state: State,

    /// What the extension's manifest says about it. Comes from the manifest alone, so it's there whether or not the
    /// extension is running; empty only for extensions that are no longer in Gofer's config.
    pub documentation: Documentation,

    /// Where the extension's manifest came from. Empty for extensions that are no longer in Gofer's config.
    pub manifest: String,

    /// Why the extension is in its current state; set when it failed to start or was stopped.
    pub state_reason: String,

    /// Key is an extension's authentication key used to validate requests from the Gofer main service. On every
    /// request the Gofer main service passes this key so that it is impossible for others to contact and manipulate
    /// extensions directly.
    #[serde(skip)]
    pub secret: String,

    /// The configuration this extension is running with, secrets resolved. Reloads compare against it to tell
    /// whether the extension needs restarting. Empty when the extension isn't running.
    #[serde(skip)]
    pub applied: Option<Box<reconcile::Prepared>>,

    /// What was running before the last apply, kept so a bad upgrade can be reverted.
    #[serde(skip)]
    pub previous: Option<Box<reconcile::Prepared>>,

    /// Health checks missed in a row. A passing check resets it.
    #[serde(skip)]
    pub missed_health_checks: u32,

    /// Restarts Gofer has done because of missed health checks since the extension last passed one.
    #[serde(skip)]
    pub health_restarts: u32,
}

impl Extension {
    /// Whether the extension's container is up, even if it isn't answering health checks right now.
    pub fn is_up(&self) -> bool {
        matches!(self.state, State::Running | State::Degraded)
    }

    /// An entry for an extension that isn't running, so it still shows up in listings with the reason why.
    fn not_running(registration: Registration, manifest: &str, state: State, reason: &str) -> Self {
        Extension {
            registration,
            url: String::new(),
            started: 0,
            state,
            documentation: Documentation::default(),
            manifest: manifest.into(),
            state_reason: reason.into(),
            secret: String::new(),
            applied: None,
            previous: None,
            missed_health_checks: 0,
            health_restarts: 0,
        }
    }
}

impl ApiState {
    /// The extension with the given id, but only if its container is up. Degraded extensions are included since
    /// they may well answer; if they don't, callers report it with [`health::record_failed_call`]. Anything that needs to
    /// talk to an extension's container should go through this.
    pub fn running_extension(&self, extension_id: &str) -> Option<Extension> {
        self.extensions
            .get(extension_id)
            .filter(|extension| extension.is_up())
            .map(|extension| extension.value().clone())
    }

    /// Stores an extension's latest entry. Every state change should go through here so it gets published; anything
    /// listening on the event bus, and `gofer event list`, can then see extensions come and go.
    pub fn set_extension(&self, extension: Extension) {
        let extension_id = extension.registration.extension_id.clone();
        let state = extension.state.clone();
        let reason = extension.state_reason.clone();

        // insert hands back what it replaced, so the comparison can't race with another writer.
        let previous = self.extensions.insert(extension_id.clone(), extension);
        let changed = previous
            .is_none_or(|previous| previous.state != state || previous.state_reason != reason);

        if changed {
            self.event_bus
                .clone()
                .publish(event_utils::Kind::ExtensionStateChanged {
                    extension_id,
                    state,
                    reason,
                });
        }
    }
}

/// Starts the extension's container and waits until it answers. `resolved` carries the registration's settings and
/// registry auth with their secret references swapped for real values; those never get written back to the
/// registration.
async fn start_extension(
    api_state: Arc<ApiState>,
    registration: Registration,
    resolved: &reconcile::Resolved,
) -> Result<Extension> {
    // First we create a new token for the extension and then update the registration with the key_id.

    let token_roles = [
        vec![extension_role_id(&registration.extension_id)],
        registration.additional_roles.clone(),
    ]
    .concat();

    let (token, hash) = tokens::create_new_api_token();
    let new_token = tokens::Token::new(
        &hash.to_string(),
        HashMap::from([("extension_id".into(), registration.extension_id.clone())]),
        0, // Do not expire token.
        registration.extension_id.clone(),
        tokens::TokenKind::Extension,
        token_roles,
    );

    let mut tx = match api_state.storage.open_tx().await {
        Ok(conn) => conn,
        Err(e) => {
            error!(message = "Could not open connection to database", error = %e);
            bail!("Could not open connection to database")
        }
    };

    // If there was a previous key then just delete it, if there wasn't we don't particularly care.
    let _ = storage::tokens::delete(&mut tx, &registration.key_id).await;

    let registration_key_id = new_token.id.clone();

    let storage_new_token = new_token.try_into().map_err(|err| {
        anyhow!(
            "Could not serialize new token while attempting to start extension; {:#?}",
            err
        )
    })?;

    storage::tokens::insert(&mut tx, &storage_new_token)
        .await
        .map_err(|err| anyhow!("Could not insert token into storage; {:#?}", err))?;

    // An extension's role is written when it's installed, but its grants come from code. Rewriting them on every
    // start, which includes `gofer extension reload` and Gofer starting up, is how an extension installed by an older
    // Gofer gets what this version gives extensions; otherwise it would keep the grants it was installed with, like
    // lacking the permission to cancel runs.
    let role: storage::roles::Role = extension_role(&registration.extension_id)
        .try_into()
        .map_err(|err| anyhow!("Could not serialize the extension's role; {:#?}", err))?;

    storage::roles::update(
        &mut tx,
        &role.id,
        storage::roles::UpdatableFields {
            description: Some(role.description),
            grants: Some(role.grants),
        },
    )
    .await
    .map_err(|err| {
        anyhow!(
            "Could not update the extension's role in storage; {:#?}",
            err
        )
    })?;

    storage::extension_registrations::update(
        &mut tx,
        &registration.extension_id,
        storage::extension_registrations::UpdatableFields {
            image: None,
            registry_auth: None,
            settings: None,
            status: None,
            modified: epoch_milli().to_string(),
            additional_roles: None,
            key_id: Some(registration_key_id),
        },
    )
    .await
    .map_err(|err| anyhow!("Could not update registration in storage; {:#?}", err))?;

    if let Err(e) = tx.commit().await {
        error!(message = "Could not close transaction from database", error = %e);
        bail!("Could not close transaction from database; {:#?}", e)
    };

    // If we need to use TLS then load the keys provided, if not then just pass empty strings
    // as they'll never be used.
    let (cert, key) = if api_state.config.extensions.use_tls {
        load_tls(
            api_state.config.development.use_included_certs,
            api_state.config.extensions.tls_cert_path.clone(),
            api_state.config.extensions.tls_key_path.clone(),
        )
        .context("Could not load extension TLS keys")?
    } else {
        (vec![], vec![])
    };

    // Next we prep to start the Extension.
    //
    // We first need to populate the extension with their required environment variables.
    // These are passed to every extension.

    let system_extension_vars: Vec<Variable> = vec![
        Variable {
            key: "GOFER_EXTENSION_SYSTEM_USE_TLS".into(),
            value: api_state.config.extensions.use_tls.to_string(),
            source: VariableSource::System,
        },
        Variable {
            key: "GOFER_EXTENSION_SYSTEM_TLS_CERT".into(),
            value: String::from_utf8_lossy(&cert).to_string(),
            source: VariableSource::System,
        },
        Variable {
            key: "GOFER_EXTENSION_SYSTEM_TLS_KEY".into(),
            value: String::from_utf8_lossy(&key).to_string(),
            source: VariableSource::System,
        },
        // The extension id is simply a human readable name for the extension that also acts as the extension's unique ID
        // among all other extensions.
        Variable {
            key: "GOFER_EXTENSION_SYSTEM_ID".into(),
            value: registration.extension_id.clone(),
            source: VariableSource::System,
        },
        Variable {
            key: "GOFER_EXTENSION_SYSTEM_LOG_LEVEL".into(),
            value: api_state.config.api.log_level.clone(),
            source: VariableSource::System,
        },
        // The system key is a token generated for the sole purpose of authentication between Gofer and the Extension.
        // It serves as a pre-shared auth key that is verified on both sides when either side makes a request.
        Variable {
            key: "GOFER_EXTENSION_SYSTEM_SECRET".into(),
            value: token.clone(),
            source: VariableSource::System,
        },
        // The full URL, scheme included, where extensions can reach Gofer's API. The scheme follows `server.use_tls`;
        // `extensions.use_tls` is only about whether the extension itself serves TLS.
        Variable {
            key: "GOFER_EXTENSION_SYSTEM_GOFER_HOST".into(),
            value: crate::api::orchestrator::task_api_base_url(&api_state.config.server),
            source: VariableSource::System,
        },
        Variable {
            key: "GOFER_EXTENSION_SYSTEM_BIND_ADDRESS".into(),
            value: EXTENSION_BIND_ADDRESS.to_string(),
            source: VariableSource::System,
        },
    ];

    // Now that we've defined the system vars that are included on every extension launch we need to
    // insert the env vars that are from the extension's config. They get their own prefix so an operator's setting
    // can never overwrite one of the system vars above.
    let config_extension_vars = resolved.settings.iter().map(|(key, value)| Variable {
        key: format!("GOFER_EXTENSION_CONFIG_{}", key.to_uppercase()),
        value: value.clone(),
        source: VariableSource::System,
    });

    let extension_vars: Vec<Variable> = system_extension_vars
        .into_iter()
        .chain(config_extension_vars)
        .collect();

    debug!(id = registration.extension_id.clone(), "Starting extension");

    let ext_container_id = extension_container_id(&registration.extension_id);

    let image = match &resolved.stored_image {
        // An image stored in Gofer is loaded into Docker the same way a task's is.
        Some(digest) => {
            let stored = (api_state.images.stored_image(digest).await)
                .with_context(|| {
                    format!(
                        "Could not read '{}' from Gofer's image store",
                        registration.image
                    )
                })?
                .ok_or_else(|| {
                    anyhow!(
                        "'{}' is no longer in Gofer's image store",
                        registration.image
                    )
                })?;

            let name = (api_state.containers)
                .load_stored_image(&api_state.images, &stored, || {})
                .await
                .with_context(|| format!("Could not load '{}' into Docker", registration.image))?;
            containers::Image::Loaded(name)
        }

        None => containers::Image::Registry {
            name: registration.image.clone(),
            auth: resolved
                .registry_auth
                .clone()
                .map(|auth| containers::RegistryAuth {
                    user: auth.user,
                    pass: auth.pass,
                }),
            // A digest only ever means one image, so it's pulled when Docker doesn't have it. A tag means whatever it
            // points to right now, so it's pulled every time the extension starts.
            always_pull: !is_pinned_by_digest(&registration.image),
        },
    };

    let start_container_request = containers::StartContainerRequest {
        id: ext_container_id.clone(),
        image,
        variables: extension_vars
            .into_iter()
            .map(|var| (var.key, var.value))
            .collect(),
        networking: Some(8082), //TODO(Replace this with port listed in the conf package)
        entrypoint: None,
        command: None,
        run_folder: None,
        gofer_cli: false,
        timeline: None,
    };

    let start_response = api_state
        .containers
        .start_container(start_container_request)
        .await
        .map_err(|err| anyhow!("Could not launch extension container; {:#?}", err))?;

    // Wait for Docker to say that container is running.
    loop {
        tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
        let extension_container_state = api_state
            .containers
            .get_state(containers::GetStateRequest {
                id: ext_container_id.clone(),
            })
            .await
            .map_err(|err| {
                anyhow!(
                    "Could not verify container '{}' due to error with Docker; {:#?}",
                    ext_container_id.clone(),
                    err
                )
            })?;

        match extension_container_state.state {
            containers::ContainerState::Running => break,
            containers::ContainerState::Unknown
            | containers::ContainerState::Paused
            | containers::ContainerState::Restarting => continue,
            containers::ContainerState::Exited => {
                error!(
                    extension_container_id = ext_container_id,
                    state = extension_container_state.state.to_string(),
                    exit_code = extension_container_state.exit_code,
                    "Could not start extension container"
                );
                bail!(
                    "Could not start extension container '{}'; Docker reported failed state; \
                please check container logs for more info.",
                    ext_container_id
                );
            }
        }
    }

    let mut scheme = "https://";
    if !api_state.config.extensions.use_tls {
        scheme = "http://";
    }

    let extension_url = format!(
        "{}{}",
        scheme,
        start_response.url.clone().unwrap_or_default()
    );

    let extension_client = new_extension_client(
        &extension_url,
        &token,
        api_state.config.extensions.verify_certs,
    )
    .context("Could not create extension client while attempting to start extension")?;

    // We wait in a polling loop to see if the extension is ready by hitting the health endpoint.
    let mut attempts = 0;
    debug!(
        id = &registration.extension_id,
        url = extension_url,
        "Waiting for extension to be in ready state"
    );
    loop {
        if attempts >= 30 {
            bail!("Timed out while waiting for extension to be ready; extension unreachable.")
        }

        match extension_client.health().await {
            Ok(_) => break,
            Err(err) => {
                debug!(
                    attempt = attempts,
                    err = %err,
                    "Waiting for extension to be in ready state"
                );
                attempts += 1;

                tokio::time::sleep(tokio::time::Duration::from_secs(1)).await;
            }
        };
    }

    let new_extension = Extension {
        registration: registration.clone(),
        url: extension_url.clone(),
        started: epoch_milli(),
        state: State::Running,
        documentation: Documentation::default(),
        manifest: String::new(),
        state_reason: String::new(),
        secret: token,
        applied: None,
        previous: None,
        missed_health_checks: 0,
        health_restarts: 0,
    };

    info!(
        id = registration.extension_id.clone(),
        url = extension_url,
        "Started extension"
    );

    Ok(new_extension)
}

/// Asks the extension to shut down cleanly, then stops its container. The container is stopped even if the extension
/// doesn't answer, since a half-started or wedged extension is exactly the kind we need to get rid of.
async fn stop_extension(api_state: &ApiState, extension_id: &str) {
    if let Some(extension) = api_state.running_extension(extension_id) {
        match new_extension_client(
            &extension.url,
            &extension.secret,
            api_state.config.extensions.verify_certs,
        ) {
            Ok(extension_client) => {
                if let Err(e) = extension_client.shutdown().await {
                    error!(error = %e, extension_id = extension_id, "Could not call shutdown on extension");
                }
            }
            Err(e) => {
                error!(error = %e, extension_id = extension_id, "Could not create extension client while attempting to stop extension");
            }
        }
    }

    let container_id = extension_container_id(extension_id);

    if let Err(e) = api_state
        .containers
        .stop_container(containers::StopContainerRequest {
            id: container_id.clone(),
            timeout: api_state.config.extensions.stop_timeout_seconds as i64,
        })
        .await
    {
        debug!(error = %e, container_id = container_id, "Could not stop extension container; it may not have been running");
    }
}

pub async fn stop_extensions(api_state: Arc<ApiState>) {
    let running: Vec<String> = api_state
        .extensions
        .iter()
        .filter(|extension| extension.is_up())
        .map(|extension| extension.key().clone())
        .collect();

    for extension_id in running {
        stop_extension(&api_state, &extension_id).await;
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ListExtensionsResponse {
    /// A list of all extensions.
    pub extensions: Vec<Extension>,
}

/// List all extensions currently registered.
#[endpoint(
    method = GET,
    path = "/api/extensions",
    tags = ["Extensions"],
)]
pub async fn list_extensions(
    rqctx: RequestContext<Arc<ApiState>>,
) -> Result<HttpResponseOk<ListExtensionsResponse>, HttpError> {
    let api_state = rqctx.context();
    let req_metadata = api_state
        .preflight_check(
            &rqctx,
            PreflightOptions {
                bypass_auth: false,
                admin_only: false,
                allow_anonymous: false,
                requires: Requirement::Extension {
                    extension: None,
                    resource: None,
                },
                action: Action::Read,
            },
        )
        .await?;

    let mut extensions: Vec<Extension> = vec![];

    for extension_ref in &api_state.extensions {
        let extension = extension_ref.value();
        let requirement = Requirement::Extension {
            extension: Some(extension.registration.extension_id.clone()),
            resource: None,
        };

        if req_metadata.allows(&requirement, &Action::Read) {
            extensions.push(extension.clone());
        }
    }

    let resp = ListExtensionsResponse { extensions };
    Ok(HttpResponseOk(resp))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GetExtensionResponse {
    /// The extension requested.
    pub extension: Extension,
}

/// Returns details about a specific extension.
#[endpoint(
    method = GET,
    path = "/api/extensions/{extension_id}",
    tags = ["Extensions"],
)]
pub async fn get_extension(
    rqctx: RequestContext<Arc<ApiState>>,
    path_params: Path<ExtensionPathArgs>,
) -> Result<HttpResponseOk<GetExtensionResponse>, HttpError> {
    let api_state = rqctx.context();
    let path = path_params.into_inner();
    let _req_metadata = api_state
        .preflight_check(
            &rqctx,
            PreflightOptions {
                bypass_auth: false,
                admin_only: false,
                allow_anonymous: false,
                requires: Requirement::Extension {
                    extension: Some(path.extension_id.clone()),
                    resource: None,
                },
                action: Action::Read,
            },
        )
        .await?;

    let extension =
        api_state
            .extensions
            .get(&path.extension_id)
            .ok_or(HttpError::for_not_found(
                None,
                "Extension does not exist".into(),
            ))?;

    let extension = extension.value().clone();

    let resp = GetExtensionResponse { extension };

    Ok(HttpResponseOk(resp))
}

/// Permanently delete an extension along with its API token, pipeline subscriptions, and stored objects.
///
/// Only extensions that have already been removed from Gofer's config can be purged; Gofer would just install a
/// configured one again. This route is only accessible for admin tokens.
#[endpoint(
    method = DELETE,
    path = "/api/extensions/{extension_id}",
    tags = ["Extensions"],
)]
pub async fn purge_extension(
    rqctx: RequestContext<Arc<ApiState>>,
    path_params: Path<ExtensionPathArgs>,
) -> Result<HttpResponseDeleted, HttpError> {
    let api_state = rqctx.context();
    let path = path_params.into_inner();
    let _req_metadata = api_state
        .preflight_check(
            &rqctx,
            PreflightOptions {
                bypass_auth: false,
                admin_only: true,
                allow_anonymous: false,
                requires: Requirement::Extension {
                    extension: Some(path.extension_id.clone()),
                    resource: None,
                },
                action: Action::Delete,
            },
        )
        .await?;

    let _guard = api_state.extension_lock.lock().await;

    let status = match api_state.extensions.get(&path.extension_id) {
        Some(extension) => extension.registration.status.clone(),
        None => {
            return Err(HttpError::for_not_found(
                None,
                format!("Extension id '{}' does not exist", path.extension_id),
            ));
        }
    };

    if status != Status::Unconfigured {
        return Err(HttpError::for_bad_request(
            None,
            format!(
                "Extension '{}' is still in Gofer's config; remove its [[extensions.install]] entry and run \
                'gofer extension reload' before purging it",
                path.extension_id
            ),
        ));
    }

    // Unconfigured extensions are already stopped, but make sure nothing is left behind.
    stop_extension(api_state, &path.extension_id).await;

    let mut tx = match api_state.storage.open_tx().await {
        Ok(tx) => tx,
        Err(e) => {
            return Err(http_error!(
                "Could not open connection to database",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(e.into())
            ));
        }
    };

    // The extension's token never expires, so it has to go with the registration or it would keep working. We read
    // its id from storage because the in-memory registration can hold an older one.
    let key_id = storage::extension_registrations::get(&mut tx, &path.extension_id)
        .await
        .map_err(|err| {
            http_error!(
                "Could not get extension registration from database",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(err.into())
            )
        })?
        .key_id;

    storage::extension_registrations::delete(&mut tx, &path.extension_id)
        .await
        .map_err(|err| {
            http_error!(
                "Could not delete extension registration from database",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(err.into())
            )
        })?;

    storage::roles::delete(&mut tx, &extension_role_id(&path.extension_id))
        .await
        .map_err(|err| {
            http_error!(
                "Could not delete extension role from database",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(err.into())
            )
        })?;

    storage::tokens::delete(&mut tx, &key_id)
        .await
        .map_err(|err| {
            http_error!(
                "Could not delete extension token from database",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(err.into())
            )
        })?;

    if let Err(e) = tx.commit().await {
        return Err(http_error!(
            "Could not close transaction from database",
            hyper::StatusCode::INTERNAL_SERVER_ERROR,
            rqctx.request_id.clone(),
            Some(e.into())
        ));
    };

    // Only forget the extension once the database agrees it's gone, so a failed purge can be retried.
    let _ = api_state.extensions.remove(&path.extension_id);

    tokio::spawn(store_cleanup::clean_extension(
        api_state.clone(),
        path.extension_id,
    ));

    Ok(HttpResponseDeleted())
}

/// Retrieves logs from the extension container.
#[channel(
    protocol = WEBSOCKETS,
    path = "/api/extensions/{extension_id}/logs",
    tags = ["Extensions"],
)]
pub async fn get_extension_logs(
    rqctx: RequestContext<Arc<ApiState>>,
    path_params: Path<ExtensionPathArgs>,
    conn: WebsocketConnection,
) -> WebsocketChannelResult {
    let api_state = rqctx.context();
    let path = path_params.into_inner();
    let _req_metadata = api_state
        .preflight_check(
            &rqctx,
            PreflightOptions {
                bypass_auth: false,
                admin_only: false,
                allow_anonymous: false,
                requires: Requirement::Extension {
                    extension: Some(path.extension_id.clone()),
                    resource: Some(ExtensionResource::Logs),
                },
                action: Action::Read,
            },
        )
        .await?;

    let start_time = std::time::Instant::now();

    let ws = tokio_tungstenite::WebSocketStream::from_raw_socket(
        conn.into_inner(),
        WebsocketRole::Server,
        None,
    )
    .await;

    if !api_state.extensions.contains_key(&path.extension_id) {
        return Err(websocket_error(
            "Extension ID given does not exist",
            CloseCode::Invalid,
            rqctx.request_id.clone(),
            ws,
            None,
        )
        .await
        .into());
    }

    let container_id = extension_container_id(&path.extension_id);

    let mut logs_stream = api_state
        .containers
        .get_logs(GetLogsRequest { id: container_id });

    // We need to launch two async functions to:
    // * Push logs to the user.
    // * Listen for the user closing the connection.
    // * Listen for shutdown signal from main process.
    //
    // The JoinSet below allows us to launch all of the functions and then
    // wait for one of them to return. Since all need to be running
    // or they are all basically useless, we wait for any one of them to finish
    // and then we simply abort the others and then close the stream.

    let mut set: tokio::task::JoinSet<std::result::Result<StreamEnd, String>> =
        tokio::task::JoinSet::new();

    let (client_write, mut client_read) = ws.split();
    let client_writer = Arc::new(tokio::sync::Mutex::new(client_write));
    let client_writer_handle = client_writer.clone();

    // Listen for a terminal signal from the main process.
    set.spawn(async move {
        listen_for_terminate_signal().await;
        Err("Server is shutting down".into())
    });

    set.spawn(async move {
        while let Some(result) = logs_stream.next().await {
            let log = match result {
                Ok(log) => log,
                Err(e) => {
                    let mut locked_writer = client_writer_handle.lock().await;

                    if let Err(err) = locked_writer
                        .send(Message::text("Could not read log from container"))
                        .await
                    {
                        error!(error = %err,"Could not process log line");
                        return Err("Could not process log line".into());
                    }


                    return Err(format!("Could not process log line: {:#?}", e));
                }
            };

            match log {
                containers::Log::Unknown => {
                    let mut locked_writer = client_writer_handle.lock().await;

                    if let Err(err) = locked_writer
                        .send(Message::text("Received Unknown log object during log reading for container"))
                        .await
                    {
                        error!(error = %err,"Received Unknown log object during log reading for container");
                        return Err("Received Unknown log object during log reading for container".into());
                    }

                    break;
                }
                containers::Log::Stdout(log_bytes) => {
                    let mut locked_writer = client_writer_handle.lock().await;

                    if let Err(err) = locked_writer.send(Message::text(String::from_utf8(log_bytes).unwrap())).await {
                        error!(error = %err,"Could not process log line");
                        return Err("Could not process log line".into());
                    }
                }
                containers::Log::Stderr(log_bytes) => {
                    let mut locked_writer = client_writer_handle.lock().await;

                    if let Err(err) = locked_writer.send(Message::text(String::from_utf8(log_bytes).unwrap())).await {
                        error!(error = %err,"Could not process log line");
                        return Err("Could not process log line".into());
                    }
                }
                _ => {
                    // There are no other types we care about for this so we just skip anything that isn't the above.
                }
            }
        }

        Ok(StreamEnd::Finished)
    });

    // Listen for the client closing the connection.
    set.spawn(async move {
        while let Some(output) = client_read.next().await {
            match output {
                Ok(tungstenite::protocol::Message::Close(_)) | Err(_) => break,
                Ok(_) => continue,
            }
        }

        Ok(StreamEnd::ClientClosed)
    });

    // The first one to finish will return here. We can unwrap the option safely because it only returns a None if there
    // was nothing in the set.
    let result = set.join_next().await.unwrap()?;
    set.shutdown().await; // When one finishes we no longer have use for the others, make sure they all shutdown.

    close_websocket_stream(&client_writer, &result, "log stream finished").await;
    result?;

    debug!(
        duration = format_duration(start_time.elapsed()),
        request_id = rqctx.request_id.clone(),
        "Finished get_extension_logs",
    );

    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ListExtensionSubscriptionsResponse {
    /// A list of all pipeline subscriptions for the given extension.
    pub subscriptions: Vec<subscriptions::Subscription>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ListExtensionSubscriptionsParams {
    /// Include subscriptions that were turned off. Extensions leave this off when they load their subscriptions on
    /// startup, so disabled ones never fire.
    #[serde(default)]
    pub include_disabled: bool,
}

/// List an extension's subscriptions.
///
/// Leaves out disabled subscriptions unless `include_disabled` is set.
#[endpoint(
    method = GET,
    path = "/api/extensions/{extension_id}/subscriptions",
    tags = ["Extensions"],
)]
pub async fn list_extension_subscriptions(
    rqctx: RequestContext<Arc<ApiState>>,
    path_params: Path<ExtensionPathArgs>,
    query_params: Query<ListExtensionSubscriptionsParams>,
) -> Result<HttpResponseOk<ListExtensionSubscriptionsResponse>, HttpError> {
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
                requires: Requirement::Extension {
                    extension: Some(path.extension_id.clone()),
                    resource: Some(ExtensionResource::Subscriptions),
                },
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

    let storage_subscriptions =
        match storage::extension_subscriptions::list_by_extension(&mut conn, &path.extension_id)
            .await
        {
            Ok(subscriptions) => subscriptions,
            Err(e) => {
                return Err(http_error!(
                    "Could not get objects from database",
                    hyper::StatusCode::INTERNAL_SERVER_ERROR,
                    rqctx.request_id.clone(),
                    Some(e.into())
                ));
            }
        };

    let mut subscriptions: Vec<subscriptions::Subscription> = vec![];

    for storage_subscription in storage_subscriptions {
        let subscription =
            subscriptions::Subscription::try_from(storage_subscription).map_err(|e| {
                http_error!(
                    "Could not parse object from database",
                    hyper::StatusCode::INTERNAL_SERVER_ERROR,
                    rqctx.request_id.clone(),
                    Some(e.into())
                )
            })?;

        if subscription.status == subscriptions::Status::Disabled && !query.include_disabled {
            continue;
        }

        subscriptions.push(subscription);
    }

    let resp = ListExtensionSubscriptionsResponse { subscriptions };
    Ok(HttpResponseOk(resp))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DebugResponse {
    pub info: String,
}

/// Dump extension debug information.
#[endpoint(
    method = GET,
    path = "/api/extensions/{extension_id}/debug",
    tags = ["Extensions"],
)]
pub async fn get_extension_debug_info(
    rqctx: RequestContext<Arc<ApiState>>,
    path_params: Path<ExtensionPathArgs>,
) -> Result<HttpResponseOk<DebugResponse>, HttpError> {
    let api_state = rqctx.context();
    let path = path_params.into_inner();
    let _req_metadata = api_state
        .preflight_check(
            &rqctx,
            PreflightOptions {
                bypass_auth: false,
                admin_only: true,
                allow_anonymous: false,
                requires: Requirement::Extension {
                    extension: Some(path.extension_id.clone()),
                    resource: None,
                },
                action: Action::Read,
            },
        )
        .await?;

    let extension = match api_state.running_extension(&path.extension_id) {
        Some(extension) => extension,
        None => {
            return Err(HttpError::for_bad_request(
                None,
                format!(
                    "extension_id '{}' not found or not running",
                    path.extension_id,
                ),
            ));
        }
    };

    let extension_client = new_extension_client(
        &extension.url,
        &extension.secret,
        api_state.config.extensions.verify_certs,
    )
    .map_err(|e| {
        http_error!(
            "Could not establish extension client",
            hyper::StatusCode::INTERNAL_SERVER_ERROR,
            rqctx.request_id.clone(),
            Some(e.into())
        )
    })?;

    let debug_response = extension_client
        .debug()
        .await
        .map_err(|e| {
            health::record_failed_call(api_state, &extension, &e);
            http_error!(
                "Could not query extension's debug endpoint",
                hyper::StatusCode::INTERNAL_SERVER_ERROR,
                rqctx.request_id.clone(),
                Some(e.into())
            )
        })?
        .into_inner();

    let resp = DebugResponse {
        info: debug_response.info,
    };
    Ok(HttpResponseOk(resp))
}

/// Creates a new HTTP client that is set up to talk to Gofer extensions.
pub fn new_extension_client(
    url: &str,
    token: &str,
    verify_certs: bool,
) -> Result<gofer_sdk::extension::api::Client> {
    let mut headers = header::HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        header::HeaderValue::from_str(&format!("Bearer {}", token))?,
    );

    let client = Client::builder()
        .danger_accept_invalid_certs(!verify_certs)
        .default_headers(headers)
        .build()?;

    Ok(gofer_sdk::extension::api::Client::new_with_client(
        url, client,
    ))
}

/// The role every extension's token gets.
pub fn extension_role(extension_id: &str) -> Role {
    Role {
        id: extension_role_id(extension_id),
        description: "Auto-created role for registered extension; Allows extension to access needful resources"
            .to_string(),
        grants: Grants {
            // Extensions use their object store as a database and read their own subscriptions on startup.
            extensions: vec![ExtensionGrant {
                extension: regex::escape(extension_id),
                resources: vec![ExtensionResource::Objects, ExtensionResource::Subscriptions],
                actions: vec![Action::Read, Action::Write, Action::Delete],
            }],
            namespaces: vec![
                // Allow extensions to start runs, and cancel them, like when someone presses cancel on a Github
                // check. Deleting a run is how Gofer's API cancels one. Extensions can already start runs anywhere,
                // so being able to stop them doesn't let them reach anything new.
                NamespaceGrant {
                    namespace: ".*".into(),
                    pipeline: None,
                    resources: vec![NamespaceResource::Runs],
                    actions: vec![Action::Read, Action::Write, Action::Delete],
                },
                // Provide read to most resources so that extensions can be somewhat useful. The decision here on
                // where to provide access is quite difficult, but we went with a more open model assuming that the
                // extensions are from somewhat trusted parties and not allowing TOO much access to things that can
                // really leak intellectual property.
                NamespaceGrant {
                    namespace: ".*".into(),
                    pipeline: None,
                    resources: vec![
                        NamespaceResource::Pipelines,
                        NamespaceResource::Configs,
                        NamespaceResource::Deployments,
                        NamespaceResource::Runs,
                        NamespaceResource::Subscriptions,
                        NamespaceResource::TaskExecutions,
                    ],
                    actions: vec![Action::Read],
                },
            ],
            global: vec![GlobalGrant {
                resources: vec![GlobalResource::Events],
                actions: vec![Action::Read],
            }],
        },
        system_role: true,
    }
}

async fn install_new_extension(api_state: &ApiState, registration: &Registration) -> Result<()> {
    let mut conn = api_state.storage.write_conn().await?;

    // Check to make sure extension doesn't exist already.
    match storage::extension_registrations::get(&mut conn, &registration.extension_id).await {
        Ok(_) => {
            bail!(
                "Extension with id '{}' already exists.",
                registration.extension_id.clone()
            );
        }
        Err(e) => match e {
            storage::StorageError::NotFound => {}
            _ => {
                bail!("Could not get objects from database; {:#?}", e);
            }
        },
    };

    // We need to create a new role for the extension so that it has appropriate permissions to perform actions
    // to aid the user.
    let new_role = extension_role(&registration.extension_id);

    let new_role_storage = match new_role.clone().try_into() {
        Ok(role) => role,
        Err(e) => {
            bail!("Could not create new role for new extension; {:#?}", e);
        }
    };

    if let Err(e) = storage::roles::insert(&mut conn, &new_role_storage).await {
        match e {
            storage::StorageError::Exists => {
                bail!("Could not create new role for new extension; role already exists");
            }
            _ => {
                bail!("Could not insert objects into database; {:#?}", e);
            }
        }
    };

    api_state
        .event_bus
        .clone()
        .publish(event_utils::Kind::CreatedRole {
            role_id: new_role.id.clone(),
        });

    let new_extension_storage = registration
        .clone()
        .try_into()
        .map_err(|err: anyhow::Error| {
            anyhow::anyhow!("Could not serialize objects for database; {:#?}", err)
        })?;

    storage::extension_registrations::insert(&mut conn, &new_extension_storage).await?;

    Ok(())
}
