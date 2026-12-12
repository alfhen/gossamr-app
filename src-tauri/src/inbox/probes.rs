//! Core's side of the probes: when each connection instance is asked how it stands, and the last answer for each.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::Core;
use crate::config::AppConfig;
use crate::connections::Instance;
use crate::probe::{self, Snapshot, State};
use crate::tracker::ConnectionKind;

/// Why the instances are being probed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Probe {
    Launch,
    /// The window gained focus.
    Focus,
    /// The person pressed refresh.
    Refresh,
    /// A request was refused as not authorised.
    Unauthorized,
}

/// A window focus within this long of the last probe asks nothing again.
const FOCUS_EVERY: Duration = Duration::from_secs(30);

/// A snapshot, and the connection its instance was bound to when it was taken.
struct Stored {
    bound_to: Option<String>,
    snapshot: Snapshot,
}

#[derive(Default)]
pub(super) struct Probes {
    snapshots: Mutex<HashMap<String, Stored>>,
    /// Set when an instance is bound to another connection, so the next probe isn't throttled and finds the new account.
    rebound: AtomicBool,
    /// Held while probing, so two triggers never run `gh` at once; it keeps when the last probe finished.
    last: tokio::sync::Mutex<Option<Instant>>,
    /// Woken each time a probe keeps an answer, so a wait for one instance ends with its answer, not the whole probe.
    answered: tokio::sync::Notify,
    /// What the first-run screen last showed for `gh`, so Open Terminal runs the command on screen.
    first_run: Mutex<Option<Snapshot>>,
}

impl Core {
    /// Probes every instance, and returns the connection (or instance, before it has one) of each whose answer changed.
    /// A refresh reports all of them, because the page shows when they were checked.
    pub async fn probe_connections(&self, why: Probe) -> Vec<String> {
        let mut last = self.probes.last.lock().await;
        let rebound = self.probes.rebound.swap(false, Ordering::Relaxed);
        if why == Probe::Focus && !rebound && last.is_some_and(|at| at.elapsed() < FOCUS_EVERY) {
            return Vec::new();
        }
        let config = AppConfig::load(&self.data_dir);
        // GitHub goes first and each answer is kept as it comes, because a page waiting for `gh` opens on its answer
        // alone and shouldn't wait for Jira's.
        let mut order: Vec<&Instance> = config.connections.iter().collect();
        order.sort_by_key(|i| i.kind == ConnectionKind::Jira);
        let mut asked = HashSet::new();
        let mut changed = HashMap::new();
        for instance in order {
            let previous = self.probe_snapshot(instance);
            let now = self.probe_instance(instance).await.keeping_account_of(previous.as_ref());
            if why == Probe::Refresh || previous.as_ref().is_none_or(|p| !p.same_as(&now)) {
                changed.insert(instance.id.clone(), instance.bound_to.clone().unwrap_or_else(|| instance.id.clone()));
            }
            asked.insert(instance.id.clone());
            self.keep_probe_answer(instance, now);
        }
        // An answer for a connection the instance has since left is about the wrong account.
        let current = AppConfig::load(&self.data_dir);
        self.probes.snapshots.lock().expect("probe lock poisoned").retain(|id, stored| {
            asked.contains(id) && current.connections.iter().any(|i| &i.id == id && i.bound_to == stored.bound_to)
        });
        *last = Some(Instant::now());
        config.connections.iter().filter_map(|i| changed.remove(&i.id)).collect()
    }

    fn keep_probe_answer(&self, instance: &Instance, snapshot: Snapshot) {
        self.probes.snapshots.lock().expect("probe lock poisoned").insert(instance.id.clone(), Stored { bound_to: instance.bound_to.clone(), snapshot });
        self.probes.answered.notify_waiters();
    }

    /// Asks `instance_id` alone how it stands, because the person just turned it on or off.
    pub async fn probe_instance_now(&self, instance_id: &str) {
        self.probe_one(|i| i.id == instance_id, false).await;
    }

    /// Asks the instance bound to `connection_id` how it stands, because the person just connected that account.
    pub(super) async fn probe_bound_now(&self, connection_id: &str) {
        self.probe_one(|i| i.bound_to.as_deref() == Some(connection_id), false).await;
    }

    /// Asks the instance bound to `connection_id` how it stands, unless the probe running now, such as the launch's,
    /// answers for it: a `gh` that hangs is waited for once, not twice, and the wait ends with this instance's answer.
    pub(super) async fn probe_bound_unless_answered(&self, connection_id: &str) {
        self.probe_one(|i| i.bound_to.as_deref() == Some(connection_id), true).await;
    }

    async fn probe_one(&self, which: impl Fn(&Instance) -> bool, unless_answered: bool) {
        let _one_at_a_time = if unless_answered {
            loop {
                // Made before the check, so an answer kept between the check and the wait still wakes it.
                let answered = self.probes.answered.notified();
                if self.probe_answered(&which) {
                    return;
                }
                tokio::select! {
                    held = self.probes.last.lock() => break held,
                    _ = answered => {}
                }
            }
        } else {
            self.probes.last.lock().await
        };
        let config = AppConfig::load(&self.data_dir);
        let Some(instance) = config.connections.iter().find(|i| which(i)) else { return };
        let previous = self.probe_snapshot(instance);
        if unless_answered && previous.is_some() {
            return;
        }
        let snapshot = self.probe_instance(instance).await.keeping_account_of(previous.as_ref());
        self.keep_probe_answer(instance, snapshot);
    }

    fn probe_answered(&self, which: &impl Fn(&Instance) -> bool) -> bool {
        let config = AppConfig::load(&self.data_dir);
        config.connections.iter().find(|i| which(i)).is_some_and(|i| self.probe_snapshot(i).is_some())
    }

    /// What quitting and opening the app does to the probes' answers, which are kept in memory only.
    #[cfg(test)]
    pub(super) fn forget_probe_answers(&self) {
        self.probes.snapshots.lock().expect("probe lock poisoned").clear();
    }

    /// The last answer for `instance`, unless it was taken while the instance was bound to another connection.
    pub(super) fn probe_snapshot(&self, instance: &Instance) -> Option<Snapshot> {
        let snapshots = self.probes.snapshots.lock().expect("probe lock poisoned");
        snapshots.get(&instance.id).filter(|s| s.bound_to == instance.bound_to).map(|s| s.snapshot.clone())
    }

    /// The command that fixes `instance_id`, from the last answer the probe gave for it.
    pub fn fix_command(&self, instance_id: &str) -> crate::error::Result<String> {
        let config = AppConfig::load(&self.data_dir);
        let instance = config.connections.iter().find(|i| i.id == instance_id);
        instance
            .and_then(|i| self.probe_snapshot(i))
            .and_then(|s| s.fix)
            .ok_or_else(|| crate::error::Error::Input("There's nothing to run for this connection. Check it again.".into()))
    }

    /// What `gh` says before any connection exists, for the first-run screen. The answer is kept for `first_run_fix`.
    pub async fn first_run_github(&self) -> Snapshot {
        let found = probe::github_first_run(self.code.auth.gh_dirs(), "github.com", probe::TIMEOUT).await;
        *self.probes.first_run.lock().expect("probe lock poisoned") = Some(found.clone());
        found
    }

    /// The logins `gh` holds on github.com, for the Connect GitHub sheet.
    pub async fn github_gh_accounts(&self) -> probe::GhAccounts {
        probe::github_accounts(self.code.auth.gh_dirs(), "github.com", probe::TIMEOUT).await
    }

    /// The command that fixes what the first-run screen last showed, without asking `gh` again.
    pub fn first_run_fix(&self) -> crate::error::Result<String> {
        let shown = self.probes.first_run.lock().expect("probe lock poisoned").clone();
        shown.and_then(|s| s.fix).ok_or_else(|| crate::error::Error::Input("There's nothing to run. Check again.".into()))
    }

    pub(super) fn probes_forget(&self, instance_id: &str) {
        self.probes.snapshots.lock().expect("probe lock poisoned").remove(instance_id);
    }

    pub(super) fn probes_rebound(&self) {
        self.probes.rebound.store(true, Ordering::Relaxed);
    }

    async fn probe_instance(&self, instance: &Instance) -> Snapshot {
        if !instance.enabled {
            return Snapshot::off();
        }
        match instance.kind {
            ConnectionKind::Jira => {
                let account = instance.bound_to.as_deref().unwrap_or_default();
                probe::jira(self.auth.whoami(account, probe::TIMEOUT).await, self.auth.expires_on(account).await, chrono::Local::now().date_naive())
            }
            ConnectionKind::Github | ConnectionKind::GithubProject => {
                let host = instance.config.host.as_deref().unwrap_or("github.com");
                let login = instance.config.login.as_deref().unwrap_or_default();
                let snapshot = probe::github(self.code.auth.gh_dirs(), host, login, probe::TIMEOUT).await;
                if snapshot.state == State::Ready && instance.kind == ConnectionKind::Github {
                    self.drop_saved_token(login);
                }
                snapshot
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::GithubAuth;
    use crate::connections::{self, Binding};
    use crate::auth::{AccessToken, Account, Authenticator, Credentials, TokenSignIn};
    use crate::error::{Error, Result};
    use crate::inbox::testing::{fixture_with, fixture_with_authenticator};
    use crate::inbox::CodeService;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::Arc;

    fn gh_saying(dir: &std::path::Path, login: &str, state: &str) {
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join("gh");
        let error = if state == "error" { r#","error":"HTTP 401: Bad credentials""# } else { "" };
        let status = format!(r#"{{"hosts":{{"github.com":[{{"state":"{state}","host":"github.com","login":"{login}"{error}}}]}}}}"#);
        std::fs::write(&path, format!("#!/bin/sh\n[ \"$1\" = \"--version\" ] && exit 0\necho '{status}'\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn snapshot_of(core: &Core, instance_id: &str) -> Option<Snapshot> {
        let config = AppConfig::load(&core.data_dir());
        core.probe_snapshot(config.connections.iter().find(|i| i.id == instance_id)?)
    }

    /// A Jira that answers `/myself` as Ann, or with 401 when `refused`, after waiting for `gate` when there is one.
    struct Jira {
        refused: bool,
        gate: Option<Arc<tokio::sync::Notify>>,
        asked: Arc<tokio::sync::Notify>,
    }

    impl Jira {
        fn answering() -> Arc<Self> {
            Arc::new(Self { refused: false, gate: None, asked: Default::default() })
        }
    }

    #[async_trait::async_trait]
    impl Authenticator for Jira {
        async fn find_cloud_id(&self, _: &str) -> Result<Option<String>> {
            Ok(None)
        }
        async fn connect(&self, _: &TokenSignIn) -> Result<Credentials> {
            unimplemented!()
        }
        async fn whoami(&self, _: &AccessToken) -> Result<Account> {
            self.asked.notify_one();
            if let Some(gate) = &self.gate {
                gate.notified().await;
            }
            if self.refused {
                return Err(Error::Api { status: 401, message: "no".into() });
            }
            Ok(Account { account_id: "me".into(), name: "Ann".into(), avatar_url: None })
        }
    }

    async fn jira_fixture(jira: Arc<Jira>) -> crate::inbox::testing::Fixture {
        let fx = fixture_with_authenticator(None, Some(jira)).await;
        fx.core.adopt_instances().await;
        fx
    }

    #[tokio::test]
    async fn an_enabled_jira_instance_is_probed_through_the_session_and_a_refusal_means_not_signed_in() {
        let fx = jira_fixture(Jira::answering()).await;
        fx.core.probe_connections(Probe::Launch).await;
        assert_eq!(snapshot_of(&fx.core, "jira").map(|s| (s.state, s.account)), Some((State::Ready, Some("Ann".into()))));

        let fx = jira_fixture(Arc::new(Jira { refused: true, gate: None, asked: Default::default() })).await;
        fx.core.probe_connections(Probe::Launch).await;
        assert_eq!(snapshot_of(&fx.core, "jira").map(|s| s.state), Some(State::NotSignedIn));
    }

    #[tokio::test]
    async fn each_jira_instance_is_probed_as_its_own_account() {
        let (fx, _) = crate::inbox::testing::fixture_with_two_jira().await;
        fx.core.adopt_instances().await;
        fx.core.probe_connections(Probe::Launch).await;
        let account = |id| snapshot_of(&fx.core, id).map(|s| (s.state, s.account));
        assert_eq!(account("jira"), Some((State::Ready, Some("me".into()))));
        assert_eq!(account("jira_2"), Some((State::Ready, Some("bo".into()))));
    }

    /// Accepts any token and keeps the expiry day exactly as `connect` was given it.
    struct Accepting;

    #[async_trait::async_trait]
    impl Authenticator for Accepting {
        async fn find_cloud_id(&self, _: &str) -> Result<Option<String>> {
            Ok(None)
        }
        async fn connect(&self, input: &TokenSignIn) -> Result<Credentials> {
            let site = crate::auth::Site { cloud_id: "site".into(), name: "Acme".into(), url: "https://acme.example".into() };
            let me = Account { account_id: "me".into(), name: "Ann".into(), avatar_url: None };
            Ok(Credentials { email: input.email.clone(), token: input.token.clone(), expires_on: input.expires_on.clone(), site, me })
        }
        async fn whoami(&self, _: &AccessToken) -> Result<Account> {
            Ok(Account { account_id: "me".into(), name: "Ann".into(), avatar_url: None })
        }
    }

    #[tokio::test]
    async fn a_token_connected_with_an_expiry_inside_two_weeks_is_probed_as_expiring_soon() {
        let vault = crate::secrets::fake::Fake::default();
        let _vault = crate::secrets::fake::install(&vault);
        let fx = fixture_with_authenticator(None, Some(Arc::new(Accepting))).await;
        fx.core.adopt_instances().await;
        let on = chrono::Local::now().date_naive() + chrono::Days::new(5);
        let input = TokenSignIn { site: "acme".into(), cloud_id: None, email: "ann@acme.com".into(), token: "tok".into(), expires_on: on.to_string(), name: None };
        fx.core.connect_jira(&input, Some("jira")).await.unwrap();

        fx.core.probe_connections(Probe::Launch).await;
        let seen = snapshot_of(&fx.core, "jira").unwrap();
        assert_eq!((seen.state, seen.message.as_str()), (State::ExpiresSoon, "Token expires in 5 days"));

        let later = TokenSignIn { expires_on: (on + chrono::Days::new(300)).to_string(), ..input };
        fx.core.connect_jira(&later, Some("jira")).await.unwrap();
        fx.core.probe_connections(Probe::Refresh).await;
        assert_eq!(snapshot_of(&fx.core, "jira").map(|s| s.state), Some(State::Ready));
    }

    #[tokio::test]
    async fn signing_in_to_another_jira_account_leaves_the_old_answer_behind_and_the_next_focus_probes_at_once() {
        let fx = jira_fixture(Jira::answering()).await;
        fx.core.probe_connections(Probe::Launch).await;
        fx.core.rebind_instance("jira", Binding::jira("jira:other:u2", "Globex", "https://globex.example")).unwrap();
        assert!(snapshot_of(&fx.core, "jira").is_none());
        assert_eq!(fx.core.probe_connections(Probe::Focus).await, ["jira:other:u2"]);
        assert!(snapshot_of(&fx.core, "jira").is_some());
    }

    #[tokio::test]
    async fn an_answer_that_comes_back_after_the_instance_was_rebound_is_dropped() {
        let (gate, jira) = {
            let gate = Arc::new(tokio::sync::Notify::new());
            (gate.clone(), Arc::new(Jira { refused: false, gate: Some(gate), asked: Default::default() }))
        };
        let asked = jira.asked.clone();
        let fx = jira_fixture(jira).await;
        let core = fx.core.clone();
        let probing = tokio::spawn(async move { core.probe_connections(Probe::Launch).await });
        asked.notified().await;
        fx.core.rebind_instance("jira", Binding::jira("jira:other:u2", "Globex", "https://globex.example")).unwrap();
        gate.notify_one();
        probing.await.unwrap();
        assert!(snapshot_of(&fx.core, "jira").is_none());
    }

    /// A fixture whose `gh` is a script in the returned folder, with a Jira instance that is off and a GitHub one for `alfhen`.
    async fn fixture_with_gh(name: &str) -> (crate::inbox::testing::Fixture, PathBuf) {
        let gh_dir = std::env::temp_dir().join(format!("gossamr-probes-{name}-{}", std::process::id()));
        gh_saying(&gh_dir, "alfhen", "success");
        let auth = GithubAuth::for_test(reqwest::Client::new(), "http://unused.invalid", vec![gh_dir.clone()]);
        let fx = fixture_with(Some(CodeService::with_factory(auth, Box::new(|_, _, _| unreachable!("no GitHub session")))))
            .await;
        fx.core.adopt_instances().await;
        fx.core.bind_instance(Binding::github("alfhen"));
        crate::config::AppConfig::update_if(&fx.core.data_dir(), |config| {
            config.connections.iter_mut().find(|i| i.id == "jira").unwrap().enabled = false;
            true
        })
        .unwrap();
        assert!(connections::is_live(&crate::config::AppConfig::load(&fx.core.data_dir())));
        (fx, gh_dir)
    }

    /// `fixture_with_gh` with its Jira instance on and answering through `jira`.
    async fn fixture_with_gh_and_jira(name: &str, jira: Arc<Jira>) -> crate::inbox::testing::Fixture {
        let gh_dir = std::env::temp_dir().join(format!("gossamr-probes-{name}-{}", std::process::id()));
        gh_saying(&gh_dir, "alfhen", "success");
        let auth = GithubAuth::for_test(reqwest::Client::new(), "http://unused.invalid", vec![gh_dir]);
        let code = CodeService::with_factory(auth, Box::new(|_, _, _| unreachable!("no GitHub session")));
        let fx = fixture_with_authenticator(Some(code), Some(jira)).await;
        fx.core.adopt_instances().await;
        fx.core.bind_instance(Binding::github("alfhen"));
        fx
    }

    #[tokio::test]
    async fn a_wait_for_gh_during_the_launch_probe_ends_with_its_answer_while_jira_is_still_asked() {
        let gate = Arc::new(tokio::sync::Notify::new());
        let jira = Arc::new(Jira { refused: false, gate: Some(gate.clone()), asked: Default::default() });
        let jira_asked = jira.asked.clone();
        let fx = fixture_with_gh_and_jira("gh-first", jira).await;
        let core = fx.core.clone();
        let probing = tokio::spawn(async move { core.probe_connections(Probe::Launch).await });
        jira_asked.notified().await;

        tokio::time::timeout(Duration::from_secs(10), fx.core.probe_bound_unless_answered("github:alfhen"))
            .await
            .expect("the wait ends on gh's answer, not on Jira's");
        assert_eq!(snapshot_of(&fx.core, "github").map(|s| s.state), Some(State::Ready));
        assert!(snapshot_of(&fx.core, "jira").is_none(), "Jira hasn't answered yet");
        assert!(!probing.is_finished());

        gate.notify_one();
        assert_eq!(probing.await.unwrap(), ["jira:site:me", "github:alfhen"], "changes are reported in the order of config.json");
        assert_eq!(snapshot_of(&fx.core, "jira").map(|s| s.state), Some(State::Ready));
    }

    #[tokio::test]
    async fn a_wait_that_starts_before_the_launch_probe_asks_gh_is_woken_by_its_answer() {
        let gate = Arc::new(tokio::sync::Notify::new());
        let jira = Arc::new(Jira { refused: false, gate: Some(gate.clone()), asked: Default::default() });
        let jira_asked = jira.asked.clone();
        let fx = fixture_with_gh_and_jira("woken", jira).await;
        let held = fx.core.probes.last.lock().await;
        let core = fx.core.clone();
        let probing = tokio::spawn(async move { core.probe_connections(Probe::Launch).await });
        let core = fx.core.clone();
        let waiting = tokio::spawn(async move { core.probe_bound_unless_answered("github:alfhen").await });
        tokio::task::yield_now().await;
        drop(held);

        jira_asked.notified().await;
        tokio::time::timeout(Duration::from_secs(10), waiting).await.expect("woken by gh's answer").unwrap();
        assert!(!probing.is_finished());
        gate.notify_one();
        probing.await.unwrap();
    }

    #[tokio::test]
    async fn each_instance_is_probed_by_its_kind_and_a_disabled_one_is_off_without_asking() {
        let (fx, _gh) = fixture_with_gh("kinds").await;
        let changed = fx.core.probe_connections(Probe::Launch).await;
        assert_eq!(changed, ["jira:site:me", "github:alfhen"]);
        assert_eq!(snapshot_of(&fx.core, "github").map(|s| (s.state, s.account)), Some((State::Ready, Some("alfhen".into()))));
        assert_eq!(snapshot_of(&fx.core, "jira").map(|s| s.state), Some(State::Off));
        let rows = fx.core.connections().await.unwrap();
        assert_eq!(rows[0].status.as_ref().map(|s| s.state), Some(State::Off));
    }

    #[tokio::test]
    async fn an_answer_is_reported_once_and_again_only_when_it_changes() {
        let (fx, gh) = fixture_with_gh("changes").await;
        fx.core.probe_connections(Probe::Launch).await;
        assert!(fx.core.probe_connections(Probe::Unauthorized).await.is_empty());
        gh_saying(&gh, "alfhen", "error");
        assert_eq!(fx.core.probe_connections(Probe::Unauthorized).await, ["github:alfhen"]);
        assert_eq!(snapshot_of(&fx.core, "github").map(|s| s.state), Some(State::NotSignedIn));
    }

    #[tokio::test]
    async fn pressing_refresh_reports_every_instance_so_the_checked_time_updates() {
        let (fx, _gh) = fixture_with_gh("refresh").await;
        fx.core.probe_connections(Probe::Launch).await;
        assert_eq!(fx.core.probe_connections(Probe::Refresh).await.len(), 2);
    }

    #[tokio::test]
    async fn a_window_focus_right_after_a_probe_asks_nothing_but_a_refresh_still_does() {
        let (fx, gh) = fixture_with_gh("focus").await;
        fx.core.probe_connections(Probe::Launch).await;
        gh_saying(&gh, "alfhen", "error");
        assert!(fx.core.probe_connections(Probe::Focus).await.is_empty());
        assert_eq!(snapshot_of(&fx.core, "github").map(|s| s.state), Some(State::Ready));
        fx.core.probe_connections(Probe::Refresh).await;
        assert_eq!(snapshot_of(&fx.core, "github").map(|s| s.state), Some(State::NotSignedIn));
    }

    #[tokio::test]
    async fn the_command_to_run_is_the_fix_the_last_probe_found_for_that_instance() {
        let (fx, gh) = fixture_with_gh("fix").await;
        fx.core.probe_connections(Probe::Launch).await;
        assert!(fx.core.fix_command("github").is_err(), "a connection that works has nothing to run");
        gh_saying(&gh, "someone-else", "success");
        fx.core.probe_connections(Probe::Refresh).await;
        assert_eq!(fx.core.fix_command("github").unwrap(), "gh auth login -h github.com");
        assert!(fx.core.fix_command("jira").is_err());
        assert!(fx.core.fix_command("github_9").is_err());
    }

    #[tokio::test]
    async fn the_first_run_command_is_the_fix_the_screen_last_showed_and_gh_is_not_asked_again() {
        let (fx, gh) = fixture_with_gh("first-run-fix").await;
        assert!(fx.core.first_run_fix().is_err(), "nothing was shown yet");
        std::fs::write(gh.join("gh"), "#!/bin/sh\n[ \"$1\" = \"--version\" ] && exit 0\necho '{\"hosts\":{\"github.com\":[{\"state\":\"success\",\"active\":true,\"host\":\"github.com\",\"login\":\"alfhen\"}]}}'\n").unwrap();
        assert!(fx.core.first_run_github().await.fix.is_none());
        assert!(fx.core.first_run_fix().is_err(), "a signed-in gh has nothing to run");

        std::fs::write(gh.join("gh"), "#!/bin/sh\n[ \"$1\" = \"--version\" ] && exit 0\necho '{\"hosts\":{}}'\n").unwrap();
        assert_eq!(fx.core.first_run_github().await.fix.as_deref(), Some("gh auth login -h github.com"));

        std::fs::write(gh.join("gh"), "#!/bin/sh\nexit 1\n").unwrap();
        assert_eq!(fx.core.first_run_fix().unwrap(), "gh auth login -h github.com");
    }

    #[tokio::test]
    async fn a_removed_instance_leaves_no_snapshot_behind() {
        let (fx, _gh) = fixture_with_gh("pruned").await;
        fx.core.probe_connections(Probe::Launch).await;
        fx.core.unbind_instance("github:alfhen");
        fx.core.probe_connections(Probe::Refresh).await;
        assert!(snapshot_of(&fx.core, "github").is_none());
    }

    #[tokio::test]
    async fn a_token_an_earlier_build_saved_is_deleted_once_gh_holds_the_login_and_kept_while_it_does_not() {
        let vault = crate::secrets::fake::Fake::default();
        vault.put("github-logins", r#"["alfhen"]"#);
        vault.put("github:alfhen", "{}");
        let _installed = crate::secrets::fake::install(&vault);
        let (fx, gh) = fixture_with_gh("saved-token").await;

        gh_saying(&gh, "someone-else", "success");
        fx.core.probe_connections(Probe::Launch).await;
        assert_eq!(snapshot_of(&fx.core, "github").map(|s| s.state), Some(State::NotSignedIn));
        assert!(vault.get("github:alfhen").is_some(), "gh can't sign this account in, so the saved token is all that is left of it");

        gh_saying(&gh, "alfhen", "success");
        fx.core.probe_connections(Probe::Refresh).await;
        assert_eq!(snapshot_of(&fx.core, "github").map(|s| s.state), Some(State::Ready));
        assert_eq!(vault.get("github:alfhen"), None);
    }
}
