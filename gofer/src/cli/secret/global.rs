use crate::api::is_valid_store_key;
use crate::cli::{Cli, rail, rail_table};
use anyhow::{Context, Result};
use clap::{Args, Subcommand};
use colored::Colorize;
use comfy_table::{Cell, CellAlignment, Color, ContentArrangement};
use polyfmt::{println, success};

#[derive(Debug, Args, Clone)]
pub struct GlobalSecretSubcommands {
    #[clap(subcommand)]
    pub command: GlobalSecretCommands,
}

#[derive(Debug, Subcommand, Clone)]
pub enum GlobalSecretCommands {
    /// View keys from the global secret store.
    List,

    /// Read a secret from the global secret store.
    Get {
        /// The secret's key.
        key: String,

        /// Include secret in plaintext.
        #[arg(short, long, default_value = "false")]
        include_secret: bool,
    },

    /// Write a secret to the global secret store.
    ///
    /// Leave out the secret to be prompted for it, which keeps it out of your shell history. You can also pipe in
    /// a value or a whole file. Trailing newlines are trimmed.
    ///
    /// Global secrets are namespaced to allow the segregation of global secrets among different groups.
    /// These namespaces strings are regexes that must match the entire namespace id; '-n "prod"' matches
    /// "prod" but not "prod-sandbox".
    ///
    /// By default, omitting the namespace allows it to match ALL namespaces.
    ///
    /// For example an environment that uses prefixes to separate minor teams within an organization might look
    /// something like this: "ops-teama", "ops-teamb".
    ///
    /// In this case a global secret can be assigned to a specific team by just using the flag '-n "ops-teama"'. In the
    /// case that you had a global secret that need to be shared amongst all ops teams you could simply write a
    /// namespace filter that has a prefix like so '-n "ops-.*"'.
    #[command(after_help = crate::cli::examples(&[
        "gofer secret global put mysecret",
        "gofer secret global put mysecret < secret.txt",
        r#"gofer secret global put mysecret -n "ops-.*""#,
    ]))]
    Put {
        /// The key to store the secret under. Up to 128 letters, numbers, underscores, dots, and hyphens.
        key: String,

        /// Plain text value. Leave it out (or pass '@') to read from stdin or be prompted.
        secret: Option<String>,

        /// List of namespaces allowed to access this secret. Accepts regexes.
        #[arg(short, long, default_value = ".*")]
        namespaces: Vec<String>,

        /// Replace value if it exists.
        #[arg(short, long, default_value = "false")]
        force: bool,

        /// Show the secret as you type it at the prompt.
        #[arg(long, default_value = "false")]
        echo: bool,
    },
}

impl Cli {
    pub async fn handle_global_secret_subcommands(
        &self,
        command: GlobalSecretSubcommands,
    ) -> Result<()> {
        let cmds = command.command;
        match cmds {
            GlobalSecretCommands::List => self.global_secret_list().await,
            GlobalSecretCommands::Get {
                key,
                include_secret,
            } => self.global_secret_get(&key, include_secret).await,
            GlobalSecretCommands::Put {
                key,
                secret,
                namespaces,
                force,
                echo,
            } => {
                self.global_secret_put(&key, secret, namespaces, force, echo)
                    .await
            }
        }
    }
}

impl Cli {
    pub async fn global_secret_list(&self) -> Result<()> {
        let secrets = self
            .client
            .list_global_secrets()
            .await
            .context("Could not successfully retrieve global secrets from Gofer api")?
            .into_inner()
            .secrets;

        let mut table = comfy_table::Table::new();
        table
            .load_style(comfy_table::presets::ASCII_MARKDOWN)
            .set_content_arrangement(ContentArrangement::Dynamic)
            .set_header(vec![
                Cell::new("key")
                    .set_alignment(CellAlignment::Center)
                    .fg(Color::Blue),
                Cell::new("namespaces")
                    .set_alignment(CellAlignment::Center)
                    .fg(Color::Blue),
                Cell::new("created")
                    .set_alignment(CellAlignment::Center)
                    .fg(Color::Blue),
            ]);

        for secret in secrets {
            table.add_row(vec![
                Cell::new(secret.key).fg(Color::Green),
                Cell::new(format!("{:?}", secret.namespaces)),
                Cell::new(
                    self.format_time(secret.created)
                        .unwrap_or("Unknown".to_string()),
                ),
            ]);
        }

        println!("{}", &table.to_string());
        Ok(())
    }

    pub async fn global_secret_get(&self, key: &str, include_secret: bool) -> Result<()> {
        let secret = self
            .client
            .get_global_secret(key, include_secret)
            .await
            .context("Could not successfully retrieve secret from Gofer api")?;

        const TEMPLATE: &str = r#"
  {{ vertical_line }} Value: {{ secret }}
  {{ vertical_line }} Created {{ created }}

  $ Allowed Namespaces:
  {%- for line in namespaces %}
  {{ line }}
  {%- endfor %}
"#;

        let mut tera = tera::Tera::default();
        tera.add_raw_template("main", TEMPLATE)
            .context("Failed to render context")?;

        let mut context = tera::Context::new();
        context.insert("vertical_line", &rail());
        context.insert(
            "secret",
            &secret.secret.clone().unwrap_or("[Redacted]".into()),
        );
        context.insert(
            "namespaces",
            &rail_table(
                &[],
                secret
                    .metadata
                    .namespaces
                    .iter()
                    .map(|namespace| vec![Cell::new(namespace).fg(Color::Blue)])
                    .collect(),
            ),
        );
        context.insert(
            "created",
            &self
                .format_time(secret.metadata.created)
                .unwrap_or("Unknown".to_string()),
        );

        let content = tera.render("main", &context)?;
        println!("  Secret {}", secret.metadata.key.cyan());
        println!("{}", content.trim_end());
        Ok(())
    }

    pub async fn global_secret_put(
        &self,
        key: &str,
        secret: Option<String>,
        namespaces: Vec<String>,
        force: bool,
        echo: bool,
    ) -> Result<()> {
        // Check the key first so nobody types out a secret only to have it rejected. This is the same check the API
        // makes, so the two can't disagree about what a valid key is.
        is_valid_store_key(key).context("invalid key name")?;

        let secret_input = super::resolve_secret(secret, echo)?;

        self.client
            .put_global_secret(&gofer_sdk::api::types::PutGlobalSecretRequest {
                content: secret_input,
                force,
                key: key.into(),
                namespaces,
            })
            .await
            .context("Could not insert global secret")?;

        success!("Successfully inserted new secret '{}'", key);

        Ok(())
    }
}
