//! `openrunner configure`: the registration flow in its order: the URL and
//! the registration token, runner-registration and the connection check, the
//! RSA key, the runner group, the name and labels, the search for a
//! registration with the same name, adding or replacing it, the work folder
//! and the files.
//!
//! `OpenRunner` keeps one directory per registration ([`Registrations`]).
//! Every check of that directory runs before the registration is added on
//! GitHub.

use std::path::PathBuf;
use std::time::Duration;

use openrunner_protocol::github::{
    Api, GitHubUrl, RequestError, RunnerEvent, Secret, Tenant, TokenKind, UrlError,
};
use openrunner_protocol::key::{KeyError, RunnerKey};
use openrunner_protocol::pipelines::{
    self, AgentError, ExistingAgent, NewAgent, NoLabels, Pipelines, Pool, PoolError, Registered,
};
use openrunner_protocol::runner_admin::ExistingRunner;
use openrunner_protocol::vss;
use reqwest::Client;

use crate::command::{CommandSettings, PromptError, Terminal};
use crate::registration::{
    OAuthCredentials, ProtocolFlow, Registration, RunnerOptions, RunnerSettings,
};
use crate::registrations::{Registrations, Staging, StoreError};

/// What this host reports about itself.
#[derive(Clone, Debug)]
pub struct Host {
    /// The default name: the machine name, else `myrunner`.
    pub default_name: String,
    /// The version sent to the server.
    pub version: String,
    /// Operating system label (`Linux` or `macOS`).
    pub os: String,
    pub os_description: String,
    /// The architecture label, such as `X64`.
    pub architecture: String,
    /// The system label that marks an `OpenRunner` registration.
    pub label: String,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigureError {
    #[error(transparent)]
    Prompt(#[from] PromptError),
    #[error(transparent)]
    Url(#[from] UrlError),
    #[error(transparent)]
    Request(#[from] RequestError),
    #[error(transparent)]
    Agent(#[from] AgentError),
    #[error(transparent)]
    Pool(#[from] PoolError),
    #[error(transparent)]
    Labels(#[from] NoLabels),
    #[error(transparent)]
    Key(#[from] KeyError),
    #[error("the RSA key generation stopped: {0}")]
    KeyTask(#[from] tokio::task::JoinError),
    #[error(transparent)]
    Store(#[from] StoreError),
    /// A registration with this name exists on GitHub.
    #[error("A runner exists with the same name {0}.")]
    RunnerExists(String),
    #[error("{error}; {cleanup}")]
    Cleanup {
        error: Box<ConfigureError>,
        cleanup: StoreError,
    },
    #[error(
        "runner {name} (id {agent_id}) is registered in runner group {pool_id}, but its files were not saved: {source}; remove it before you configure again"
    )]
    NotSaved {
        name: String,
        agent_id: u64,
        pool_id: i32,
        source: Box<ConfigureError>,
    },
}

/// One configure, from the first prompt to the saved files.
pub struct Configure<T> {
    pub command: CommandSettings<T>,
    pub api: Api,
    pub client: Client,
    pub store: Registrations,
    pub host: Host,
    /// The registration directory name; the name on GitHub when absent.
    pub registration: Option<String>,
    /// The number on GitHub of the one registration that may be replaced;
    /// any one when absent.
    pub replace_only: Option<u64>,
    /// The retries of the pipelines connection.
    pub policy: vss::Policy,
    /// Turns each pipelines retry wait into the time slept; tests sleep zero.
    pub pause: fn(Duration) -> Duration,
}

/// The result of the authentication section.
struct Connection {
    url: GitHubUrl,
    token: Secret,
    tenant: Tenant,
}

/// A registration added on GitHub whose files wait in `staging`.
struct Added {
    name: String,
    registered: Registered,
    staging: Staging,
}

impl<T: Terminal> Configure<T> {
    /// Runs the configure; returns the registration directory.
    ///
    /// # Errors
    ///
    /// Fails on any configure error. An error after the registration was
    /// added on GitHub names it, and it then has to be removed.
    pub async fn run(mut self) -> Result<PathBuf, ConfigureError> {
        // A fixed directory name is checked before anything is sent: the add
        // loop would ask for another name, which does not change it.
        if let Some(name) = &self.registration {
            self.store.check(name, self.command.replace_given())?;
        }
        let connection = self.connect().await?;
        // RSACryptoServiceProvider(2048), off the runtime thread.
        let key = tokio::task::spawn_blocking(RunnerKey::generate).await??;
        self.command.write_section("Runner Registration")?;
        if connection.tenant.use_runner_admin_flow {
            let server = AdminServer {
                api: self.api.clone(),
                url: connection.url.clone(),
                token: connection.token.clone(),
            };
            self.register(&server, &connection, &key).await
        } else {
            let server = PipelinesServer(Pipelines::with_pause(
                &connection.tenant,
                self.policy,
                self.pause,
            ));
            self.register(&server, &connection, &key).await
        }
    }

    /// The authentication section: only
    /// the connection check is asked again; a token or tenant error ends
    /// the configure.
    async fn connect(&mut self) -> Result<Connection, ConfigureError> {
        self.command.write_section("Authentication")?;
        loop {
            let connection = self.authenticate().await?;
            match self.check_connection(&connection.tenant).await {
                Ok(()) => {
                    self.command.write_line("")?;
                    self.command.write_success("Connected to GitHub")?;
                    return Ok(connection);
                }
                Err(error) => self.connect_failed(error)?,
            }
        }
    }

    /// The URL, the registration token and runner-registration.
    async fn authenticate(&mut self) -> Result<Connection, ConfigureError> {
        let url = GitHubUrl::parse(&self.command.get_url()?)?;
        let token = self.registration_token(&url).await?;
        let tenant = self
            .api
            .tenant(&self.client, &url, &token, RunnerEvent::Register)
            .await?;
        Ok(Connection { url, token, tenant })
    }

    /// Unattended, a failed connection check ends the configure; otherwise
    /// it is printed and the loop asks again.
    fn connect_failed(&mut self, error: RequestError) -> Result<(), ConfigureError> {
        if self.command.unattended() {
            return Err(error.into());
        }
        self.command.write_error(&error.to_string())?;
        self.command
            .write_error("Failed to connect.  Try again or ctrl-c to quit")?;
        Ok(self.command.write_line("")?)
    }

    /// The registration token: from `--pat` through the API, else asked.
    async fn registration_token(&mut self, url: &GitHubUrl) -> Result<Secret, ConfigureError> {
        let Some(pat) = self.command.get_pat() else {
            return Ok(Secret::new(self.command.get_runner_register_token()?));
        };
        let pat = Secret::new(pat);
        Ok(self
            .api
            .runner_token(&self.client, url, &pat, TokenKind::Registration)
            .await?)
    }

    /// The connection check on the pipelines path; the runner-admin path has
    /// nothing to check.
    async fn check_connection(&self, tenant: &Tenant) -> Result<(), RequestError> {
        if tenant.use_runner_admin_flow {
            return Ok(());
        }
        Pipelines::with_pause(tenant, self.policy, self.pause)
            .connect(&self.client)
            .await
    }

    async fn register<S: Server>(
        &mut self,
        server: &S,
        connection: &Connection,
        key: &RunnerKey,
    ) -> Result<PathBuf, ConfigureError> {
        let pools = server.pools(&self.client).await?;
        let pool = self.choose_pool(&pools)?;
        let added = self.add_runner(server, &pool, key).await?;
        self.save(connection, &pool, key, added)
    }

    /// The runner group: asked only when
    /// a self-hosted group exists, with the default group as the default.
    fn choose_pool(&mut self, pools: &[Pool]) -> Result<Pool, ConfigureError> {
        let mut group = None;
        if pools.iter().any(|pool| !pool.is_hosted) {
            let default = pools.iter().find(|pool| pool.is_internal);
            let name = self
                .command
                .get_runner_group_name(default.map(|pool| pool.name.as_str()))?;
            self.command.write_line("")?;
            group = Some(name);
        }
        Ok(pipelines::choose_pool(pools, group.as_deref())?.clone())
    }

    /// The add loop: when not
    /// unattended, a failed add or a declined replace asks the name again.
    async fn add_runner<S: Server>(
        &mut self,
        server: &S,
        pool: &Pool,
        key: &RunnerKey,
    ) -> Result<Added, ConfigureError> {
        loop {
            let name = self.command.get_runner_name(&self.host.default_name)?;
            self.command.write_line("")?;
            let system = [
                "self-hosted",
                self.host.os.as_str(),
                self.host.architecture.as_str(),
                self.host.label.as_str(),
            ];
            let labels = self.command.get_labels(&system)?;
            self.command.write_line("")?;
            if let Some(added) = self.attempt(server, pool, key, name, &labels).await? {
                return Ok(added);
            }
        }
    }

    /// One pass of the add loop; `None` asks again.
    async fn attempt<S: Server>(
        &mut self,
        server: &S,
        pool: &Pool,
        key: &RunnerKey,
        name: String,
        labels: &[String],
    ) -> Result<Option<Added>, ConfigureError> {
        let Some(existing) = server.find(&self.client, &name).await? else {
            let agent = self.new_agent(name, labels, key)?;
            let result = self.submit(server, pool, &agent, None).await;
            return self.settle(
                result,
                "Runner successfully added",
                "Failed to add the runner. Try again or ctrl-c to quit",
            );
        };
        self.command
            .write_line("A runner exists with the same name")?;
        let number = S::number(&existing);
        let is_allowed = self.replace_only.is_none_or(|only| only == number);
        if is_allowed && self.command.get_replace()? {
            let agent = self.new_agent(name, labels, key)?;
            let result = self.submit(server, pool, &agent, Some(&existing)).await;
            return self.settle(
                result,
                "Successfully replaced the runner",
                "Failed to replace the runner.  Try again or ctrl-c to quit",
            );
        }
        if self.command.unattended() {
            return Err(ConfigureError::RunnerExists(name));
        }
        Ok(None)
    }

    /// A new agent, or the existing one updated.
    fn new_agent(
        &self,
        name: String,
        labels: &[String],
        key: &RunnerKey,
    ) -> Result<NewAgent, NoLabels> {
        Ok(NewAgent {
            labels: pipelines::labels(
                &self.host.os,
                &self.host.architecture,
                &self.host.label,
                labels,
                self.command.no_default_labels(),
            )?,
            name,
            public_key: key.public_key(),
            version: self.host.version.clone(),
            os_description: self.host.os_description.clone(),
            ephemeral: self.command.ephemeral(),
            disable_update: self.command.disable_update(),
        })
    }

    /// Prepares the registration directory, then adds or replaces the
    /// registration; the directory is removed again when that fails.
    async fn submit<S: Server>(
        &self,
        server: &S,
        pool: &Pool,
        agent: &NewAgent,
        existing: Option<&S::Existing>,
    ) -> Result<Added, ConfigureError> {
        let replace = existing.is_some() || self.command.replace_given();
        let dir = self.registration.as_deref().unwrap_or(&agent.name);
        let staging = self.store.prepare(dir, replace)?;
        let result = match existing {
            Some(existing) => server.replace(&self.client, pool.id, existing, agent).await,
            None => server.add(&self.client, pool.id, agent).await,
        };
        match result {
            Ok(registered) => Ok(Added {
                name: agent.name.clone(),
                registered,
                staging,
            }),
            Err(error) => Err(discarded(staging, error.into())),
        }
    }

    /// The `try` of the add loop: success is printed; unattended, an error
    /// ends the configure, otherwise it is printed and the loop asks again.
    fn settle(
        &mut self,
        result: Result<Added, ConfigureError>,
        success: &str,
        failure: &str,
    ) -> Result<Option<Added>, ConfigureError> {
        match result {
            Ok(added) => match self.command.write_success(success) {
                Ok(()) => Ok(Some(added)),
                Err(error) => Err(abandoned(added, error.into())),
            },
            Err(error) if !self.command.unattended() => {
                self.command.write_error(&error.to_string())?;
                self.command.write_error(failure)?;
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    /// The registration settings and the files.
    fn save(
        &mut self,
        connection: &Connection,
        pool: &Pool,
        key: &RunnerKey,
        added: Added,
    ) -> Result<PathBuf, ConfigureError> {
        let work = match self.work_folder() {
            Ok(work) => work,
            Err(error) => return Err(abandoned(added, error)),
        };
        let options = RunnerOptions {
            disable_update: self.command.disable_update(),
            ephemeral: self.command.ephemeral(),
        };
        let registration = registration(connection, pool, key, &added, options, work);
        let Added {
            name,
            registered,
            staging,
            ..
        } = added;
        let dir = staging
            .commit(&registration)
            .map_err(|error| not_saved(name, &registered, error.into()))?;
        self.command.write_line("")?;
        self.command.write_success("Settings Saved.")?;
        self.command.write_line("")?;
        Ok(dir)
    }

    fn work_folder(&mut self) -> Result<String, ConfigureError> {
        self.command.write_section("Runner settings")?;
        Ok(self.command.get_work()?)
    }
}

/// `.runner`, `.credentials` and `.credentials_rsaparams` of a
/// registration.
fn registration(
    connection: &Connection,
    pool: &Pool,
    key: &RunnerKey,
    added: &Added,
    options: RunnerOptions,
    work: String,
) -> Registration {
    let registered = &added.registered;
    let settings = RunnerSettings {
        // OpenRunner registers on github.com only.
        is_hosted_server: Some(true),
        agent_id: registered.agent_id,
        agent_name: added.name.clone(),
        skip_session_recover: false,
        pool_id: pool.id,
        pool_name: Some(pool.name.clone()),
        options,
        server_url: Some(connection.tenant.url.to_string()),
        github_url: Some(connection.url.as_str().to_owned()),
        work_folder: Some(work),
        flow: ProtocolFlow {
            use_v2_flow: registered.use_v2_flow,
            use_runner_admin_flow: connection.tenant.use_runner_admin_flow,
        },
        server_url_v2: registered.server_url_v2.as_ref().map(ToString::to_string),
    };
    let credentials = OAuthCredentials {
        client_id: registered.client_id.clone(),
        authorization_url: registered.authorization_url.to_string(),
        oauth_endpoint_url: None,
        require_fips_cryptography: registered.require_fips_cryptography,
        enable_auth_migration_by_default: registered.authorization_url_v2.is_some(),
        authorization_url_v2: registered
            .authorization_url_v2
            .as_ref()
            .map(ToString::to_string),
    };
    Registration {
        settings,
        credentials,
        rsa: key.parameters().clone(),
    }
}

/// `error`, after the staging directory is removed.
fn discarded(staging: Staging, error: ConfigureError) -> ConfigureError {
    match staging.discard() {
        Ok(()) => error,
        Err(cleanup) => ConfigureError::Cleanup {
            error: Box::new(error),
            cleanup,
        },
    }
}

/// A failure after the registration was added: the staging directory is
/// removed and the error names the registration.
fn abandoned(added: Added, error: ConfigureError) -> ConfigureError {
    let Added {
        name,
        registered,
        staging,
    } = added;
    not_saved(name, &registered, discarded(staging, error))
}

fn not_saved(name: String, registered: &Registered, error: ConfigureError) -> ConfigureError {
    ConfigureError::NotSaved {
        name,
        agent_id: registered.agent_id,
        pool_id: registered.pool_id,
        source: Box::new(error),
    }
}

/// The calls that differ between the pipelines and the runner-admin path.
trait Server {
    /// A registration the name search found.
    type Existing;

    /// The number of `existing` on GitHub.
    fn number(existing: &Self::Existing) -> u64;

    async fn pools(&self, client: &Client) -> Result<Vec<Pool>, RequestError>;

    async fn find(
        &self,
        client: &Client,
        name: &str,
    ) -> Result<Option<Self::Existing>, RequestError>;

    async fn add(
        &self,
        client: &Client,
        pool_id: i32,
        agent: &NewAgent,
    ) -> Result<Registered, AgentError>;

    async fn replace(
        &self,
        client: &Client,
        pool_id: i32,
        existing: &Self::Existing,
        agent: &NewAgent,
    ) -> Result<Registered, AgentError>;
}

struct PipelinesServer(Pipelines);

impl Server for PipelinesServer {
    type Existing = ExistingAgent;

    fn number(existing: &ExistingAgent) -> u64 {
        existing.id
    }

    async fn pools(&self, client: &Client) -> Result<Vec<Pool>, RequestError> {
        self.0.pools(client).await
    }

    async fn find(
        &self,
        client: &Client,
        name: &str,
    ) -> Result<Option<ExistingAgent>, RequestError> {
        self.0.find_agent(client, name).await
    }

    async fn add(
        &self,
        client: &Client,
        pool_id: i32,
        agent: &NewAgent,
    ) -> Result<Registered, AgentError> {
        self.0.add(client, pool_id, agent).await
    }

    async fn replace(
        &self,
        client: &Client,
        pool_id: i32,
        existing: &ExistingAgent,
        agent: &NewAgent,
    ) -> Result<Registered, AgentError> {
        self.0.replace(client, pool_id, existing, agent).await
    }
}

/// The runner-admin calls carry the registration token.
struct AdminServer {
    api: Api,
    url: GitHubUrl,
    token: Secret,
}

impl Server for AdminServer {
    type Existing = ExistingRunner;

    fn number(existing: &ExistingRunner) -> u64 {
        existing.id
    }

    async fn pools(&self, client: &Client) -> Result<Vec<Pool>, RequestError> {
        self.api.runner_groups(client, &self.url, &self.token).await
    }

    async fn find(
        &self,
        client: &Client,
        name: &str,
    ) -> Result<Option<ExistingRunner>, RequestError> {
        self.api
            .find_runner(client, &self.url, &self.token, name)
            .await
    }

    async fn add(
        &self,
        client: &Client,
        pool_id: i32,
        agent: &NewAgent,
    ) -> Result<Registered, AgentError> {
        self.api
            .add_runner(client, &self.url, &self.token, pool_id, agent)
            .await
    }

    async fn replace(
        &self,
        client: &Client,
        pool_id: i32,
        existing: &ExistingRunner,
        agent: &NewAgent,
    ) -> Result<Registered, AgentError> {
        self.api
            .replace_runner(client, &self.url, &self.token, pool_id, existing, agent)
            .await
    }
}

#[cfg(test)]
#[path = "configure_tests.rs"]
pub(crate) mod tests;
