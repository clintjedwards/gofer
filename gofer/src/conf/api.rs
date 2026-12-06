use crate::conf::{ConfigType, size::SizeLimit};
use crate::{containers, images, object_store, secret_store};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

// Adding, removing or changing a key here means updating default_api_config.toml and
// gofer/docs/src/ref/server_configuration/configuration_reference.md too; that page is hand written.
const DEFAULT_API_CONFIG: &str = include_str!("./default_api_config.toml");

/// The secret store encryption key in default_api_config.toml. It's public, so `gofer service info` warns about any
/// server still using it. Obviously, this needs to be kept in sync with the default.
pub const DEFAULT_SECRET_ENCRYPTION_KEY: &str = "changemechangemechangemechangeme";

#[derive(Deserialize, Default, Debug, Clone)]
pub struct ApiConfig {
    pub api: Api,
    pub development: Development,
    pub docker: containers::Config,
    pub extensions: Extensions,
    pub external_events: ExternalEvents,
    pub images: images::Config,
    pub server: Server,
    pub object_store: ObjectStore,
    pub secret_store: SecretStore,
}

#[derive(Deserialize, Default, Debug, Clone)]
pub struct Api {
    /// The limit automatically imposed if the pipeline does not define a limit. 0 is unlimited.
    pub pipeline_run_concurrency_limit: u64,

    /// The limit of how many runs can be in progress at a single time across all of Gofer. 0 is unlimited.
    pub global_run_concurrency_limit: u64,

    /// Controls how long Gofer will hold onto events before discarding them (in seconds).
    /// This is important factor in disk space and memory footprint.
    ///
    /// Example: Rough math on a 5,000 pipeline Gofer instance with a full 6 months of retention
    ///  puts the memory and storage footprint at about 9 GB.
    pub event_log_retention_seconds: u64,

    /// How often the background process for pruning events should run (in seconds).
    pub event_prune_interval_seconds: u64,

    /// The entire service's log level including extensions.
    pub log_level: String,

    /// The total amount of runs before logs of the oldest run will be deleted.
    pub task_execution_log_retention_runs: u64,

    /// Directory to store task execution log files.
    pub task_execution_logs_dir: String,

    /// Time in seconds Docker will wait for a normal user container(not-trigger containers)
    /// to stop. When the timeout is reached the container will be forcefully terminated.
    /// You can you use a timeout of 0 to convey that no timeout should be specified and the
    /// containers should instantly be killed.
    pub task_execution_stop_timeout_seconds: u64,

    /// The longest, in seconds, a task's container can run before Gofer stops it and fails the task. Applies to
    /// tasks that don't set their own timeout and caps the ones that do. 0 is unlimited.
    pub task_execution_max_timeout_seconds: u64,

    /// Lets users open a shell inside a running task execution's container. Anyone with write access to a
    /// pipeline's task executions can run any command in its containers, so operators may want to turn this off.
    pub allow_task_attach: bool,
}

#[derive(Deserialize, Default, Debug, Clone)]
pub struct Development {
    /// Tells the logging package to use human readable output.
    pub pretty_logging: bool,

    /// Turns off authentication.
    pub bypass_auth: bool,

    /// Automatically loads localhost certs for development.
    pub use_included_certs: bool,
}

#[derive(Deserialize, Default, Debug, Clone)]
pub struct Extensions {
    /// The extensions Gofer should run. Gofer always installs its default extensions (cron and interval) on top of
    /// this list; add an entry with the same id to change their settings or set `enabled = false` to turn one off.
    #[serde(default)]
    pub install: Vec<ExtensionInstall>,

    /// The time Docker will wait for an extension container to stop. After this period Gofer will attempt to
    /// force stop the container.
    pub stop_timeout_seconds: u64,

    /// These are the paths to the certificate pieces the server will pass to each extension such that it can use.
    pub use_tls: bool,
    pub tls_cert_path: Option<String>,
    pub tls_key_path: Option<String>,

    /// When attempting to communicate from Gofer to an extension verify the cert is correct and known.
    pub verify_certs: bool,

    /// How often, in seconds, Gofer checks that each running extension still answers.
    pub health_check_interval_seconds: u64,

    /// Failed health checks in a row before Gofer restarts the extension or marks it failed. The first failed check
    /// already marks it degraded.
    pub health_check_failures_before_action: u32,

    /// Restart an extension that keeps failing health checks. When off, it's marked failed instead.
    pub health_check_auto_restart: bool,

    /// How many restarts to try before giving up and marking the extension failed. The count resets once the
    /// extension passes a check.
    pub health_check_max_restarts: u32,
}

/// One `[[extensions.install]]` entry.
#[derive(Deserialize, Serialize, Debug, Clone, PartialEq, Eq)]
pub struct ExtensionInstall {
    /// Unique id for the extension. Pipelines subscribe to an extension by this id, so it should stay the same
    /// across upgrades.
    pub id: String,

    /// Where to find the extension's manifest: an https URL or a path on the server. Optional for Gofer's default
    /// extensions, which already know where their manifest lives.
    #[serde(default)]
    pub manifest: Option<String>,

    #[serde(default = "default_true")]
    pub enabled: bool,

    /// Values for the extension's config params, as listed in its manifest. Params marked secret must be a global
    /// secret reference like `global_secret{{github-app-key}}`.
    #[serde(default)]
    pub settings: BTreeMap<String, String>,

    /// Extra roles to give the extension's token, beyond the role every extension gets.
    #[serde(default)]
    pub additional_roles: Vec<String>,

    /// Credentials for pulling the extension's image from a private registry. `pass` must be a global secret
    /// reference.
    #[serde(default)]
    pub registry_auth: Option<ExtensionRegistryAuth>,
}

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq, Eq)]
pub struct ExtensionRegistryAuth {
    pub user: String,
    pub pass: String,
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize, Default, Debug, Clone)]
pub struct ExternalEvents {
    pub enable: bool,
    pub bind_address: String,
    pub use_tls: bool,
    pub tls_cert_path: Option<String>,
    pub tls_key_path: Option<String>,
}

#[derive(Deserialize, Default, Debug, Clone)]
pub struct Server {
    /// The bind address the server will listen on. Ex: 0.0.0.0:8080
    pub bind_address: String,

    /// URL for the Gofer API that can be contacted by extensions. This is important due to extensions likely being
    /// part of a local network and as such they need a different address than the one users reach Gofer at.
    ///
    /// For example, development for Gofer is done locally and that requires us to set this address to the 'docker host'
    /// address such that when extensions make a request they make it through the proper network stack.
    pub extension_address: String,

    /// Path to Gofer's database.
    pub storage_path: String,

    /// These are the paths to the certificate pieces the server needs to use for TLS.
    pub use_tls: bool,
    pub tls_cert_path: Option<String>,
    pub tls_key_path: Option<String>,
}

#[derive(Deserialize, Default, Debug, Clone)]
pub struct ObjectStore {
    /// The ObjectStore engine used by the backend.
    pub engine: object_store::Engine,

    /// The most space all pipeline and extension objects can take up together. Uploads that would go over it are
    /// refused. `auto` lets the engine work it out; for the filesystem engine that's 90% of the disk's total size.
    pub max_size: SizeLimit,

    /// The most space each pipeline's objects can take up. Uploads that would go over it are refused. Can't be
    /// `auto`.
    pub pipeline_max_size: SizeLimit,

    pub filesystem: Option<object_store::filesystem::Config>,
}

#[derive(Deserialize, Default, Debug, Clone)]
pub struct SecretStore {
    /// The SecretStore engine used by the backend.
    pub engine: secret_store::Engine,
    pub sqlite: Option<secret_store::sqlite::Config>,
}

impl ConfigType for ApiConfig {
    fn default_config() -> &'static str {
        DEFAULT_API_CONFIG
    }

    fn config_paths() -> Vec<std::path::PathBuf> {
        vec![PathBuf::from("/etc/gofer/gofer_web.toml")]
    }

    fn env_prefix() -> &'static str {
        "GOFER_WEB_"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conf::Configuration;
    use figment::Jail;

    #[test]
    #[allow(clippy::result_large_err)]
    fn object_store_size_limits() {
        Jail::expect_with(|jail| {
            let config = Configuration::<ApiConfig>::load(None).unwrap();
            assert_eq!(config.object_store.max_size, SizeLimit::Auto);
            assert_eq!(
                config.object_store.pipeline_max_size,
                SizeLimit::Bytes(20_000_000_000)
            );

            jail.set_env("GOFER_WEB_OBJECT_STORE__MAX_SIZE", "2KiB");
            jail.set_env("GOFER_WEB_OBJECT_STORE__PIPELINE_MAX_SIZE", "10b");
            let config = Configuration::<ApiConfig>::load(None).unwrap();
            assert_eq!(config.object_store.max_size, SizeLimit::Bytes(2048));
            assert_eq!(config.object_store.pipeline_max_size, SizeLimit::Bytes(10));

            jail.set_env("GOFER_WEB_OBJECT_STORE__PIPELINE_MAX_SIZE", "5gn");
            assert!(Configuration::<ApiConfig>::load(None).is_err());

            // Figment turns this into an integer before we see it, and it still has to be refused for having no unit.
            jail.set_env("GOFER_WEB_OBJECT_STORE__PIPELINE_MAX_SIZE", "1024");
            assert!(Configuration::<ApiConfig>::load(None).is_err());
            Ok(())
        });
    }

    #[test]
    #[allow(clippy::result_large_err)]
    fn default_secret_encryption_key_matches() {
        Jail::expect_with(|_| {
            let config = Configuration::<ApiConfig>::load(None).unwrap();
            assert_eq!(
                config.secret_store.sqlite.unwrap().encryption_key,
                DEFAULT_SECRET_ENCRYPTION_KEY
            );
            Ok(())
        });
    }

    // Arrays of tables can be set through env vars too, which is handy for pointing an extension at a local
    // manifest without touching the config file.
    #[test]
    #[allow(clippy::result_large_err)]
    fn extension_installs_from_environment_variables() {
        Jail::expect_with(|jail| {
            jail.set_env(
                "GOFER_WEB_EXTENSIONS__INSTALL",
                r#"[{id="cron",manifest="../containers/extensions/cron/manifest.toml"},{id="interval",enabled=false}]"#,
            );

            let config = Configuration::<ApiConfig>::load(None).unwrap();
            let install = &config.extensions.install;

            assert_eq!(install.len(), 2);
            assert_eq!(install[0].id, "cron");
            assert_eq!(
                install[0].manifest.as_deref(),
                Some("../containers/extensions/cron/manifest.toml")
            );
            assert!(install[0].enabled);
            assert!(!install[1].enabled);
            Ok(())
        });
    }
}
