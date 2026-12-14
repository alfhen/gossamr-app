//! A harness served in the test's own process, from a temp data folder, on the mock provider.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use harness::api::Op;
use harness::auth::Token;
use harness::client::Client;
use harness::driver::Driver;
use harness::mock::{Mock, Script};
use harness::server::Server;
use harness::session::Settings;

use super::Connect;

pub const WAIT: Duration = Duration::from_secs(20);

pub struct Served {
    pub _tmp: tempfile::TempDir,
    pub dir: PathBuf,
    pub token: Token,
    task: Option<tokio::task::JoinHandle<harness::error::Result<()>>>,
    /// The provider, kept over a restart as a real one keeps its sessions, so a session can be resumed.
    mock: Option<Mock>,
}

impl Served {
    pub fn new(script: &str, turn_limit: usize) -> Served {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("h");
        let token = Token::random();
        let mut served = Served { _tmp: tmp, dir, token, task: None, mock: None };
        served.serve(script, turn_limit);
        served
    }

    /// Serves the data folder, again after a shutdown.
    /// Serves the data folder, again after a shutdown with the same provider, so its sessions can be resumed.
    pub fn serve(&mut self, script: &str, turn_limit: usize) {
        let mock = self.mock.get_or_insert_with(|| Mock::new(Script::parse(script).unwrap())).clone();
        let drivers: Vec<(String, Arc<dyn Driver>)> = vec![("mock".into(), Arc::new(mock))];
        // Once its lock is free: just after a shutdown, a child another test's thread is starting holds a copy of the
        // lock's descriptor until it execs.
        let given = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let server = loop {
            let first = self.token.clone();
            match Server::bind(&self.dir, move || Some(first), drivers.clone(), Settings { turn_limit, ..Settings::default() }) {
                Err(harness::error::Error::InUse(_)) if std::time::Instant::now() < given => std::thread::sleep(std::time::Duration::from_millis(10)),
                bound => break bound.unwrap(),
            }
        };
        self.task = Some(tokio::spawn(server.run()));
    }

    /// Serves with what the harness knows of the machine: a home folder and a shell, for sessions that name a repo.
    pub fn serve_on(&mut self, script: &str, turn_limit: usize, setup: harness::work::Setup) {
        self.serve_as(script, turn_limit, setup, "mock");
    }

    /// `serve_on`, with the mock under `provider`'s name, so the app opens it as it opens that provider.
    pub fn serve_as(&mut self, script: &str, turn_limit: usize, setup: harness::work::Setup, provider: &str) {
        let mock = Mock::new(Script::parse(script).unwrap());
        self.mock = Some(mock.clone());
        let drivers: Vec<(String, Arc<dyn Driver>)> = vec![(provider.into(), Arc::new(mock))];
        let first = self.token.clone();
        let server = Server::bind_with(&self.dir, move || Some(first), drivers, Settings { turn_limit, ..Settings::default() }, setup).unwrap();
        self.task = Some(tokio::spawn(server.run()));
    }

    /// Serves the data folder again after a shutdown, with the same provider and its sessions. A task of the old
    /// harness may hold its store's lock a moment after it stopped, so a folder still in use is tried again.
    pub async fn serve_again(&mut self, turn_limit: usize) {
        let mock = self.mock.clone().expect("served before");
        let bound = tokio::time::timeout(WAIT, async {
            loop {
                let drivers: Vec<(String, Arc<dyn Driver>)> = vec![("mock".into(), Arc::new(mock.clone()))];
                let first = self.token.clone();
                match Server::bind(&self.dir, move || Some(first), drivers, Settings { turn_limit, ..Settings::default() }) {
                    Err(harness::error::Error::InUse(_)) => tokio::time::sleep(Duration::from_millis(20)).await,
                    bound => return bound.unwrap(),
                }
            }
        });
        let server = bound.await.expect("the old harness let go of its folder");
        self.task = Some(tokio::spawn(server.run()));
    }

    /// Serves the data folder, again after a shutdown, with `drivers` and what `setup` says the harness knows of the
    /// machine, made again for each try.
    pub async fn serve_drivers(&mut self, drivers: Vec<(String, Arc<dyn Driver>)>, turn_limit: usize, setup: impl Fn() -> harness::work::Setup) {
        let bound = tokio::time::timeout(WAIT, async {
            loop {
                let first = self.token.clone();
                match Server::bind_with(&self.dir, move || Some(first), drivers.clone(), Settings { turn_limit, ..Settings::default() }, setup()) {
                    Err(harness::error::Error::InUse(_)) => tokio::time::sleep(Duration::from_millis(20)).await,
                    bound => return bound.unwrap(),
                }
            }
        });
        let server = bound.await.expect("the old harness let go of its folder");
        self.task = Some(tokio::spawn(server.run()));
    }

    /// The mock this harness has served, to serve it again under another name.
    pub fn mock(&self) -> Mock {
        self.mock.clone().expect("served before")
    }

    /// Not serving yet, for `serve_on`.
    pub fn idle() -> Served {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("h");
        Served { _tmp: tmp, dir, token: Token::random(), task: None, mock: None }
    }

    pub async fn client(&self) -> Client {
        Client::connect(&self.dir, &self.token).await.unwrap()
    }

    /// Stops the harness through its own `shutdown` and waits until it has freed the data folder.
    pub async fn shut_down(&mut self) {
        self.shut_down_as(None).await;
    }

    /// `shut_down`, after which no session it stopped may carry on, for `no_carry_on`, as Settings > Stop asks.
    pub async fn shut_down_as(&mut self, no_carry_on: Option<&str>) {
        let mut client = self.client().await;
        client.call(Op::Shutdown { no_carry_on: no_carry_on.map(str::to_owned) }).await.unwrap();
        tokio::time::timeout(WAIT, self.task.take().unwrap()).await.unwrap().unwrap().unwrap();
    }
}

impl Drop for Served {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// Connects with the test's token.
pub struct Direct {
    pub dir: PathBuf,
    pub token: Token,
}

#[async_trait]
impl Connect for Direct {
    async fn connect(&self) -> Result<Client, String> {
        Client::connect(&self.dir, &self.token).await.map_err(|e| e.to_string())
    }

    async fn host(&self) -> Result<Arc<dyn crate::runs::wave_host::Launch>, String> {
        Ok(Arc::new(InProcess { dir: self.dir.clone(), token: self.token.clone() }))
    }
}

/// A file in the harness's folder that has every wave host refuse to start, as one does once agents moved.
pub const REFUSE_LAUNCHES: &str = "refuse-launches";
/// A file in the harness's folder with a line for each host started: the `BOT_LOGINS` it was given, or `-`. The host
/// runs in the test's own process, whose environment no launch can set.
pub const LAUNCHED_BOT_LOGINS: &str = "launched-bot-logins";

/// A wave's workflow host in the test's own process, as the harness program runs it.
pub struct InProcess {
    pub dir: PathBuf,
    pub token: Token,
}

impl crate::runs::wave_host::Launch for InProcess {
    fn launch(&self, args: Vec<String>, cwd: &std::path::Path, env: &harness::env::RunEnv) -> Result<crate::runs::wave_host::Hosted, String> {
        if self.dir.join(REFUSE_LAUNCHES).exists() {
            return Err(crate::runs::wave_host::AGENTS_MOVED.to_owned());
        }
        let bots = env.get(crate::domain::wave_host::BOT_LOGINS).map_or("-".into(), |b| b.to_string_lossy().into_owned());
        let mut noted = std::fs::OpenOptions::new().create(true).append(true).open(self.dir.join(LAUNCHED_BOT_LOGINS)).map_err(|e| e.to_string())?;
        std::io::Write::write_all(&mut noted, format!("{bots}\n").as_bytes()).map_err(|e| e.to_string())?;
        let mut words: Vec<&str> = args.iter().map(String::as_str).collect();
        words.extend(["--token-stdin", "--until-stdin-closes"]);
        let (command, ..) = harness::workflow::parse(&words).ok_or("not a workflow command")?;
        let stop = Arc::new(tokio::sync::Notify::new());
        let (dir, token, cwd, gone) = (self.dir.clone(), self.token.clone(), cwd.to_owned(), stop.clone());
        let (said, says) = tokio::sync::oneshot::channel();
        // On a runtime of its own, dropped at a stop as a process that exits drops all it holds: the journal's lock
        // and the steps still running go with it, unfinished.
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
            let ended = runtime.block_on(async move {
                tokio::select! {
                    ended = harness::workflow::execute_in(command, &dir, token, &cwd, Arc::new(tokio::sync::Notify::new())) => Some(ended),
                    () = gone.notified() => None,
                }
            });
            runtime.shutdown_background();
            let _ = said.send(match ended {
                Some(Ok(true)) => Ok(()),
                Some(Ok(false)) => Err("The workflow stopped.".to_owned()),
                Some(Err(e)) => Err(e.to_string()),
                None => Err("The workflow host was stopped.".to_owned()),
            });
        });
        let ended = tokio::spawn(async move { says.await.unwrap_or_else(|_| Err("The workflow host went.".to_owned())) });
        Ok(crate::runs::wave_host::Hosted { ended, stop, data: self.dir.clone() })
    }
}

/// `Direct`, as the harness on your server is reached: none of this Mac's folders or CLIs are its.
pub struct OnServer(pub Direct);

#[async_trait]
impl Connect for OnServer {
    async fn connect(&self) -> Result<Client, String> {
        self.0.connect().await
    }

    fn server(&self) -> Option<String> {
        Some("build-box".into())
    }
}

