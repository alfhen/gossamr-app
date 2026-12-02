//! GitHub Project connections in Core. `gh` gives their token on every call, so a registered one counts as signed in.

use super::{Core, Result};
use crate::auth::{Account, Scope, SignedIn, Site};
use crate::config::AppConfig;
use crate::connections::{self, Binding};
use crate::domain::{Intent, ProjectContent, WorkItem};
use crate::error::Error;
use crate::tracker::{Connection, ConnectionKind};

/// What a project item can't take, checked when a draft is made: no write reaches a redacted item, and a draft issue
/// has no comments. The tracker checks GitHub's own answer again when the draft is approved.
pub(super) fn refuse_for_project_item(intent: &Intent, item: Option<&WorkItem>) -> Result<()> {
    let Some(project) = item.and_then(|i| i.project.as_ref()).filter(|_| intent.write().is_some()) else { return Ok(()) };
    match (project.content, intent) {
        (ProjectContent::Redacted, _) => Err(crate::tracker::project_redacted()),
        (ProjectContent::DraftIssue, Intent::Comment { .. }) => Err(crate::tracker::project_no_comments()),
        (_, Intent::Transition { .. } | Intent::Comment { .. }) => Ok(()),
        _ => Err(crate::tracker::project_unsupported()),
    }
}

impl Core {
    /// The Jira sign-ins, then the registered GitHub Projects in the order they were added.
    pub(super) async fn accounts(&self) -> Vec<SignedIn> {
        let mut all = self.auth.accounts().await;
        all.extend(self.project_accounts());
        all
    }

    fn project_accounts(&self) -> Vec<SignedIn> {
        let config = AppConfig::load(&self.data_dir);
        let ids = config.connections.iter().filter(|i| i.kind == ConnectionKind::GithubProject).filter_map(|i| i.bound_to.as_deref());
        ids.filter_map(|id| self.registry.connection(id))
            .map(|connection| {
                // People on a project's items are lower-cased, since GitHub logins ignore case.
                let me = connection.account.to_ascii_lowercase();
                SignedIn {
                    scope: Scope { connection_id: connection.id.clone(), account_id: me.clone() },
                    site: Site { cloud_id: connection.workspace.clone(), name: connection.display_name.clone(), url: String::new() },
                    me: Account { account_id: me, name: connection.account.clone(), avatar_url: None },
                    email: String::new(),
                    connection,
                }
            })
            .collect()
    }

    /// Registers the GitHub Projects in `config.json`. Nothing is read from GitHub until one syncs.
    pub(super) fn restore_projects(&self) {
        let config = AppConfig::load(&self.data_dir);
        if !connections::is_live(&config) {
            return;
        }
        for i in config.connections.iter().filter(|i| i.kind == ConnectionKind::GithubProject) {
            let project = i.config.project.as_deref().and_then(|p| p.split_once('/')).and_then(|(owner, n)| Some((owner, n.parse().ok()?)));
            if let (Some((owner, number)), Some(login)) = (project, i.config.login.as_deref()) {
                self.registry.register(Connection::github_project(owner, number, login, &i.display_name));
            }
        }
    }

    /// Adds `owner`'s project `number`, read as `login`, once a first read of it works. The read writes nothing.
    pub async fn add_github_project(&self, login: &str, owner: &str, number: u64) -> Result<String> {
        let probe = Connection::github_project(owner, number, login, "");
        if self.registry.connection(&probe.id).is_some() {
            return Err(Error::Input(format!("You already have {owner}/{number} as {login}.")));
        }
        let title = self.registry.tracker(&probe).containers().await?.into_iter().next().map(|c| c.name).unwrap_or_default();
        self.registry.remove(&probe.id);
        let connection = Connection::github_project(owner, number, login, &title);
        AppConfig::update(&self.data_dir, |config| {
            let _ = connections::bind(config, Binding::github_project(&connection));
        })?;
        self.registry.register(connection.clone());
        // One project is the whole catalog, so it is watched whole without another read to decide that.
        let scope = Scope { connection_id: connection.id.clone(), account_id: connection.account.to_ascii_lowercase() };
        self.with_db_for(&scope, |db| db.set_watch_mode_if_unset(&connection.id, crate::domain::WatchMode::Everything, &super::now_iso())).await?;
        Ok(connection.id)
    }

    /// Picks the single-select field whose options are `connection_id`'s columns; `None` goes back to Status.
    pub async fn set_project_field(&self, connection_id: &str, field: Option<&str>) -> Result<()> {
        let Some(connection) = self.registry.connection(connection_id).filter(|c| c.kind == ConnectionKind::GithubProject) else {
            return Err(Error::Input("That isn't a GitHub Project.".into()));
        };
        let field = field.map(str::trim).filter(|f| !f.is_empty());
        AppConfig::update(&self.data_dir, |config| {
            if let Some(i) = config.connections.iter_mut().find(|i| i.bound_to.as_deref() == Some(connection_id)) {
                i.config.field = field.map(String::from);
            }
        })?;
        self.registry.register(connection);
        Ok(())
    }

    /// Unregisters a project and deletes its cache. `gh` keeps its login.
    pub(super) fn forget_project(&self, connection_id: &str) {
        if let Some(connection) = self.registry.connection(connection_id) {
            self.registry.remove(connection_id);
            self.jira_sync.lock().expect("sync lock poisoned").remove(connection_id);
            self.delete_cache(&connection);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use chrono::{Duration, Utc};

    use super::*;
    use crate::auth::Auth;
    use crate::codehost::github::testserver::{add_route, serve, Server};
    use crate::domain::{CreatedBy, Doc, Filter, Intent, ItemRef, Origin, ProjectContent, ProposalState};
    use crate::sync::Trigger;
    use crate::tracker::testing::project::{answer, draft, issue, mutated, mutations, page, page_with, redacted, target_at, todo, LOGIN, OWNER};
    use crate::tracker::Registry;

    /// A Core whose project connections read from the servers given by connection id, signed in to nothing else.
    fn core_reading(servers: HashMap<String, (String, &'static str)>) -> Arc<Core> {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!("gossamr-projects-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        std::fs::create_dir_all(&dir).unwrap();
        AppConfig::update(&dir, |c| c.version = connections::VERSION).unwrap();
        let data_dir = dir.clone();
        let registry = Registry::new(move |c| {
            let (base, token) = servers.get(&c.id).cloned().expect("a server for each project");
            crate::tracker::testing::project::tracker_for(&base, token, c, connections::project_field(&AppConfig::load(&data_dir), &c.id))
        });
        Arc::new(Core::new(Arc::new(Auth::signed_out(reqwest::Client::new())), registry, dir))
    }

    fn listed(core: &Core, owner: &str, number: u64, login: &str) -> Connection {
        let connection = Connection::github_project(owner, number, login, "Roadmap");
        AppConfig::update(&core.data_dir, |config| connections::bind(config, Binding::github_project(&connection)).unwrap()).unwrap();
        core.registry.register(connection.clone());
        connection
    }

    fn scope(c: &Connection) -> Scope {
        Scope { connection_id: c.id.clone(), account_id: c.account.to_ascii_lowercase() }
    }

    async fn one_item(core: &Core, c: &Connection) -> crate::domain::WorkItem {
        let found = core.search_cached(&scope(c), &Filter::And { filters: vec![] }).await.unwrap();
        assert_eq!(found.len(), 1, "{found:?}");
        found.into_iter().next().unwrap()
    }

    async fn served(body: &str, scopes: &str) -> Server {
        serve(vec![("POST /graphql", vec![answer(body, scopes)])]).await
    }

    /// A Core with one synced project holding a draft issue whose node id has lower-case letters, and that item.
    pub(crate) async fn synced_project() -> (Arc<Core>, Scope, ItemRef, Server) {
        let server = served(&page(vec![draft("PVTI_lADOmixedCase", "Sketch", todo())], None), "project").await;
        let id = Connection::github_project(OWNER, 7, LOGIN, "").id;
        let core = core_reading(HashMap::from([(id, (server.base.clone(), "gho_test"))]));
        let connection = listed(&core, OWNER, 7, LOGIN);
        core.sync_if_due(Trigger::Now).await.into_iter().for_each(|(_, r)| assert!(r.is_ok()));
        let item = one_item(&core, &connection).await.item;
        (core, scope(&connection), item, server)
    }

    pub(crate) async fn insert_run(core: &Core, scope: &Scope, run: &crate::domain::Run) {
        core.with_db_for(scope, |db| db.insert_run(run)).await.unwrap();
    }

    #[tokio::test]
    async fn a_draft_issue_turned_into_an_issue_keeps_its_key_workstream_pip_conversation_and_drafts() {
        let server = served(&page(vec![draft("PVTI_k", "Sketch", todo())], None), "project").await;
        let id = Connection::github_project(OWNER, 7, LOGIN, "").id;
        let core = core_reading(HashMap::from([(id.clone(), (server.base.clone(), "gho_test"))]));
        assert_eq!(core.add_github_project(LOGIN, OWNER, 7).await.unwrap(), id);
        let connection = core.registry.connection(&id).unwrap();
        assert_eq!(connection.display_name, "Roadmap");
        core.sync_if_due(Trigger::Now).await.into_iter().for_each(|(_, r)| assert!(r.is_ok()));
        let scope = scope(&connection);
        let item = one_item(&core, &connection).await.item;

        let ws = core.open_workstream(&scope, Some(item.clone()), None).await.unwrap();
        let conversation = format!("{id}:{}", item.key);
        core.pip_turn_begin(&scope, &conversation, "r1", "What next?", &Default::default(), "done").await.unwrap();
        let draft = crate::proposals::Draft { origin: Origin::Board, created_by: CreatedBy::User, intent: Intent::Transition { item: item.clone(), to: "opt_done".into() }, label: None, basis: None };
        let proposal = core.propose(&scope, draft).await.unwrap();

        add_route(&server.routes, "POST /graphql", vec![answer(&page(vec![issue("PVTI_k", 12, todo())], None), "project")]);
        core.sync_if_due(Trigger::Now).await.into_iter().for_each(|(_, r)| assert!(r.is_ok()));
        let now = one_item(&core, &connection).await;
        assert_eq!(now.item.key, item.key, "the key is the project item's, not the issue's");
        let shown = now.project.unwrap();
        assert_eq!((shown.content, shown.reference.as_deref()), (ProjectContent::Issue, Some("acme/shop#12")));
        assert_eq!(core.open_workstream(&scope, Some(now.item.clone()), None).await.unwrap().id, ws.id, "the workstream still finds it");
        assert_eq!(core.pip_turns(&conversation).await.unwrap().len(), 1, "so does Pip's conversation");
        let target = core.with_app_db(|db| Ok(db.proposal(&proposal.id)?.unwrap())).await.unwrap();
        assert_eq!(target.state, ProposalState::Pending);
        let ItemRef { external_id, .. } = target.intent.target().unwrap().clone();
        assert!(core.cache_item(&ItemRef { connection_id: id.clone(), key: external_id.clone(), external_id }).await.unwrap().is_some(), "and so does the draft");
    }

    #[tokio::test]
    async fn nothing_is_sent_without_an_approved_draft_and_approving_a_move_sends_it_once() {
        let (core, _, item, server) = synced_project().await;
        let proposal = core.draft_as_user(Intent::Transition { item: item.clone(), to: "opt_done".into() }, None).await.unwrap();
        assert!(mutations(&server).is_empty(), "a draft writes nothing");

        let page_again = page(vec![draft("PVTI_lADOmixedCase", "Sketch", todo())], None);
        let replies = vec![answer(&target_at("DRAFT_ISSUE", Some("opt_todo"), serde_json::json!({ "__typename": "DraftIssue" })), "project"), answer(&mutated("updateProjectV2ItemFieldValue"), "project"), answer(&page_again, "project")];
        add_route(&server.routes, "POST /graphql", replies);
        let done = core.approve_proposal(&proposal.id).await.unwrap();
        assert_eq!(done.state, ProposalState::Applied, "{:?}", done.error);
        let sent = mutations(&server);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["variables"]["input"]["itemId"], item.external_id.as_str());
    }

    #[tokio::test]
    async fn a_draft_to_a_redacted_item_and_a_comment_on_a_draft_issue_are_refused_when_made() {
        let (core, _, item, server) = synced_project().await;
        let comment = core.draft_as_user(Intent::Comment { item: item.clone(), body: Doc::paragraph("Hi") }, None).await.unwrap_err();
        assert_eq!(comment.to_string(), crate::tracker::project_no_comments().to_string());

        add_route(&server.routes, "POST /graphql", vec![answer(&page(vec![redacted("PVTI_lADOmixedCase")], None), "project")]);
        core.sync_if_due(Trigger::Now).await.into_iter().for_each(|(_, r)| assert!(r.is_ok()));
        let refused = core.draft_as_user(Intent::Transition { item, to: "opt_done".into() }, None).await.unwrap_err();
        assert_eq!(refused.to_string(), crate::tracker::project_redacted().to_string());
        assert!(mutations(&server).is_empty());
    }

    #[tokio::test]
    async fn approving_a_move_after_the_item_moved_on_github_writes_nothing_and_the_draft_can_be_replaced() {
        let (core, scope, item, server) = synced_project().await;
        let pip = |to: &str| crate::proposals::Draft::from_pip("r1", None, Intent::Transition { item: item.clone(), to: to.into() }, None);
        let proposal = core.propose(&scope, pip("opt_done")).await.unwrap();
        let moved = target_at("DRAFT_ISSUE", Some("opt_doing"), serde_json::json!({ "__typename": "DraftIssue" }));
        add_route(&server.routes, "POST /graphql", vec![answer(&moved, "project"), answer(&mutated("updateProjectV2ItemFieldValue"), "project")]);
        let done = core.approve_proposal(&proposal.id).await.unwrap();
        assert_eq!(done.state, ProposalState::Pending);
        assert!(done.error.as_deref().is_some_and(|e| e.contains("moved on GitHub") && e.contains("nothing was written")), "{:?}", done.error);
        assert!(mutations(&server).is_empty());
        let newer = core.propose(&scope, pip("opt_doing")).await.unwrap();
        let older = core.with_app_db(|db| Ok(db.proposal(&proposal.id)?.unwrap())).await.unwrap();
        assert_eq!(older.state, ProposalState::Retired(crate::proposals::REPLACED_REASON.into()), "a refusal that wrote nothing isn't kept as maybe sent");
        assert_eq!(older.superseded_by.as_deref(), Some(newer.id.as_str()));
    }

    #[tokio::test]
    async fn an_update_a_link_or_subtasks_on_a_project_item_are_refused_when_made() {
        let (core, _, item, server) = synced_project().await;
        let other = ItemRef { external_id: "PVTI_other".into(), key: "PVTI_other".into(), ..item.clone() };
        let intents = [
            Intent::Update { item: item.clone(), patch: Default::default() },
            Intent::Link { from: item.clone(), to: other, kind: crate::domain::LinkKind::Relates },
            Intent::Subtasks { parent: item.clone(), summaries: vec!["One".into()] },
        ];
        for intent in intents {
            let refused = core.draft_as_user(intent, None).await.unwrap_err();
            assert_eq!(refused.to_string(), crate::tracker::project_unsupported().to_string());
        }
        assert!(core.draft_as_user(Intent::Transition { item, to: "opt_done".into() }, None).await.is_ok(), "a move is still drafted");
        assert!(mutations(&server).is_empty());
    }

    #[tokio::test]
    async fn a_token_with_neither_scope_turns_off_only_its_own_project() {
        let body = page(vec![draft("PVTI_a", "Sketch", todo())], None);
        let (refused, fine) = (served(&body, "repo").await, served(&body, "read:project").await);
        let ann = Connection::github_project(OWNER, 7, LOGIN, "");
        let bo = Connection::github_project(OWNER, 8, "bo", "");
        let core = core_reading(HashMap::from([(ann.id.clone(), (refused.base.clone(), "gho_a")), (bo.id.clone(), (fine.base.clone(), "gho_b"))]));
        listed(&core, OWNER, 7, LOGIN);
        let bo = listed(&core, OWNER, 8, "bo");
        let results: HashMap<String, Result<_>> = core.sync_if_due(Trigger::Now).await.into_iter().collect();
        let e = results[&ann.id].as_ref().err().unwrap().to_string();
        assert!(e.starts_with("ann can't read GitHub Projects yet. Run `gh auth switch -u ann`"), "{e}");
        assert!(results[&bo.id].is_ok());
        let shown = core.cache_search(&Filter::And { filters: vec![] }, false).await.unwrap();
        assert_eq!(shown.iter().map(|i| i.item.connection_id.as_str()).collect::<Vec<_>>(), [bo.id.as_str()]);
    }

    #[tokio::test]
    async fn a_project_read_with_read_project_alone_syncs_and_its_drafts_wait_for_the_project_scope() {
        let server = served(&page(vec![draft("PVTI_a", "Sketch", todo())], None), "read:project").await;
        let id = Connection::github_project(OWNER, 7, LOGIN, "").id;
        let core = core_reading(HashMap::from([(id.clone(), (server.base.clone(), "gho_test"))]));
        let connection = listed(&core, OWNER, 7, LOGIN);
        core.sync_if_due(Trigger::Now).await.into_iter().for_each(|(_, r)| assert!(r.is_ok()));
        let item = one_item(&core, &connection).await.item;
        let draft = crate::proposals::Draft { origin: Origin::Board, created_by: CreatedBy::User, intent: Intent::Transition { item, to: "opt_done".into() }, label: None, basis: None };
        let proposal = core.propose(&scope(&connection), draft).await.unwrap();
        let e = core.approve_proposal(&proposal.id).await.unwrap_err().to_string();
        assert!(e.starts_with("ann can read this project but not change it.") && e.ends_with("This draft waits until then."), "{e}");
        let row = core.connections().await.unwrap().into_iter().find(|c| c.id == id).unwrap();
        assert_eq!(row.held.as_deref(), Some(crate::tracker::testing::project::waiting(LOGIN).as_str()));
        assert_eq!(server.seen.lock().unwrap().len(), 2, "a read for the watch choice and one for the sync, and no write");
    }

    #[tokio::test]
    async fn a_login_with_capitals_reaches_gh_as_typed_and_its_items_assigned_to_it_are_yours() {
        let mut shouted = issue("PVTI_b", 12, todo());
        shouted["content"]["assignees"] = serde_json::json!({ "nodes": [{ "login": "ANN" }] });
        let server = served(&page(vec![shouted], None), "read:project").await;
        let gh = crate::auth::fake_gh("unused");
        let script = "#!/bin/sh\n[ \"$*\" = \"auth token -h github.com -u Ann\" ] && echo gho_typed\n";
        std::fs::write(gh[0].join("gh"), script).unwrap();
        let dir = core_reading(HashMap::new()).data_dir.clone();
        let http = reqwest::Client::new();
        let github = crate::auth::GithubAuth::for_test(http.clone(), &server.base, gh);
        let registry = Registry::app_with(http.clone(), Arc::new(Auth::signed_out(http)), dir.clone(), github);
        let core = Arc::new(Core::new(Arc::new(Auth::signed_out(reqwest::Client::new())), registry, dir));
        let connection = listed(&core, OWNER, 7, "Ann");
        for (_, result) in core.sync_if_due(Trigger::Now).await {
            result.expect("gh gives the token for the login as typed");
        }
        assert_eq!(server.header_of(0, "authorization").as_deref(), Some("Bearer gho_typed"));
        let item = one_item(&core, &connection).await;
        let me = core.cache_me().await.unwrap();
        assert_eq!(item.assignee.unwrap().account_id, "ann", "GitHub's ANN is the Ann you typed");
        assert!(me.accounts.iter().any(|a| a.account_id == "ann" && a.connection_id == connection.id));
    }

    #[tokio::test]
    async fn a_github_project_with_no_jira_is_the_account_the_app_reads_as_signed_in() {
        let core = core_reading(HashMap::new());
        assert!(core.jira_status().await.unwrap().site.is_none());
        listed(&core, OWNER, 7, LOGIN);
        let status = core.jira_status().await.unwrap();
        assert_eq!(status.site.map(|s| s.name).as_deref(), Some("Roadmap"));
        assert_eq!(status.me.map(|m| m.account_id), Some(LOGIN.to_ascii_lowercase()));
    }

    #[tokio::test]
    async fn adding_a_project_reads_it_once_before_its_first_sync() {
        let server = served(&page(vec![draft("PVTI_a", "Sketch", todo())], None), "read:project").await;
        let id = Connection::github_project(OWNER, 7, LOGIN, "").id;
        let core = core_reading(HashMap::from([(id.clone(), (server.base.clone(), "gho_test"))]));
        core.add_github_project(LOGIN, OWNER, 7).await.unwrap();
        core.sync_if_due(Trigger::Now).await.into_iter().for_each(|(_, r)| assert!(r.is_ok()));
        assert_eq!(server.seen.lock().unwrap().len(), 2, "one read to add it and one to sync it");
    }

    #[tokio::test]
    async fn picking_a_field_gives_the_columns_from_the_next_sync_and_the_row_shows_it() {
        let priority = serde_json::json!({ "id": "PVTSSF_p", "name": "Priority", "options": [{ "id": "p1", "name": "P1" }] });
        let value = serde_json::json!({ "optionId": "p1", "name": "P1", "field": { "id": "PVTSSF_p", "name": "Priority" } });
        let server = served(&page_with(vec![priority], vec![draft("PVTI_a", "Sketch", Some(value))], None, 4000), "read:project").await;
        let id = Connection::github_project(OWNER, 7, LOGIN, "").id;
        let core = core_reading(HashMap::from([(id.clone(), (server.base.clone(), "gho_test"))]));
        let connection = listed(&core, OWNER, 7, LOGIN);
        let notice = core.sync_if_due(Trigger::Now).await.remove(0).1.unwrap().notice;
        assert!(notice.unwrap().contains("Pick the field that gives the board's columns: Priority."));
        assert_eq!(one_item(&core, &connection).await.status.name, "No Status");

        core.set_project_field(&id, Some(" Priority ")).await.unwrap();
        assert!(core.sync_if_due(Trigger::Now).await.remove(0).1.unwrap().notice.is_none());
        assert_eq!(one_item(&core, &connection).await.status.name, "P1");
        let row = core.connections().await.unwrap().into_iter().find(|c| c.id == id).unwrap();
        assert_eq!(row.field.as_deref(), Some("Priority"));
        assert!(core.set_project_field("jira:site:me", Some("Status")).await.is_err(), "only a project has a field to pick");
    }

    #[tokio::test]
    async fn a_sync_near_the_points_budget_puts_off_the_next_one() {
        let server = served(&page_with(vec![], vec![draft("PVTI_a", "Sketch", None)], None, 1500), "read:project").await;
        let id = Connection::github_project(OWNER, 7, LOGIN, "").id;
        let core = core_reading(HashMap::from([(id.clone(), (server.base.clone(), "gho_test"))]));
        listed(&core, OWNER, 7, LOGIN);
        core.sync_if_due(Trigger::Now).await.into_iter().for_each(|(_, r)| assert!(r.is_ok()));
        let schedules = core.schedules.lock().unwrap();
        let now = Utc::now();
        assert!(!schedules[&id].due(now + Duration::minutes(5), Trigger::Timer), "an ordinary sync would be due after a minute");
        assert!(schedules[&id].due(now + Duration::minutes(11), Trigger::Timer));
    }

    /// A Core on the real GitHub Project `GOSSAMR_PROJECT` as `GOSSAMR_PROJECT_LOGIN`, synced once. It stops when the
    /// login's token has none of `scopes`, and never refreshes them.
    async fn real_core(scopes: &[&str]) -> (Arc<Core>, Connection, std::path::PathBuf, String) {
        let project = std::env::var("GOSSAMR_PROJECT").expect("GOSSAMR_PROJECT=<owner>/<number>");
        let login = std::env::var("GOSSAMR_PROJECT_LOGIN").expect("GOSSAMR_PROJECT_LOGIN=<gh login>");
        let (owner, number) = project.split_once('/').and_then(|(o, n)| Some((o.to_string(), n.parse::<u64>().ok()?))).expect("<owner>/<number>");
        let path = std::env::var_os("PATH").unwrap_or_default();
        let dirs: Vec<std::path::PathBuf> = ["/opt/homebrew/bin", "/usr/local/bin"].iter().map(std::path::PathBuf::from).chain(std::env::split_paths(&path)).collect();
        let http = crate::net::client();
        let credentials = crate::auth::GithubAuth::for_test(http.clone(), crate::codehost::github::API_BASE, dirs).credentials(&login);
        let token = credentials.token().await.expect("gh gives a token for the login");
        let res = http.get(format!("{}/user", crate::codehost::github::API_BASE)).bearer_auth(&token).send().await.unwrap();
        let held = res.headers().get("x-oauth-scopes").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
        let has = |s: &str| held.split(',').any(|x| x.trim() == s);
        assert!(scopes.iter().any(|s| has(s)), "{login} has none of {scopes:?}, so the test stops. The owner can add it in Terminal; the test never does.");

        let core = core_reading(HashMap::new());
        let dir = core.data_dir.clone();
        let core = Arc::new(Core::new(
            Arc::new(Auth::signed_out(http.clone())),
            Registry::new(move |c| crate::tracker::testing::project::real_tracker(http.clone(), credentials.clone(), c)),
            dir.clone(),
        ));
        let connection = listed(&core, &owner, number, &login);
        for (_, result) in core.sync_if_due(Trigger::Now).await {
            result.expect("the project syncs");
        }
        (core, connection, dir, token)
    }

    /// Writes to a real scratch GitHub Project, only through drafts it approves itself. It moves the project's first
    /// draft issue to another column, clears its column, then puts it back where it was. With
    /// `GOSSAMR_PROJECT_COMMENT=1` it also comments once on the issue `GOSSAMR_PROJECT_ISSUE` names, and checks on
    /// GitHub that the comment is there once. It runs only when `GOSSAMR_PROJECT_WRITE` names the same project as
    /// `GOSSAMR_PROJECT`, and stops if the login lacks `project`.
    #[tokio::test]
    #[ignore = "writes to a real scratch GitHub Project through the real gh"]
    async fn github_project_write_real() {
        let project = std::env::var("GOSSAMR_PROJECT").expect("GOSSAMR_PROJECT=<owner>/<number>");
        assert_eq!(std::env::var("GOSSAMR_PROJECT_WRITE").ok().as_deref(), Some(project.as_str()), "GOSSAMR_PROJECT_WRITE must name the scratch project too");
        let (core, connection, dir, token) = real_core(&["project"]).await;
        let scope = scope(&connection);
        let now = |core: Arc<Core>, key: String| {
            let scope = scope.clone();
            async move {
                let items = core.search_cached(&scope, &Filter::And { filters: vec![] }).await.unwrap();
                items.into_iter().find(|i| i.item.key == key).expect("the item is still in the project")
            }
        };
        let approve = |core: Arc<Core>, intent: Intent| async move {
            let drafted = core.draft_as_user(intent, None).await.unwrap();
            let done = core.approve_proposal(&drafted.id).await.unwrap();
            assert_eq!(done.state, ProposalState::Applied, "{:?}", done.error);
            for (_, result) in core.sync_if_due(Trigger::Now).await {
                result.expect("the project syncs");
            }
        };

        let items = core.search_cached(&scope, &Filter::And { filters: vec![] }).await.unwrap();
        let item = items.iter().find(|i| i.project.as_ref().is_some_and(|p| p.content == ProjectContent::DraftIssue)).expect("the project holds a draft issue").clone();
        let before = item.status.id.clone();
        let columns = core.containers_in(&scope).await.unwrap()[0].workflow.statuses.clone();
        let other = columns.iter().find(|s| s.id != before && s.id != crate::tracker::testing::project::NO_STATUS_ID).expect("another column").id.clone();
        let key = item.item.key.clone();

        approve(core.clone(), Intent::Transition { item: item.item.clone(), to: other.clone() }).await;
        assert_eq!(now(core.clone(), key.clone()).await.status.id, other, "the approved move moved it");
        approve(core.clone(), Intent::Transition { item: item.item.clone(), to: crate::tracker::testing::project::NO_STATUS_ID.into() }).await;
        assert_eq!(now(core.clone(), key.clone()).await.status.id, crate::tracker::testing::project::NO_STATUS_ID, "the approved clear cleared it");
        approve(core.clone(), Intent::Transition { item: item.item.clone(), to: before.clone() }).await;
        assert_eq!(now(core.clone(), key).await.status.id, before, "it is back where it was");

        if std::env::var("GOSSAMR_PROJECT_COMMENT").as_deref() == Ok("1") {
            // Only the scratch issue named here takes a comment, whatever else the project holds.
            let named = std::env::var("GOSSAMR_PROJECT_ISSUE").expect("GOSSAMR_PROJECT_ISSUE=<owner>/<repo>#<number>, an issue in a scratch repository");
            let (repo, number) = named.split_once('#').expect("<owner>/<repo>#<number>");
            let issue = items.iter().find(|i| i.project.as_ref().and_then(|p| p.reference.as_deref()).is_some_and(|r| r.eq_ignore_ascii_case(&named))).expect("the named issue is in the project");
            let body = format!("A test comment from Gossamr's real write test, {}.", Utc::now().to_rfc3339());
            approve(core.clone(), Intent::Comment { item: issue.item.clone(), body: Doc::paragraph(&body) }).await;
            let url = format!("{}/repos/{repo}/issues/{number}/comments?per_page=100", crate::codehost::github::API_BASE);
            let res = crate::net::client().get(url).bearer_auth(&token).header("User-Agent", "gossamr-test").send().await.unwrap();
            let comments: Vec<serde_json::Value> = res.error_for_status().unwrap().json().await.unwrap();
            assert_eq!(comments.iter().filter(|c| c["body"].as_str().is_some_and(|b| b.trim() == body)).count(), 1, "the comment posted once");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// On the owner's scratch Project, named as `GOSSAMR_PROJECT=<owner>/<number>` and read as `GOSSAMR_PROJECT_LOGIN`
    /// through the real `gh`. It holds a draft issue, an issue and a pull request. The test only reads, and stops when
    /// the login lacks `read:project` rather than refreshing its scopes.
    #[tokio::test]
    #[ignore = "reads a real GitHub Project through the real gh"]
    async fn github_project_read_real() {
        let (core, connection, dir, _) = real_core(&["read:project", "project"]).await;
        let items = core.search_cached(&scope(&connection), &Filter::And { filters: vec![] }).await.unwrap();
        let columns: Vec<String> = core.containers_in(&scope(&connection)).await.unwrap()[0].workflow.statuses.iter().map(|s| s.id.clone()).collect();
        let kinds: Vec<ProjectContent> = items.iter().filter_map(|i| i.project.as_ref().map(|p| p.content)).collect();
        for kind in [ProjectContent::DraftIssue, ProjectContent::Issue, ProjectContent::PullRequest] {
            assert!(kinds.contains(&kind), "the project holds a {kind:?}: {kinds:?}");
        }
        for i in &items {
            assert!(columns.contains(&i.status.id), "{} sits in a column of the board", i.item.key);
            println!("{:?} {} in {}", i.project.as_ref().unwrap().content, i.project.as_ref().unwrap().reference.as_deref().unwrap_or("(draft)"), i.status.name);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
