//! Where agents run: the harness beside the app, or `harness serve` on your own server (proposal 3.5). The app reaches
//! a server by forwarding its socket over SSH to a socket in the local harness's folder, and speaks TLS through it with
//! both proofs bound to the channel. One harness at a time: while a server is chosen, the app starts no harness here.

use std::ffi::OsString;
use std::io::Write;
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// The vault account of the server's client token, apart from the one of the harness beside the app.
pub const SERVER_TOKEN_ACCOUNT: &str = "harness-server";
/// In the local harness's folder: which server, while one is chosen, and the near end of its forward.
const HOME_FILE: &str = "server.json";
const NEAR: &str = "server.sock";
const FORWARD_LOG: &str = "forward.log";
/// The pid and start time of the `ssh` the app started, so one a quit or a crash left is stopped later.
const FORWARD_PID: &str = "forward.pid";
/// The macOS one, as an app started from the Dock has no shell's PATH.
pub const SSH: &str = "/usr/bin/ssh";
/// How long `ssh` has to sign in and make the forward: an agent may ask you to approve the key first.
pub const SIGN_IN_WITHIN: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Server {
    /// What `ssh` connects to: a host, `user@host`, or a name from your `~/.ssh/config`.
    pub host: String,
    /// The harness's socket on the server, as `harness serve` prints it.
    pub socket: String,
}

impl Server {
    /// Why `ssh` must not be given this, in the app's words. A host is never read as an option, and the socket path is
    /// one `ssh` passes on as it is (`forwardable`).
    pub fn refused(&self) -> Option<String> {
        let plain = |text: &str| !text.is_empty() && !text.chars().any(|c| c.is_whitespace() || c.is_control());
        if !plain(&self.host) || self.host.starts_with('-') {
            return Some("Give the server as a host name, user@host, or a name from your SSH config.".into());
        }
        if !self.socket.starts_with('/') || !forwardable(&self.socket) {
            return Some("Give the full path of the harness's socket on the server, as `harness serve` prints it.".into());
        }
        None
    }
}

/// Whether `ssh` reads `path` in `-L` as that path: no `:`, which ends it, no `$` or `%`, which it expands from the
/// app's environment and its own tokens, and no control character.
pub fn forwardable(path: &str) -> bool {
    !path.chars().any(|c| matches!(c, ':' | '$' | '%') || c.is_control())
}

/// The server chosen in `dir`, if any. A file that can't be read chooses none.
pub fn load(dir: &Path) -> Option<Server> {
    let server: Server = serde_json::from_slice(&std::fs::read(dir.join(HOME_FILE)).ok()?).ok()?;
    server.refused().is_none().then_some(server)
}

/// Keeps `server` as the one chosen, or none.
pub fn keep(dir: &Path, server: Option<&Server>) -> std::io::Result<()> {
    let path = dir.join(HOME_FILE);
    let Some(server) = server else {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    };
    let tmp = dir.join(format!("{HOME_FILE}.tmp"));
    let mut file = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(&tmp)?;
    file.write_all(&serde_json::to_vec(server)?)?;
    std::fs::rename(tmp, path)
}

/// The near end of the forward, in `dir`.
pub fn near(dir: &Path) -> PathBuf {
    dir.join(NEAR)
}

/// `ssh`'s arguments for a forward of the server's socket to `near`: no command, no terminal, no prompt (keys and the
/// agent only, as an app has no terminal to ask in), and it exits when the forward can't be made, the server doesn't
/// answer within 10 s, or stops answering. No shared connection: with `ControlPersist` a master would fork away from the app, keep the forward after
/// it is stopped, and leave the app's own `ssh` exiting at once.
pub fn ssh_args(server: &Server, near: &Path) -> Vec<OsString> {
    let options = ["BatchMode=yes", "ConnectTimeout=10", "ExitOnForwardFailure=yes", "StreamLocalBindUnlink=yes", "ServerAliveInterval=15", "ServerAliveCountMax=3", "ControlMaster=no", "ControlPath=none"];
    let mut args: Vec<OsString> = vec!["-N".into(), "-T".into()];
    for option in options {
        args.extend(["-o".into(), option.into()]);
    }
    args.push("-L".into());
    let mut forward = near.as_os_str().to_owned();
    forward.push(":");
    forward.push(&server.socket);
    args.extend([forward, "--".into(), server.host.clone().into()]);
    args
}

/// A forward the app started. Dropped, it is stopped, by the pid of the app's own child, and its near end removed.
pub trait Forwarding: Send {
    fn alive(&mut self) -> bool;
    /// What it said as it went, for the person.
    fn last_words(&self) -> String;
}

/// Starts forwards. `ssh` for the app; a test may relay in its own process.
pub trait Forwarder: Send + Sync {
    fn start(&self, server: &Server, near: &Path) -> std::io::Result<Box<dyn Forwarding>>;
}

pub struct Ssh(pub PathBuf);

impl Forwarder for Ssh {
    fn start(&self, server: &Server, near: &Path) -> std::io::Result<Box<dyn Forwarding>> {
        let log_path = near.with_file_name(FORWARD_LOG);
        let log = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(&log_path)?;
        let mut command = Command::new(&self.0);
        command.args(ssh_args(server, near)).stdin(Stdio::null()).stdout(Stdio::null()).stderr(log);
        let mut child = command.spawn()?;
        let pid_file = near.with_file_name(FORWARD_PID);
        // An `ssh` the app can't find again after a quit is one it could never stop: it goes at once.
        if let Err(e) = record(&pid_file, &child, server) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
        Ok(Box::new(SshForward { child, near: near.to_owned(), log: log_path, pid_file }))
    }
}

struct SshForward {
    child: Child,
    near: PathBuf,
    log: PathBuf,
    pid_file: PathBuf,
}

impl Forwarding for SshForward {
    fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn last_words(&self) -> String {
        let said = std::fs::read_to_string(&self.log).unwrap_or_default();
        said.lines().rev().find(|line| !line.trim().is_empty()).unwrap_or("ssh gave no reason").to_owned()
    }
}

impl Drop for SshForward {
    fn drop(&mut self) {
        if self.alive() {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.pid_file);
        remove_socket(&self.near);
    }
}

/// The `ssh` of a forward, the app that started it and its server. Two apps on one harness folder share one forward.
#[derive(Serialize, Deserialize)]
struct Recorded {
    ssh: harness::process::Process,
    app: harness::process::Process,
    server: Server,
}

fn record(pid_file: &Path, child: &Child, server: &Server) -> std::io::Result<()> {
    let (Some(ssh), Some(app)) = (process(child.id()), process(std::process::id())) else {
        return Err(std::io::Error::other("its start time couldn't be read"));
    };
    let mut file = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(pid_file)?;
    file.write_all(&serde_json::to_vec(&Recorded { ssh, app, server: server.clone() })?)
}

fn process(pid: u32) -> Option<harness::process::Process> {
    harness::process::started_of(pid).map(|started| harness::process::Process { pid, started })
}

fn recorded(dir: &Path) -> Option<Recorded> {
    serde_json::from_slice(&std::fs::read(dir.join(FORWARD_PID)).ok()?).ok()
}

/// The server another Gossamr, still running, keeps a forward to in `dir`. This app uses that forward when it goes to
/// the same server, and stops nothing of it.
pub fn kept_by_another(dir: &Path) -> Option<Server> {
    let kept = recorded(dir)?;
    let theirs = Some(&kept.app) != process(std::process::id()).as_ref() && harness::process::alive(&kept.app) && harness::process::alive(&kept.ssh);
    theirs.then_some(kept.server)
}

/// Stops the `ssh` this app started, or one an app that has gone left running, found by the pid and start time it
/// recorded: a process that is not that one is sent nothing, and another running Gossamr's forward is left alone.
pub fn stop_left(dir: &Path) {
    let Some(kept) = recorded(dir) else { return remove_socket(&near(dir)) };
    if Some(&kept.app) != process(std::process::id()).as_ref() && harness::process::alive(&kept.app) {
        return;
    }
    if harness::process::alive(&kept.ssh) {
        // SAFETY: kill has no preconditions; the pid is the app's own `ssh`, as its start time shows.
        unsafe { libc::kill(kept.ssh.pid as libc::pid_t, libc::SIGTERM) };
    }
    let _ = std::fs::remove_file(dir.join(FORWARD_PID));
    remove_socket(&near(dir));
}

/// Removes a socket left at `path`, and nothing else that may be there.
pub fn remove_socket(path: &Path) {
    if std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_socket()) {
        let _ = std::fs::remove_file(path);
    }
}

/// Waits until the forward's near end is there, or it went, or `within` passed: the near end comes once `ssh` has
/// signed in and made the forward.
pub async fn ready(forward: &mut dyn Forwarding, near: &Path, within: Duration) -> Result<(), String> {
    let start = Instant::now();
    loop {
        if std::fs::symlink_metadata(near).is_ok_and(|meta| meta.file_type().is_socket()) {
            return Ok(());
        }
        if !forward.alive() {
            return Err(format!("The SSH forward to your server stopped: {}", forward.last_words()));
        }
        if start.elapsed() > within {
            return Err(format!("The SSH forward to your server wasn't ready within {} s.", within.as_secs()));
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}
