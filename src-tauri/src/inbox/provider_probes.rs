//! Core's side of the provider probes: when each provider instance is asked how its login stands, and the last answer.
//! They run apart from the Jira and GitHub probes (`probes.last`), so a slow `claude` holds up nothing else.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::{Core, Probe};
use crate::connections::ProviderInstance;
use crate::probe::{Snapshot, State};
use harness::provider_probe::{self, Folder, Timeouts};
use crate::runs::env::RunEnv;
use crate::runs::link::Connect;
use crate::runs::provider_env::ProviderState;
use crate::runs::provider_folder;

/// A window focus asks again only when the last answer was not `ready` or is older than this.
const FOCUS_AFTER: Duration = Duration::from_secs(5 * 60);

struct Answer {
    snapshot: Snapshot,
    /// The folder the instance had when asked, so a changed folder is never answered from here.
    folder: Option<String>,
    at: Instant,
}

#[derive(Default)]
pub(super) struct ProviderProbes {
    answers: Mutex<HashMap<String, Answer>>,
    /// One lock per instance, held while it is probed, so two triggers never run its CLI at once.
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// The harness agents run on, which answers for its own logins while it is on your server.
    harness: std::sync::OnceLock<Arc<dyn Connect>>,
}

impl Core {
    /// Agents and Pip run on the harness `connect` reaches.
    pub fn set_harness(&self, connect: Arc<dyn Connect>) {
        let _ = self.provider_probes.harness.set(connect);
    }

    /// The host of the server agents run on, while it is not this Mac.
    pub fn agents_server(&self) -> Option<String> {
        self.provider_probes.harness.get().and_then(|connect| connect.server())
    }

    /// How the login of `driver` in `folder`, as typed, stands on the server `host`, as its harness says: its CLI and
    /// its folders are the server's, not this Mac's.
    pub(crate) async fn server_standing(&self, driver: crate::connections::Driver, folder: Option<&str>, host: &str) -> Snapshot {
        let asked = harness::providers::Asked { provider: driver.name().into(), folder: folder.map(str::to_owned) };
        let answer = match self.provider_probes.harness.get() {
            Some(connect) => match connect.connect().await {
                Ok(mut client) => client.call(harness::api::Op::Providers { logins: vec![asked.clone()], only_asked: false }).await.map_err(|e| e.to_string()),
                Err(e) => Err(e),
            },
            None => Err("Gossamr has no harness".into()),
        };
        let standings: Vec<harness::providers::Standing> = match answer.map(|value| serde_json::from_value(value["logins"].clone())) {
            Ok(Ok(standings)) => standings,
            Ok(Err(e)) => return provider_probe::error(format!("The harness on {host} answered in a way Gossamr can't read: {e}")).into(),
            Err(e) => return provider_probe::error(format!("Gossamr couldn't ask the harness on {host}: {e}")).into(),
        };
        let Some(standing) = standings.into_iter().find(|s| s.provider == asked.provider && s.folder == asked.folder) else {
            return provider_probe::error(format!("The harness on {host} didn't say how this login stands.")).into();
        };
        let state = match standing.state.as_str() {
            "ready" => provider_probe::State::Ready,
            "not_signed_in" => provider_probe::State::NotSignedIn,
            "not_found" => provider_probe::State::NotFound,
            _ => provider_probe::State::Error,
        };
        // The fix is a command for the server's shell: said, never offered as a button that signs in on this Mac.
        let fix = standing.fix.map(|fix| format!(" Run `{fix}` there.")).unwrap_or_default();
        let message = format!("On {host}: {}{fix}", standing.message);
        provider_probe::Snapshot { installed: standing.installed, version: standing.version, state, account: standing.account, message, fix: None }.into()
    }

    /// Probes every provider instance at the same time and returns the ids whose answer changed. A refresh reports all
    /// of them, because the page shows when they were checked. A Jira or GitHub refusal says nothing about a CLI login.
    #[cfg(test)]
    pub async fn probe_providers(self: &Arc<Self>, why: Probe) -> Vec<String> {
        self.probe_providers_each(why, |_| {}).await
    }

    /// Like `probe_providers`, and calls `answered` with each changed id as soon as its own probe is done.
    pub async fn probe_providers_each(self: &Arc<Self>, why: Probe, answered: impl Fn(&str)) -> Vec<String> {
        if why == Probe::Unauthorized {
            return Vec::new();
        }
        let setup = self.provider_setup().await;
        let mut probing = tokio::task::JoinSet::new();
        for (at, (instance, (_, state))) in setup.providers.into_iter().zip(setup.states).enumerate() {
            let (core, shell) = (self.clone(), setup.shell.clone());
            probing.spawn(async move { (at, core.probe_provider(instance, state, shell, why).await) });
        }
        let mut found = Vec::new();
        while let Some(done) = probing.join_next().await {
            let Ok((at, changed)) = done else { continue };
            if let Some(id) = &changed {
                answered(id);
            }
            found.push((at, changed));
        }
        found.sort_by_key(|(at, _)| *at);
        found.into_iter().filter_map(|(_, changed)| changed).collect()
    }

    /// Asks one instance how it stands whatever the last answer was, because the person just turned it on or off.
    pub async fn probe_provider_now(&self, instance_id: &str) {
        let setup = self.provider_setup().await;
        let Some((instance, (_, state))) = setup.providers.into_iter().zip(setup.states).find(|(p, _)| p.id == instance_id) else { return };
        self.probe_provider(instance, state, setup.shell, Probe::Refresh).await;
    }

    /// What `--version` last said for `instance_id`.
    pub(crate) fn provider_version(&self, instance_id: &str) -> Option<String> {
        self.provider_snapshot(instance_id).and_then(|snapshot| snapshot.version)
    }

    /// The last answer for `instance_id`.
    pub(super) fn provider_snapshot(&self, instance_id: &str) -> Option<Snapshot> {
        self.provider_probes.answers.lock().expect("provider probe lock poisoned").get(instance_id).map(|a| a.snapshot.clone())
    }

    /// The last answer for `instance`, only when it was taken for the folder the instance has now.
    pub(super) fn provider_snapshot_for(&self, instance: &ProviderInstance) -> Option<Snapshot> {
        let answers = self.provider_probes.answers.lock().expect("provider probe lock poisoned");
        answers.get(&instance.id).filter(|a| a.folder == instance.config.config_dir).map(|a| a.snapshot.clone())
    }

    /// A row just turned on must not keep reading Off while it is asked.
    pub(super) fn provider_answer_forget(&self, instance_id: &str) {
        self.provider_probes.answers.lock().expect("provider probe lock poisoned").remove(instance_id);
    }

    pub(super) fn provider_probes_forget(&self, instance_id: &str) {
        self.provider_answer_forget(instance_id);
        self.provider_probes.locks.lock().expect("provider probe lock poisoned").remove(instance_id);
    }

    fn provider_lock(&self, instance_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.provider_probes.locks.lock().expect("provider probe lock poisoned").entry(instance_id.to_string()).or_default().clone()
    }

    /// Returns the instance's id when the page should read it again.
    async fn probe_provider(&self, instance: ProviderInstance, state: ProviderState, shell: Option<Arc<RunEnv>>, why: Probe) -> Option<String> {
        // Only a probe that runs a CLI waits its turn. Off and error answers spawn nothing, so turning an instance off
        // never waits behind a CLI that is hung.
        let lock = self.provider_lock(&instance.id);
        let _one_at_a_time = match state {
            ProviderState::Ready(_) => Some(lock.lock().await),
            _ => None,
        };
        let previous = {
            let answers = self.provider_probes.answers.lock().expect("provider probe lock poisoned");
            answers.get(&instance.id).map(|a| (a.snapshot.clone(), a.at.elapsed(), a.folder == instance.config.config_dir))
        };
        if why == Probe::Focus && previous.as_ref().is_some_and(|(s, age, same_folder)| s.state == State::Ready && *age < FOCUS_AFTER && *same_folder) {
            return None;
        }
        let previous = previous.map(|(snapshot, ..)| snapshot);
        let now = self.provider_answer(&instance, &state, shell.as_deref()).await.keeping_account_of(previous.as_ref());
        let changed = why == Probe::Refresh || previous.as_ref().is_none_or(|p| !p.same_as(&now));
        // An answer about an instance that was removed, turned on or off, or given another folder while it was
        // being asked is about the wrong thing. The answers lock is held across the check and the insert, so a forget
        // that follows a config change waits and then removes this answer instead of being overtaken by it.
        let mut answers = self.provider_probes.answers.lock().expect("provider probe lock poisoned");
        if !self.provider_unchanged(&instance) {
            return None;
        }
        answers.insert(instance.id.clone(), Answer { snapshot: now, folder: instance.config.config_dir.clone(), at: Instant::now() });
        drop(answers);
        changed.then_some(instance.id)
    }

    fn provider_unchanged(&self, instance: &ProviderInstance) -> bool {
        let config = crate::config::AppConfig::load(&self.data_dir);
        config.providers.iter().any(|p| p.id == instance.id && p.driver == instance.driver && p.enabled == instance.enabled && p.config.config_dir == instance.config.config_dir)
    }

    /// Off and error instances spawn nothing.
    async fn provider_answer(&self, instance: &ProviderInstance, state: &ProviderState, shell: Option<&RunEnv>) -> Snapshot {
        let login = match state {
            ProviderState::Off => return provider_probe::off().into(),
            ProviderState::Error(problem) => return provider_probe::error(problem).into(),
            ProviderState::Unavailable(why) => return provider_probe::error(why.message()).into(),
            ProviderState::Ready(login) => login,
        };
        if let Some(host) = self.agents_server() {
            return self.server_standing(instance.driver, instance.config.config_dir.as_deref(), &host).await;
        }
        // Ready without a capture means the instance has a folder, which replaces every login variable the app's own
        // environment could have supplied.
        let base = shell.cloned().unwrap_or_else(|| RunEnv::from_pairs(std::env::vars_os()));
        let env = login.over(&base);
        let binary = self.places.find(instance.driver, &env);
        let typed = instance.config.config_dir.as_deref();
        let path = typed.map(|t| provider_folder::expand(t, self.home.as_deref().unwrap_or(Path::new(""))));
        let folder = typed.zip(path.as_deref()).map(|(typed, path)| Folder { typed, path });
        let ignored = shell.map(|shell| login.ignored(shell)).unwrap_or_default();
        let seen: Snapshot = provider_probe::probe(instance.driver, binary.as_deref(), folder, &env, Timeouts::default()).await.into();
        let warning = untested(instance.driver, seen.version.as_deref());
        Snapshot { ignored, warning, ..seen }
    }

    #[cfg(test)]
    pub(crate) fn note_provider_answer(&self, instance_id: &str, snapshot: Snapshot) {
        let folder = crate::config::AppConfig::load(&self.data_dir).providers.iter().find(|p| p.id == instance_id).and_then(|p| p.config.config_dir.clone());
        self.provider_probes.answers.lock().unwrap().insert(instance_id.into(), Answer { snapshot, folder, at: Instant::now() });
    }

    #[cfg(test)]
    pub(super) fn age_provider_answers(&self, by: Duration) {
        for answer in self.provider_probes.answers.lock().unwrap().values_mut() {
            answer.at -= by;
        }
    }
}

/// What Settings says of a Codex the harness's driver was not tested on: it still runs, as long as it passes the
/// protocol check each session makes at its start.
pub(crate) fn untested(driver: crate::connections::Driver, version: Option<&str>) -> Option<String> {
    let version = version.filter(|_| driver == crate::connections::Driver::Codex)?;
    (!harness::codex::driver::TESTED.contains(&version)).then(|| format!("Codex {version} has not been tested with Gossamr. Agents still run on it while it passes the harness's protocol check."))
}

#[cfg(test)]
mod tests {
    #[test]
    fn settings_warn_of_a_codex_version_the_harness_was_not_tested_on_and_of_nothing_else() {
        use crate::connections::Driver;
        let tested = harness::codex::driver::TESTED[0];
        assert_eq!(super::untested(Driver::Codex, Some(tested)), None);
        assert_eq!(super::untested(Driver::Codex, Some("0.180.0")).as_deref(), Some("Codex 0.180.0 has not been tested with Gossamr. Agents still run on it while it passes the harness's protocol check."));
        assert_eq!((super::untested(Driver::Codex, None), super::untested(Driver::Claude, Some("0.180.0"))), (None, None));
    }

    use super::*;
    use crate::config::AppConfig;
    use crate::connections::{self, Driver, ProviderConfig};
    use crate::inbox::testing::{fixture_with_shell, Fixture};
    use crate::runs::env::ShellCapture;
    use std::path::PathBuf;

    fn script(path: &Path, body: &str) -> String {
        harness::testing::fake_cli(path, body).display().to_string()
    }

    /// A shell whose capture holds a PATH only, so the `claude` the tests install in the home folder is the one found.
    async fn fixture() -> Fixture {
        let dir = std::env::temp_dir().join(format!("gossamr-provider-probes-{}-{:?}", std::process::id(), std::thread::current().id()));
        let shell = script(&dir.join("fakeshell"), "printf '\\0GOSSAMR_ENV_BEGIN\\0PATH=/usr/bin:/bin\\0ANTHROPIC_API_KEY=sk-shell\\0'");
        let fx = fixture_with_shell(ShellCapture::with_shell(&shell)).await;
        AppConfig::update(&fx.core.data_dir(), |config| config.providers = vec![connections::default_claude()]).unwrap();
        fx
    }

    /// Installs a `claude` that logs each run to `calls`, one line of the folder it ran with, and answers like `signed_in`.
    fn install_claude(fx: &Fixture, status: &str) -> PathBuf {
        let calls = fx.home.join("calls");
        script(
            &fx.home.join(".local/bin/claude"),
            &format!("[ \"$1\" = \"--version\" ] && {{ echo '2.1.316 (Claude Code)'; exit 0; }}\necho \"${{CLAUDE_CONFIG_DIR:-default}} ${{ANTHROPIC_API_KEY:-nokey}}\" >> '{}'\ncat <<'JSON'\n{status}\nJSON", calls.display()),
        );
        calls
    }

    fn runs(calls: &Path) -> Vec<String> {
        std::fs::read_to_string(calls).map(|t| t.lines().map(String::from).collect()).unwrap_or_default()
    }

    const IN: &str = r#"{"loggedIn":true,"authMethod":"claude.ai","apiProvider":"firstParty","email":"alf@acme.com"}"#;
    const OUT: &str = r#"{"loggedIn":false}"#;

    fn add(fx: &Fixture, id: &str, folder: Option<&str>, enabled: bool) {
        AppConfig::update(&fx.core.data_dir(), |config| {
            config.providers.push(connections::ProviderInstance { id: id.into(), driver: Driver::Claude, display_name: id.into(), enabled, config: ProviderConfig { config_dir: folder.map(Into::into), ..Default::default() }, extra: Default::default() });
        })
        .unwrap();
    }

    fn state_of(fx: &Fixture, id: &str) -> Option<State> {
        fx.core.provider_snapshot(id).map(|s| s.state)
    }

    #[tokio::test]
    async fn the_default_instance_is_probed_with_the_shells_login_and_its_answer_is_on_its_row() {
        let fx = fixture().await;
        let calls = install_claude(&fx, IN);
        assert_eq!(fx.core.probe_providers(Probe::Launch).await, ["claude"]);
        let seen = fx.core.provider_snapshot("claude").unwrap();
        assert_eq!((seen.state, seen.account.as_deref(), seen.message.as_str()), (State::Ready, Some("alf@acme.com"), "Authenticated · alf@acme.com"));
        assert_eq!(runs(&calls), ["default sk-shell"]);
        let rows = fx.core.settings_rows().await.unwrap();
        assert_eq!(rows.last().and_then(|r| r.status.as_ref()).map(|s| s.state), Some(State::Ready));
    }

    #[tokio::test]
    async fn on_your_server_each_login_is_asked_of_the_harness_there_and_this_macs_cli_never_runs() {
        use crate::runs::link::served::{Direct, OnServer, Served};
        let fx = fixture().await;
        let calls = install_claude(&fx, IN);
        add(&fx, "claude_2", Some("~/.claude-work"), true);
        add(&fx, "claude_3", Some("~/.claude-mac-only"), true);
        for folder in [".claude-work", ".claude-mac-only"] {
            std::fs::create_dir_all(fx.home.join(folder)).unwrap();
        }
        let server = tempfile::tempdir().unwrap();
        let (home, bin) = (server.path().join("home"), server.path().join("bin"));
        std::fs::create_dir_all(home.join(".claude-work")).unwrap();
        script(&bin.join("claude"), "[ \"$1\" = \"--version\" ] && { echo '2.1.316 (Claude Code)'; exit 0; }\necho '{\"loggedIn\":true,\"authMethod\":\"claude.ai\",\"apiProvider\":\"firstParty\",\"email\":\"me@server.invalid\"}'");
        let env = RunEnv::from_pairs([("PATH", format!("{}:/usr/bin:/bin", bin.display())), ("HOME", home.display().to_string())]);
        let mut served = Served::idle();
        served.serve_on(r#"{"prompt": null}"#, 4, harness::work::Setup::new(Some(home), server.path().join("data")).with_shell_env(env));
        fx.core.set_harness(Arc::new(OnServer(Direct { dir: served.dir.clone(), token: served.token.clone() })));
        fx.core.probe_providers(Probe::Launch).await;
        assert!(runs(&calls).is_empty(), "this Mac's claude never ran: {:?}", runs(&calls));
        for id in ["claude", "claude_2"] {
            let seen = fx.core.provider_snapshot(id).unwrap();
            assert_eq!((seen.state, seen.account.as_deref(), seen.message.as_str()), (State::Ready, Some("me@server.invalid"), "On build-box: Authenticated · me@server.invalid"), "{id}");
        }
        let missing = fx.core.provider_snapshot("claude_3").unwrap();
        assert!(missing.state != State::Ready && missing.message.starts_with("On build-box: "), "a folder only this Mac has: {missing:?}");
        served.shut_down().await;
    }

    #[tokio::test]
    async fn an_instance_with_a_folder_is_probed_in_that_folder_without_the_shells_key() {
        let fx = fixture().await;
        let calls = install_claude(&fx, IN);
        add(&fx, "claude_2", Some("~/.claude-work"), true);
        fx.core.probe_providers(Probe::Launch).await;
        let mut seen = runs(&calls);
        seen.sort();
        assert_eq!(seen, [format!("{} nokey", fx.home.join(".claude-work").display()), "default sk-shell".to_string()]);
    }

    #[tokio::test]
    async fn an_instance_with_a_folder_names_the_shells_login_variables_it_ignores_and_the_default_names_none() {
        let fx = fixture().await;
        install_claude(&fx, IN);
        add(&fx, "claude_2", Some("~/.claude-work"), true);
        fx.core.probe_providers(Probe::Launch).await;
        assert_eq!(fx.core.provider_snapshot("claude_2").unwrap().ignored, ["ANTHROPIC_API_KEY"]);
        assert!(fx.core.provider_snapshot("claude").unwrap().ignored.is_empty());
    }

    #[tokio::test]
    async fn an_instance_that_is_off_or_has_an_unusable_folder_spawns_nothing_and_says_why() {
        let fx = fixture().await;
        let calls = install_claude(&fx, IN);
        add(&fx, "claude_2", Some("~/.claude-work"), false);
        add(&fx, "claude_3", Some("/tmp/outside-home"), true);
        AppConfig::update(&fx.core.data_dir(), |config| config.providers.retain(|p| p.id != "claude")).unwrap();
        fx.core.probe_providers(Probe::Launch).await;
        assert_eq!(runs(&calls), Vec::<String>::new());
        assert_eq!(state_of(&fx, "claude_2"), Some(State::Off));
        let broken = fx.core.provider_snapshot("claude_3").unwrap();
        assert_eq!(broken.state, State::Error);
        assert!(broken.message.starts_with("This folder can't be used: "), "{}", broken.message);
    }

    #[tokio::test]
    async fn a_failed_shell_capture_is_an_error_on_the_default_and_a_folder_instance_is_still_probed() {
        let fx = fixture_with_shell(ShellCapture::with_shell("/nonexistent/shell")).await;
        AppConfig::update(&fx.core.data_dir(), |config| config.providers = vec![connections::default_claude()]).unwrap();
        let calls = install_claude(&fx, IN);
        add(&fx, "claude_2", Some("~/.claude-work"), true);
        fx.core.probe_providers(Probe::Launch).await;
        let default = fx.core.provider_snapshot("claude").unwrap();
        assert_eq!((default.state, default.message.as_str()), (State::Error, "Couldn't read your shell setup"));
        assert_eq!(state_of(&fx, "claude_2"), Some(State::Ready), "a folder needs no capture to choose its login");
        assert_eq!(runs(&calls).len(), 1);
    }

    #[tokio::test]
    async fn turning_an_instance_on_or_off_asks_it_at_once_and_a_removed_one_leaves_no_answer() {
        let fx = fixture().await;
        let calls = install_claude(&fx, IN);
        fx.core.probe_providers(Probe::Launch).await;
        fx.core.set_instance_enabled("claude", false).await.unwrap();
        fx.core.probe_provider_now("claude").await;
        assert_eq!(state_of(&fx, "claude"), Some(State::Off));
        fx.core.set_instance_enabled("claude", true).await.unwrap();
        fx.core.probe_provider_now("claude").await;
        assert_eq!(state_of(&fx, "claude"), Some(State::Ready));
        assert_eq!(runs(&calls).len(), 2, "off spawned nothing");
        fx.core.provider_remove("claude").await.unwrap();
        assert_eq!(state_of(&fx, "claude"), None);
    }

    #[tokio::test]
    async fn turning_a_signed_in_instance_off_keeps_the_account_it_had() {
        let fx = fixture().await;
        install_claude(&fx, IN);
        fx.core.probe_providers(Probe::Launch).await;
        fx.core.set_instance_enabled("claude", false).await.unwrap();
        fx.core.probe_provider_now("claude").await;
        let off = fx.core.provider_snapshot("claude").unwrap();
        assert_eq!((off.state, off.account.as_deref()), (State::Off, Some("alf@acme.com")));
    }

    #[tokio::test]
    async fn a_focus_asks_a_ready_instance_again_only_after_five_minutes_and_a_signed_out_one_every_time() {
        let fx = fixture().await;
        let calls = install_claude(&fx, IN);
        fx.core.probe_providers(Probe::Launch).await;
        assert!(fx.core.probe_providers(Probe::Focus).await.is_empty());
        assert_eq!(runs(&calls).len(), 1);

        fx.core.age_provider_answers(Duration::from_secs(5 * 60 + 1));
        assert!(fx.core.probe_providers(Probe::Focus).await.is_empty(), "asked again, but the answer is the same");
        assert_eq!(runs(&calls).len(), 2);

        install_claude(&fx, OUT);
        fx.core.probe_providers(Probe::Refresh).await;
        assert_eq!(state_of(&fx, "claude"), Some(State::NotSignedIn));
        fx.core.probe_providers(Probe::Focus).await;
        fx.core.probe_providers(Probe::Focus).await;
        assert_eq!(runs(&calls).len(), 5);
    }

    #[tokio::test]
    async fn a_focus_asks_again_when_the_folder_changed_since_the_last_answer() {
        let fx = fixture().await;
        let calls = install_claude(&fx, IN);
        add(&fx, "claude_2", Some("~/.claude-work"), true);
        fx.core.probe_providers(Probe::Launch).await;
        assert_eq!(runs(&calls).len(), 2);
        fx.core.probe_providers(Probe::Focus).await;
        assert_eq!(runs(&calls).len(), 2, "same folders, fresh answers");
        AppConfig::update(&fx.core.data_dir(), |config| config.providers.iter_mut().find(|p| p.id == "claude_2").unwrap().config.config_dir = Some("~/.claude-other".into())).unwrap();
        fx.core.probe_providers(Probe::Focus).await;
        let seen = runs(&calls);
        assert_eq!(seen.len(), 3);
        assert!(seen.iter().any(|l| l.contains(".claude-other")), "{seen:?}");
    }

    #[tokio::test]
    async fn each_changed_id_is_reported_as_its_probe_ends_and_an_answer_for_another_driver_is_dropped() {
        let fx = fixture().await;
        install_claude(&fx, IN);
        add(&fx, "claude_2", Some("~/.claude-work"), true);
        let heard = Mutex::new(Vec::new());
        let returned = fx.core.probe_providers_each(Probe::Launch, |id| heard.lock().unwrap().push(id.to_string())).await;
        let mut heard = heard.into_inner().unwrap();
        heard.sort();
        assert_eq!(heard, ["claude", "claude_2"]);
        assert_eq!(returned, ["claude", "claude_2"]);

        let mut stale = connections::default_claude();
        stale.driver = Driver::Codex;
        assert!(!fx.core.provider_unchanged(&stale));
        assert!(fx.core.provider_unchanged(&connections::default_claude()));
    }

    #[tokio::test]
    async fn a_refresh_always_asks_and_reports_every_instance_even_when_nothing_changed() {
        let fx = fixture().await;
        let calls = install_claude(&fx, IN);
        add(&fx, "claude_2", Some("~/.claude-work"), false);
        fx.core.probe_providers(Probe::Launch).await;
        assert_eq!(fx.core.probe_providers(Probe::Refresh).await, ["claude", "claude_2"]);
        assert_eq!(runs(&calls).len(), 2);
    }

    #[tokio::test]
    async fn a_refusal_from_jira_or_github_asks_no_provider_anything() {
        let fx = fixture().await;
        let calls = install_claude(&fx, IN);
        assert!(fx.core.probe_providers(Probe::Unauthorized).await.is_empty());
        assert_eq!((runs(&calls).len(), state_of(&fx, "claude")), (0, None));
    }

    #[tokio::test]
    async fn the_instances_are_probed_at_the_same_time() {
        let fx = fixture().await;
        let calls = fx.home.join("calls");
        script(&fx.home.join(".local/bin/claude"), &format!("[ \"$1\" = \"--version\" ] && exit 0\nsleep 1\necho x >> '{}'\necho '{IN}'", calls.display()));
        add(&fx, "claude_2", Some("~/.claude-a"), true);
        add(&fx, "claude_3", Some("~/.claude-b"), true);
        let started = Instant::now();
        fx.core.probe_providers(Probe::Launch).await;
        assert_eq!(runs(&calls).len(), 3);
        assert!(started.elapsed() < Duration::from_millis(2500), "{:?}", started.elapsed());
    }

    #[tokio::test]
    async fn a_slow_provider_holds_up_neither_the_connection_probes_nor_a_look_at_another_instance() {
        let fx = fixture().await;
        script(&fx.home.join(".local/bin/claude"), "[ \"$1\" = \"--version\" ] && exit 0\nsleep 2\necho '{\"loggedIn\":false}'");
        let core = fx.core.clone();
        let slow = tokio::spawn(async move { core.probe_providers(Probe::Launch).await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        let started = Instant::now();
        fx.core.probe_connections(Probe::Launch).await;
        fx.core.probe_instance_now("jira").await;
        assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
        slow.await.unwrap();
    }

    #[tokio::test]
    async fn turning_an_instance_off_does_not_wait_for_a_probe_of_it_that_is_still_running() {
        let fx = fixture().await;
        script(&fx.home.join(".local/bin/claude"), "[ \"$1\" = \"--version\" ] && exit 0\nsleep 2\necho '{\"loggedIn\":false}'");
        let core = fx.core.clone();
        let slow = tokio::spawn(async move { core.probe_providers(Probe::Launch).await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        let started = Instant::now();
        fx.core.set_instance_enabled("claude", false).await.unwrap();
        fx.core.probe_provider_now("claude").await;
        assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
        assert_eq!(state_of(&fx, "claude"), Some(State::Off));
        slow.await.unwrap();
        assert_eq!(state_of(&fx, "claude"), Some(State::Off), "the late answer is about an instance that is now off");
    }

    #[tokio::test]
    async fn turning_an_instance_on_drops_its_off_answer_until_it_is_asked() {
        let fx = fixture().await;
        install_claude(&fx, IN);
        fx.core.set_instance_enabled("claude", false).await.unwrap();
        fx.core.probe_provider_now("claude").await;
        fx.core.set_instance_enabled("claude", true).await.unwrap();
        assert_eq!(state_of(&fx, "claude"), None);
    }

    #[tokio::test]
    async fn two_triggers_for_one_instance_never_run_its_cli_at_once() {
        let fx = fixture().await;
        let calls = fx.home.join("calls");
        script(&fx.home.join(".local/bin/claude"), &format!("[ \"$1\" = \"--version\" ] && exit 0\necho start >> '{0}'\nsleep 0.5\necho end >> '{0}'\necho '{IN}'", calls.display()));
        let (a, b) = (fx.core.clone(), fx.core.clone());
        let _ = tokio::join!(a.probe_providers(Probe::Refresh), b.probe_providers(Probe::Refresh));
        assert_eq!(runs(&calls), ["start", "end", "start", "end"]);
    }

    #[tokio::test]
    async fn an_answer_that_arrives_after_the_instance_was_removed_is_dropped() {
        let fx = fixture().await;
        script(&fx.home.join(".local/bin/claude"), &format!("[ \"$1\" = \"--version\" ] && exit 0\nsleep 1\necho '{IN}'"));
        let core = fx.core.clone();
        let probing = tokio::spawn(async move { core.probe_providers(Probe::Launch).await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        fx.core.provider_remove("claude").await.unwrap();
        assert!(probing.await.unwrap().is_empty());
        assert_eq!(state_of(&fx, "claude"), None);
    }

    #[tokio::test]
    async fn a_probe_that_could_not_tell_keeps_the_account_found_before() {
        let fx = fixture().await;
        install_claude(&fx, IN);
        fx.core.probe_providers(Probe::Launch).await;
        install_claude(&fx, "garbage");
        fx.core.probe_providers(Probe::Refresh).await;
        let seen = fx.core.provider_snapshot("claude").unwrap();
        assert_eq!((seen.state, seen.account.as_deref()), (State::Error, Some("alf@acme.com")));
    }

    async fn signed_out(fx: &Fixture) {
        install_claude(fx, OUT);
        fx.core.probe_providers(Probe::Launch).await;
    }

    #[tokio::test]
    async fn the_sign_in_of_a_signed_out_default_instance_is_its_binary_with_no_login_changes() {
        let fx = fixture().await;
        signed_out(&fx).await;
        let target = fx.core.provider_signin("claude").await.unwrap();
        assert_eq!((target.driver, target.binary), (Driver::Claude, fx.home.join(".local/bin/claude")));
        assert!(target.login.terminal_login().is_none());
    }

    #[tokio::test]
    async fn the_sign_in_of_an_instance_with_a_folder_names_that_folder() {
        let fx = fixture().await;
        install_claude(&fx, OUT);
        add(&fx, "claude_2", Some("~/.claude-work"), true);
        fx.core.probe_providers(Probe::Launch).await;
        let target = fx.core.provider_signin("claude_2").await.unwrap();
        let login = target.login.terminal_login().unwrap();
        assert_eq!((login.export.0, login.export.1), ("CLAUDE_CONFIG_DIR", fx.home.join(".claude-work").as_os_str()));
        assert!(login.unset.contains(&"ANTHROPIC_API_KEY"));
    }

    #[tokio::test]
    async fn there_is_no_sign_in_before_the_first_check_or_for_a_login_that_is_ready() {
        let fx = fixture().await;
        install_claude(&fx, IN);
        assert!(fx.core.provider_signin("claude").await.unwrap_err().to_string().contains("Check it again"), "not checked yet");
        fx.core.probe_providers(Probe::Launch).await;
        assert!(fx.core.provider_signin("claude").await.unwrap_err().to_string().contains("only when the last check found you signed out"));
    }

    #[tokio::test]
    async fn there_is_no_sign_in_for_an_instance_that_is_off_unknown_or_not_a_provider() {
        let fx = fixture().await;
        signed_out(&fx).await;
        add(&fx, "claude_2", Some("~/.claude-work"), false);
        assert!(fx.core.provider_signin("claude_2").await.unwrap_err().to_string().contains("turned off"));
        for id in ["claude_9", "jira", "github"] {
            assert!(fx.core.provider_signin(id).await.unwrap_err().to_string().contains("isn't a provider"), "{id}");
        }
    }

    #[tokio::test]
    async fn a_folder_edited_by_hand_to_hold_a_quote_gets_no_sign_in() {
        let fx = fixture().await;
        install_claude(&fx, OUT);
        add(&fx, "claude_2", Some("~/.claude-work"), true);
        fx.core.probe_providers(Probe::Launch).await;
        assert!(fx.core.provider_signin("claude_2").await.is_ok());
        AppConfig::update(&fx.core.data_dir(), |config| config.providers[1].config.config_dir = Some("~/it's; touch pwned".into())).unwrap();
        fx.core.probe_providers(Probe::Refresh).await;
        let refused = fx.core.provider_signin("claude_2").await.unwrap_err().to_string();
        assert!(refused.starts_with("This folder can't be used: "), "{refused}");
    }

    #[tokio::test]
    async fn a_signed_out_answer_about_one_folder_does_not_unlock_the_sign_in_of_another() {
        let fx = fixture().await;
        install_claude(&fx, OUT);
        add(&fx, "claude_2", Some("~/.claude-a"), true);
        fx.core.probe_providers(Probe::Launch).await;
        assert!(fx.core.provider_signin("claude_2").await.is_ok());
        AppConfig::update(&fx.core.data_dir(), |config| config.providers[1].config.config_dir = Some("~/.claude-b".into())).unwrap();
        assert!(fx.core.provider_signin("claude_2").await.unwrap_err().to_string().contains("Check it again"));
        fx.core.probe_providers(Probe::Refresh).await;
        assert!(fx.core.provider_signin("claude_2").await.is_ok());
    }

    #[tokio::test]
    async fn the_sign_in_waits_for_the_shell_capture() {
        let fx = fixture_with_shell(ShellCapture::with_shell("/nonexistent/shell")).await;
        AppConfig::update(&fx.core.data_dir(), |config| config.providers = vec![connections::default_claude()]).unwrap();
        install_claude(&fx, OUT);
        add(&fx, "claude_2", Some("~/.claude-work"), true);
        fx.core.probe_providers(Probe::Launch).await;
        assert_eq!(state_of(&fx, "claude_2"), Some(State::NotSignedIn));
        assert_eq!(fx.core.provider_signin("claude_2").await.unwrap_err().to_string(), "Couldn't read your shell setup. Try again in a moment.");
    }
}
