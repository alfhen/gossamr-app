//! The `claude` command and the shell environment it runs in, found once and reused.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;

use super::binary::CliPlaces;
use super::agent_config::config_dir;
use super::backend::claude::ClaudeBackend;
use super::backend::RunBackend;
use super::cli::{ClaudeCli, SystemCli};
use super::codex::{runs_root, CodexBackend};
use super::env::RunEnv;
use super::provider_env::{ProviderEnv, ProviderState, Unavailable};
use super::repo::Git;
use crate::config::AppConfig;
use crate::connections::{self, Driver};
use crate::inbox::{Core, Lookup};
use crate::model_choice::Reason;

/// Where a CLI is looked for besides the shell's PATH: this Mac's install and app folders in the app, and none in a
/// test build, so the CLIs installed on the machine never answer a test.
pub fn cli_places(home: Option<PathBuf>) -> CliPlaces {
    if cfg!(test) {
        CliPlaces::none()
    } else {
        CliPlaces::of_this_mac(home)
    }
}

/// The CLI of `driver` in this build's places: see `CliPlaces::find`.
pub fn find_binary(driver: Driver, shell: &RunEnv) -> Option<PathBuf> {
    cli_places(dirs::home_dir()).find(driver, shell)
}

/// Git in `env`. A test build waits longer for each read, because the suite runs hundreds of tests at once.
pub fn git(env: Arc<RunEnv>) -> Git {
    #[cfg(test)]
    return Git::new(env).with_read_limit(harness::repo::testing::READ_LIMIT);
    #[cfg(not(test))]
    Git::new(env)
}

#[derive(Clone)]
pub struct Toolchain {
    pub backend: Arc<dyn RunBackend>,
    /// The captured shell environment, without any instance's login: `git` and `gh` run in it.
    pub env: Arc<RunEnv>,
    pub instance_id: String,
    pub instance_name: String,
    pub driver: Driver,
    /// Set for an instance with a folder, so the Terminal scripts run as its login too.
    pub login: Option<ProviderEnv>,
}

impl Toolchain {
    /// A toolchain whose backend knows the instance's name and whether it has a folder of its own, so a failure
    /// names the right login. `files` is where the backend keeps each run's MCP file.
    pub fn for_login(cli: Arc<dyn ClaudeCli>, env: Arc<RunEnv>, id: &str, name: &str, login: Option<ProviderEnv>, files: PathBuf) -> Self {
        let own_folder = login.as_ref().is_some_and(ProviderEnv::uses_own_folder);
        let backend = Arc::new(ClaudeBackend::new(cli.clone(), env.clone(), files, id.into(), name.into(), own_folder));
        Self { backend, env, instance_id: id.into(), instance_name: name.into(), driver: Driver::Claude, login }
    }

    /// The default instance, with the login the shell has, writing MCP files in a folder of its own.
    #[cfg(test)]
    pub fn new(cli: Arc<dyn ClaudeCli>, env: Arc<RunEnv>) -> Self {
        Self::for_login(cli, env, connections::DEFAULT_CLAUDE, "Claude", None, scratch_files())
    }

    /// This toolchain as another instance, with the backend that instance's name and login give.
    #[cfg(test)]
    pub fn into_instance(self, id: &str, name: &str, login: Option<ProviderEnv>) -> Self {
        Self::for_login(self.claude_cli(), self.env, id, name, login, scratch_files())
    }

    /// This toolchain with its backend keeping MCP files in `files`.
    #[cfg(test)]
    pub fn with_files(self, files: PathBuf) -> Self {
        Self::for_login(self.claude_cli(), self.env, &self.instance_id, &self.instance_name, self.login, files)
    }

    #[cfg(test)]
    fn claude_cli(&self) -> Arc<dyn ClaudeCli> {
        self.backend.as_any().and_then(|any| any.downcast_ref::<ClaudeBackend>()).expect("a Claude backend").cli()
    }

    /// Whether the instance has a folder of its own, which a plain `claude` in the person's Terminal doesn't use.
    pub fn has_own_folder(&self) -> bool {
        self.login.as_ref().is_some_and(ProviderEnv::uses_own_folder)
    }
}

#[cfg(test)]
fn scratch_files() -> PathBuf {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    std::env::temp_dir().join(format!("gossamr-agents-{}-{}", std::process::id(), NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolchainError {
    ClaudeMissing { instance: String, driver: Driver },
    /// The shell environment couldn't be read. Launching without it would hand the shared Claude daemon the app's
    /// own environment instead, so nothing is started.
    NoEnvironment(String),
    /// No instance has this id, or it was removed. Never answered with another instance's toolchain.
    UnknownInstance(String),
    /// The instance is off, can't run agents, or has no readable shell setup behind it: `Off`, `CantRun` or
    /// `NoShellSetup`. The words are `Reason::words`, the same ones the resolver uses.
    Unusable { reason: Reason, name: String },
    /// The instance's folder fails the rules in 6.2.
    BadFolder { name: String, problem: String },
    /// `config.json` can't be read, so no instance can be found. Not the same as a removed instance.
    ConfigUnreadable(String),
}

#[async_trait]
pub trait ToolchainSource: Send + Sync {
    /// The default instance.
    async fn get(&self) -> Result<Toolchain, ToolchainError>;

    /// The toolchain of one provider instance; refuses one that is off.
    async fn for_instance(&self, id: &str) -> Result<Toolchain, ToolchainError>;

    /// The toolchain for looking at runs already on an instance: it works whether the instance is on or off. Only a
    /// missing instance, a folder that breaks the rules, an unreadable list, no environment or no binary refuse it.
    async fn observe_instance(&self, id: &str) -> Result<Toolchain, ToolchainError> {
        self.for_instance(id).await
    }
}

type Finder = fn(Driver, &RunEnv) -> Option<PathBuf>;

/// Finds the CLI of the instance's driver on the shell environment `Core` captured, on first use. A failure is tried again next time, so
/// fixing the problem doesn't need a restart.
pub struct SystemToolchain {
    core: Arc<Core>,
    find: Finder,
    found: tokio::sync::Mutex<Option<Toolchain>>,
}

impl SystemToolchain {
    pub fn new(core: Arc<Core>) -> Self {
        Self { core, find: find_binary, found: Default::default() }
    }

    #[cfg(test)]
    pub fn with_finder(mut self, find: Finder) -> Self {
        self.find = find;
        self
    }

    async fn build(&self, id: &str, name: &str, driver: Driver, login: Option<ProviderEnv>, shell: Result<Arc<RunEnv>, String>) -> Result<Toolchain, ToolchainError> {
        let env = shell.map_err(ToolchainError::NoEnvironment)?;
        let (find, on) = (self.find, env.clone());
        let found = tokio::task::spawn_blocking(move || find(driver, &on)).await.ok().flatten();
        // On your server agents run the server's CLI, which its harness finds: this Mac needs none.
        let Some(binary) = found.or_else(|| self.core.agents_server().map(|_| PathBuf::from(driver.binary()))) else {
            self.core.shell().forget().await;
            return Err(ToolchainError::ClaudeMissing { instance: name.into(), driver });
        };
        let run_env = login.as_ref().map_or_else(|| env.clone(), |login| Arc::new(login.over(&env)));
        match driver {
            Driver::Claude => {
                let cli = Arc::new(SystemCli::new(binary, run_env));
                Ok(Toolchain::for_login(cli, env, id, name, login, config_dir(&self.core.data_dir())))
            }
            Driver::Codex => {
                let own_folder = login.as_ref().is_some_and(ProviderEnv::uses_own_folder);
                let backend = Arc::new(CodexBackend::new(binary, run_env, env.clone(), runs_root(&self.core.data_dir()), name.into(), own_folder).with_home(dirs::home_dir()));
                Ok(Toolchain { backend, env, instance_id: id.into(), instance_name: name.into(), driver, login })
            }
            Driver::Gemini => Ok(Toolchain { backend: Arc::new(super::gemini::GeminiBackend::new(binary)), env, instance_id: id.into(), instance_name: name.into(), driver, login }),
        }
    }
}

#[async_trait]
impl ToolchainSource for SystemToolchain {
    async fn get(&self) -> Result<Toolchain, ToolchainError> {
        let mut found = self.found.lock().await;
        if let Some(t) = &*found {
            return Ok(t.clone());
        }
        let name = AppConfig::load(&self.core.data_dir()).providers.into_iter().find(|p| p.id == connections::DEFAULT_CLAUDE).map_or_else(|| "Claude".to_owned(), |p| p.display_name);
        let shell = self.core.shell().get().await.map_err(|e| e.to_string());
        let t = self.build(connections::DEFAULT_CLAUDE, &name, Driver::Claude, None, shell).await?;
        // One built for your server may name a CLI this Mac lacks, so it is not kept past a move back.
        if self.core.agents_server().is_none() {
            *found = Some(t.clone());
        }
        Ok(t)
    }

    async fn for_instance(&self, id: &str) -> Result<Toolchain, ToolchainError> {
        self.open(id, false).await
    }

    async fn observe_instance(&self, id: &str) -> Result<Toolchain, ToolchainError> {
        self.open(id, true).await
    }
}

impl SystemToolchain {
    async fn open(&self, id: &str, observing: bool) -> Result<Toolchain, ToolchainError> {
        let found = if observing { self.core.lookup_provider_for_observing(id).await } else { self.core.lookup_provider(id).await };
        let (instance, state, shell) = match found {
            Lookup::Found { instance, state, shell } => (instance, state, shell),
            Lookup::Missing => return Err(ToolchainError::UnknownInstance(id.into())),
            Lookup::Unreadable(why) => return Err(ToolchainError::ConfigUnreadable(why)),
        };
        let name = instance.display_name.clone();
        match state {
            ProviderState::Off => Err(ToolchainError::Unusable { reason: Reason::Off, name }),
            ProviderState::Error(problem) => Err(ToolchainError::BadFolder { name, problem }),
            ProviderState::Unavailable(Unavailable::NoShellSetup) => Err(ToolchainError::Unusable { reason: Reason::NoShellSetup, name }),
            ProviderState::Ready(login) => self.build(&instance.id, &name, instance.driver, Some(login), shell).await,
        }
    }
}

#[cfg(test)]
pub struct FixedToolchain(pub Result<Toolchain, ToolchainError>);

#[cfg(test)]
#[async_trait]
impl ToolchainSource for FixedToolchain {
    async fn get(&self) -> Result<Toolchain, ToolchainError> {
        self.0.clone()
    }

    async fn for_instance(&self, id: &str) -> Result<Toolchain, ToolchainError> {
        match &self.0 {
            Ok(t) if t.instance_id == id => Ok(t.clone()),
            Ok(_) => Err(ToolchainError::UnknownInstance(id.into())),
            Err(e) => Err(e.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::connections::{ProviderConfig, ProviderInstance};
    use crate::inbox::testing::{fixture_with_shell, Fixture};
    use crate::runs::env::ShellCapture;
    use crate::runs::failure::Failure;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_test_build_looks_in_no_folder_of_the_machine() {
        assert!(cli_places(dirs::home_dir()).searches_no_folder());
        assert_eq!(find_binary(Driver::Codex, &RunEnv::from_pairs::<&str, &str>([])), None);
    }

    /// A `claude` that prints the login variables it was started with.
    fn fake_claude(dir: &std::path::Path) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join("claude");
        std::fs::write(&path, "#!/bin/sh\necho \"${CLAUDE_CONFIG_DIR:-unset}|${ANTHROPIC_API_KEY:-unset}\"\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn shell_printing(dir: &std::path::Path, claude: &std::path::Path) -> ShellCapture {
        let path = dir.join("fakeshell");
        let vars = format!("PATH=/usr/bin\\0FAKE_CLAUDE={}\\0CLAUDE_CONFIG_DIR=/shell/folder\\0ANTHROPIC_API_KEY=sk-shell\\0", claude.display());
        std::fs::write(&path, format!("#!/bin/sh\nprintf '\\0GOSSAMR_ENV_BEGIN\\0{vars}'\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        ShellCapture::with_shell(&path.display().to_string())
    }

    fn the_fake(_: Driver, shell: &RunEnv) -> Option<PathBuf> {
        shell.get("FAKE_CLAUDE").map(PathBuf::from)
    }

    fn add(fx: &Fixture, id: &str, driver: Driver, folder: Option<&str>, enabled: bool) {
        AppConfig::update(&fx.core.data_dir(), |config| {
            if config.providers.is_empty() {
                config.providers.push(connections::default_claude());
            }
            config.providers.push(ProviderInstance {
                id: id.into(),
                driver,
                display_name: format!("{id} name"),
                enabled,
                config: ProviderConfig { config_dir: folder.map(Into::into), ..Default::default() },
                extra: Default::default(),
            });
        })
        .unwrap();
    }

    async fn rig(tag: &str) -> (Fixture, SystemToolchain) {
        let dir = std::env::temp_dir().join(format!("gossamr-toolchain-{tag}-{}", std::process::id()));
        let claude = fake_claude(&dir);
        let fx = fixture_with_shell(shell_printing(&dir, &claude)).await;
        let tools = SystemToolchain::new(fx.core.clone()).with_finder(the_fake);
        (fx, tools)
    }

    #[tokio::test]
    async fn on_your_server_an_instance_needs_no_cli_on_this_mac() {
        let (fx, _) = rig("away").await;
        let tools = SystemToolchain::new(fx.core.clone()).with_finder(|_, _| None);
        assert!(matches!(tools.for_instance(connections::DEFAULT_CLAUDE).await, Err(ToolchainError::ClaudeMissing { .. })), "here it does");
        let served = crate::runs::link::served::Served::new(r#"{"prompt": null}"#, 4);
        fx.core.set_harness(Arc::new(crate::runs::link::served::OnServer(crate::runs::link::served::Direct { dir: served.dir.clone(), token: served.token.clone() })));
        let tc = tools.for_instance(connections::DEFAULT_CLAUDE).await.unwrap();
        assert_eq!((tc.instance_id.as_str(), tc.driver), (connections::DEFAULT_CLAUDE, Driver::Claude));
    }

    #[tokio::test]
    async fn the_default_instance_runs_claude_with_the_login_the_shell_has() {
        let (_fx, tools) = rig("default").await;
        for tc in [tools.get().await.unwrap(), tools.for_instance(connections::DEFAULT_CLAUDE).await.unwrap()] {
            assert_eq!(tc.backend.as_any().and_then(|any| any.downcast_ref::<ClaudeBackend>()).unwrap().cli().version().await.unwrap(), "/shell/folder|sk-shell");
            assert_eq!((tc.instance_id.as_str(), tc.instance_name.as_str()), ("claude", "Claude"));
        }
    }

    #[tokio::test]
    async fn a_signed_out_instance_with_a_folder_fails_preflight_in_its_own_name_with_its_own_folder_help() {
        let dir = std::env::temp_dir().join(format!("gossamr-toolchain-signedout-{}", std::process::id()));
        let claude = fake_claude(&dir);
        std::fs::write(&claude, "#!/bin/sh\necho '{\"loggedIn\":false}'\n").unwrap();
        let fx = fixture_with_shell(shell_printing(&dir, &claude)).await;
        let tools = SystemToolchain::new(fx.core.clone()).with_finder(the_fake);
        add(&fx, "claude_2", Driver::Claude, Some("~/.claude-work"), true);
        let own = tools.for_instance("claude_2").await.unwrap();
        assert_eq!(own.backend.preflight(&dir).await.err(), Some(Failure::NotSignedIn { instance: "claude_2 name".into(), own_folder: true }));
        let default = tools.for_instance(connections::DEFAULT_CLAUDE).await.unwrap();
        assert_eq!(default.backend.preflight(&dir).await.err(), Some(Failure::NotSignedIn { instance: "Claude".into(), own_folder: false }));
    }

    #[tokio::test]
    async fn an_instance_with_a_folder_runs_claude_in_its_folder_without_the_shells_keys() {
        let (fx, tools) = rig("folder").await;
        add(&fx, "claude_2", Driver::Claude, Some("~/.claude-work"), true);
        let tc = tools.for_instance("claude_2").await.unwrap();
        assert_eq!(tc.backend.as_any().and_then(|any| any.downcast_ref::<ClaudeBackend>()).unwrap().cli().version().await.unwrap(), format!("{}|unset", fx.home.join(".claude-work").display()));
        assert_eq!((tc.instance_id.as_str(), tc.instance_name.as_str()), ("claude_2", "claude_2 name"));
        assert!(tc.login.is_some());
    }

    #[tokio::test]
    async fn git_keeps_the_captured_environment_whichever_instance_asks() {
        let (fx, tools) = rig("git").await;
        add(&fx, "claude_2", Driver::Claude, Some("~/.claude-work"), true);
        let env = tools.for_instance("claude_2").await.unwrap().env;
        assert_eq!((env.get("CLAUDE_CONFIG_DIR").unwrap(), env.get("ANTHROPIC_API_KEY").unwrap()), ("/shell/folder".as_ref(), "sk-shell".as_ref()));
    }

    #[tokio::test]
    async fn an_unknown_or_removed_instance_is_an_error_and_never_the_default_toolchain() {
        let (fx, tools) = rig("unknown").await;
        add(&fx, "claude_2", Driver::Claude, Some("~/.claude-work"), true);
        assert!(tools.for_instance("claude_2").await.is_ok());
        AppConfig::update(&fx.core.data_dir(), |config| config.providers.retain(|p| p.id != "claude_2")).unwrap();
        for id in ["claude_2", "nothing"] {
            assert_eq!(tools.for_instance(id).await.err(), Some(ToolchainError::UnknownInstance(id.into())));
        }
        assert!(tools.get().await.is_ok(), "the default instance is still there");
    }

    #[tokio::test]
    async fn an_instance_that_is_off_or_has_a_bad_folder_is_unusable_and_says_which() {
        let (fx, tools) = rig("unusable").await;
        add(&fx, "off", Driver::Claude, Some("~/.claude-off"), false);
        add(&fx, "bad", Driver::Claude, Some("/tmp/outside-home"), true);
        assert_eq!(tools.for_instance("off").await.err(), Some(ToolchainError::Unusable { reason: Reason::Off, name: "off name".into() }));
        assert!(matches!(tools.for_instance("bad").await.err(), Some(ToolchainError::BadFolder { name, problem }) if name == "bad name" && problem.starts_with("This folder can't be used: ")));
    }

    #[tokio::test]
    async fn an_instance_that_is_off_is_still_observed_in_its_own_folder_and_one_with_a_bad_folder_is_not() {
        let (fx, tools) = rig("observe").await;
        add(&fx, "off", Driver::Claude, Some("~/.claude-off"), false);
        add(&fx, "bad", Driver::Claude, Some("/tmp/outside-home"), true);
        add(&fx, "bad_off", Driver::Claude, Some("/tmp/outside-home-2"), false);
        assert!(matches!(tools.for_instance("off").await.err(), Some(ToolchainError::Unusable { reason: Reason::Off, .. })));
        let tc = tools.observe_instance("off").await.unwrap();
        assert_eq!(tc.backend.as_any().and_then(|any| any.downcast_ref::<ClaudeBackend>()).unwrap().cli().version().await.unwrap(), format!("{}|unset", fx.home.join(".claude-off").display()));
        for id in ["bad", "bad_off"] {
            assert!(matches!(tools.observe_instance(id).await.err(), Some(ToolchainError::BadFolder { .. })), "{id}");
        }
    }

    #[tokio::test]
    async fn a_shell_that_cannot_be_read_stops_the_instance_that_uses_the_shells_login_and_gives_the_one_with_a_folder_no_environment() {
        let fx = fixture_with_shell(ShellCapture::with_shell("/nonexistent/shell")).await;
        let tools = SystemToolchain::new(fx.core.clone()).with_finder(the_fake);
        add(&fx, "claude_2", Driver::Claude, Some("~/.claude-work"), true);
        assert_eq!(tools.for_instance("claude").await.err(), Some(ToolchainError::Unusable { reason: Reason::NoShellSetup, name: "Claude".into() }));
        assert!(matches!(tools.for_instance("claude_2").await.err(), Some(ToolchainError::NoEnvironment(_))), "no environment to start it in");
        assert!(matches!(tools.get().await.err(), Some(ToolchainError::NoEnvironment(_))));
    }

    #[tokio::test]
    async fn a_config_that_cannot_be_read_is_not_a_removed_instance() {
        let (fx, tools) = rig("unreadable").await;
        std::fs::write(fx.core.data_dir().join("config.json"), "{ not json").unwrap();
        for id in ["claude", "claude_2"] {
            assert!(matches!(tools.for_instance(id).await.err(), Some(ToolchainError::ConfigUnreadable(_))), "{id}");
        }
    }

    #[tokio::test]
    async fn an_uncached_toolchain_reads_the_shell_once() {
        let dir = std::env::temp_dir().join(format!("gossamr-toolchain-count-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let counter = dir.join("runs");
        let _ = std::fs::remove_file(&counter);
        let shell = dir.join("failing-shell");
        std::fs::write(&shell, format!("#!/bin/sh\necho x >> '{}'\nexit 1\n", counter.display())).unwrap();
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
        let fx = fixture_with_shell(ShellCapture::with_shell(&shell.display().to_string())).await;
        let tools = SystemToolchain::new(fx.core.clone()).with_finder(the_fake);
        add(&fx, "claude_2", Driver::Claude, Some("~/.claude-work"), true);
        let runs = || std::fs::read_to_string(&counter).map_or(0, |t| t.lines().count());
        assert!(tools.get().await.is_err());
        assert_eq!(runs(), 1, "get");
        assert!(tools.for_instance("claude_2").await.is_err());
        assert_eq!(runs(), 2, "for_instance");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_missing_claude_names_the_instance_that_wanted_it() {
        let (fx, tools) = rig("missing").await;
        add(&fx, "claude_2", Driver::Claude, Some("~/.claude-work"), true);
        let tools = tools.with_finder(|_, _| None);
        assert_eq!(tools.for_instance("claude_2").await.err(), Some(ToolchainError::ClaudeMissing { instance: "claude_2 name".into(), driver: Driver::Claude }));
        assert_eq!(tools.get().await.err(), Some(ToolchainError::ClaudeMissing { instance: "Claude".into(), driver: Driver::Claude }));
    }

    #[tokio::test]
    async fn for_instance_gives_a_codex_instance_the_codex_backend() {
        let (fx, tools) = rig("codex").await;
        add(&fx, "codex", Driver::Codex, Some("~/.codex-work"), true);
        let tc = tools.for_instance("codex").await.unwrap();
        assert!(tc.backend.as_any().and_then(|any| any.downcast_ref::<CodexBackend>()).is_some());
        assert_eq!((tc.driver, tc.instance_id.as_str(), tc.instance_name.as_str()), (Driver::Codex, "codex", "codex name"));
        assert!(tc.login.is_some());
    }

    #[tokio::test]
    async fn for_instance_gives_a_gemini_instance_a_backend_that_only_names_agy() {
        let (fx, tools) = rig("gemini").await;
        add(&fx, "gemini", Driver::Gemini, None, true);
        let tools = tools.with_finder(|driver, _| Some(std::path::PathBuf::from(format!("/opt/fake/bin/{}", driver.binary()))));
        let tc = tools.for_instance("gemini").await.unwrap();
        assert_eq!((tc.driver, tc.backend.binary()), (Driver::Gemini, Some(std::path::PathBuf::from("/opt/fake/bin/agy"))));
        assert!(tc.backend.preflight_on_harness(std::path::Path::new("/w")).await.is_ok(), "the harness's driver checks agy");
        assert!(tc.backend.preflight(std::path::Path::new("/w")).await.is_err(), "and there is no old path");
    }
}
