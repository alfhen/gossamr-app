//! `harness serve`: the client API on a Unix socket in the data folder, which only the user can open. Each connection
//! proves a client token first (see `auth`), then sends calls and gets the events of the sessions it opened or
//! watches.

use std::collections::{HashMap, VecDeque};
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::Poll;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::{UnixListener, UnixStream};
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc::{self, Sender};
use tokio::task::{AbortHandle, JoinSet};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::tungstenite::protocol::frame::{CloseFrame, coding::CloseCode};
use tokio_tungstenite::{WebSocketStream, accept_async_with_config};

use crate::api::{BEFORE_PROOF_MAX, Call, DESCRIPTOR, Descriptor, Hello, MAX_MESSAGE, Op, PAGE_BYTES, PROTOCOL, Proof, Reply, socket_path};
use crate::auth::{Token, decode, encode, harness_proof, verify_bound};
use crate::driver::Driver;
use crate::error::{Error, Result};
use crate::event::{Body, Event};
use crate::tls::{Binding, Io};
use tokio_rustls::TlsAcceptor;
use crate::driver::random_hex;
use crate::providers::{check, with_usual};
use crate::session::{Feed, Harness, Open, Settings};
use crate::store::Store;
use crate::work::{Setup, check_work};

/// The most logins one `providers` call may name.
pub const MAX_LOGINS_ASKED: usize = 16;
/// How often the sweep runs while the harness serves.
pub const SWEEP_EVERY: Duration = Duration::from_secs(60 * 60);
/// Events waiting to be written to one client. Past it its watches wait, and their live events wait on channels that
/// drop none, because a locked session's events cannot be read back from the store.
const PUSH_QUEUE: usize = 256;
/// How long a connection being ended has to take its close frame before its socket is dropped.
const CLOSE_WITHIN: Duration = Duration::from_secs(1);
/// Messages from one client read while a write to it was under way, at most, and their bytes. Past either the harness
/// reads no more from it until the write is done, so a client that sends without reading cannot make it hold more. A
/// message's size is known only once it is read, so the last one can take the bytes held to just under twice this.
const CALLS_WAITING: usize = 64;
const CALL_BYTES_WAITING: usize = MAX_MESSAGE;
/// Messages read in one turn of a write, so a peer that never pauses cannot keep the write from being polled.
const READS_A_TURN: usize = 32;

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// How long a new connection has for the WebSocket handshake and its proof, together.
    pub proof_within: Duration,
    /// Connections that have not proven a token yet. One past it is closed at once.
    pub proving: usize,
    /// Proven connections. One past it is told so and closed.
    pub proven: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits { proof_within: Duration::from_secs(10), proving: 8, proven: 64 }
    }
}

/// Counts a connection in one of the two caps while it holds this.
struct Counted(Arc<AtomicUsize>);

impl Counted {
    /// Counts one more unless `cap` are counted; one step, so two at once cannot pass it.
    fn take(count: &Arc<AtomicUsize>, cap: usize) -> Option<Counted> {
        let mut now = count.load(Ordering::Acquire);
        while now < cap {
            match count.compare_exchange_weak(now, now + 1, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return Some(Counted(count.clone())),
                Err(seen) => now = seen,
            }
        }
        None
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

pub struct Server {
    harness: Harness,
    listener: UnixListener,
    dir: PathBuf,
    /// Taken at bind, so a stop that comes once the socket is there is never missed.
    stops: (Signal, Signal),
    limits: Limits,
    sweep_every: Duration,
    /// For a client that starts TLS, as one through a forward does: a key of this start's own.
    tls: TlsAcceptor,
}

/// Why `serve` does not start when the token on stdin is not one the store knows. `serve` then exits with
/// `UNKNOWN_TOKEN_EXIT`, so the app that started it can tell this from a harness that failed.
const UNKNOWN_TOKEN: &str = "the token on stdin is not one this data folder knows, so the harness does not start; the folder keeps the tokens it has";
pub const UNKNOWN_TOKEN_EXIT: u8 = 3;

/// Whether `bind` refused the token on stdin as one the store does not know.
pub fn unknown_token(e: &Error) -> bool {
    matches!(e, Error::Refused(why) if why == UNKNOWN_TOKEN)
}

impl Server {
    /// Takes the data folder and listens on its socket. A store with no client token yet takes `first_token`'s, the
    /// one the client that starts the harness hands over; with none, the harness does not start. A store that has
    /// tokens never takes another this way: one it does not know stops the start.
    pub fn bind(dir: &Path, first_token: impl FnOnce() -> Option<Token>, drivers: Vec<(String, Arc<dyn Driver>)>, settings: Settings) -> Result<Server> {
        Server::bind_with(dir, first_token, drivers, settings, Setup::default())
    }

    /// `bind`, with sessions taking their home folder, logins, clones and captured shell from `setup`.
    pub fn bind_with(dir: &Path, first_token: impl FnOnce() -> Option<Token>, drivers: Vec<(String, Arc<dyn Driver>)>, settings: Settings, setup: Setup) -> Result<Server> {
        let socket = socket_path(dir)?;
        let store = Store::open(dir)?;
        let tokens = store.client_tokens()?;
        if tokens.is_empty() {
            let token = first_token().ok_or_else(|| Error::Refused("no client token yet: give the first one on stdin".into()))?;
            store.add_client_token(&token.stored_key())?;
        } else if first_token().is_some_and(|token| !tokens.iter().any(|known| known.stored_key == token.stored_key())) {
            return Err(Error::Refused(UNKNOWN_TOKEN.into()));
        }
        let harness = Harness::with_setup(store, drivers, settings, Arc::new(setup.in_folder(dir)));
        // The store's lock is ours, so a socket or a descriptor left here is a dead harness's.
        let _ = std::fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket)?;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
        let descriptor = Descriptor { protocol: PROTOCOL, build: crate::BUILD_ID.into(), pid: std::process::id() };
        let path = dir.join(DESCRIPTOR);
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(path)?;
        file.write_all(serde_json::to_string(&descriptor)?.as_bytes())?;
        let stops = (signal(SignalKind::terminate())?, signal(SignalKind::interrupt())?);
        let tls = crate::tls::acceptor()?;
        Ok(Server { harness, listener, dir: dir.to_owned(), stops, limits: Limits::default(), sweep_every: SWEEP_EVERY, tls })
    }

    pub fn limits(mut self, limits: Limits) -> Server {
        self.limits = limits;
        self
    }

    /// A zero interval panics here, rather than in the sweeper, where the server would go on without its sweep.
    pub fn sweep_every(mut self, every: Duration) -> Server {
        assert!(!every.is_zero(), "the sweep needs an interval above zero");
        self.sweep_every = every;
        self
    }

    pub fn harness(&self) -> &Harness {
        &self.harness
    }

    /// Serves until a client asks for `shutdown` or the process is told to stop; then every session has stopped, the
    /// data folder is free, and the socket and the descriptor are gone.
    pub async fn run(self) -> Result<()> {
        let Server { harness, listener, dir, stops: (mut term, mut int), limits, sweep_every, tls } = self;
        // Aborted with `run` too, so a server dropped mid-run holds no harness, and no data folder, through it.
        let _sweeper = AbortOnDrop(harness.sweep_on_timer(sweep_every).0);
        let (queue, mut asked) = mpsc::unbounded_channel::<ShutdownAsk>();
        let asks = Asks { queue, answering: Arc::new(tokio::sync::RwLock::new(())) };
        let mut shutting = None;
        let mut connections = JoinSet::new();
        let (proving, proven, turning) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        loop {
            tokio::select! {
                accepted = listener.accept() => match accepted {
                    Ok((stream, _)) if same_user(&stream) => {
                        match Counted::take(&proving, limits.proving) {
                            Some(slot) => {
                                connections.spawn(connection(harness.clone(), stream, tls.clone(), limits, slot, proven.clone(), asks.clone()));
                            }
                            // As many are told why as may prove; any more are dropped at once.
                            None => {
                                if let Some(slot) = Counted::take(&turning, limits.proving) {
                                    tokio::spawn(turn_away(stream, tls.clone(), limits.proving, slot));
                                }
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(e) => eprintln!("harness: accept failed: {e}"),
                },
                Some(ask) = asked.recv() => {
                    shutting = Some(ask);
                    break;
                }
                _ = term.recv() => break,
                _ = int.recv() => break,
                Some(_) = connections.join_next(), if !connections.is_empty() => {}
            }
        }
        drop(listener);
        // Both before the store goes, so neither can be a next harness's.
        let _ = std::fs::remove_file(dir.join(crate::api::SOCKET));
        let _ = std::fs::remove_file(dir.join(DESCRIPTOR));
        // Every client that asked gets the answer; one that asks from now on is refused.
        asked.close();
        let mut shutting: Vec<ShutdownAsk> = shutting.into_iter().collect();
        while let Ok(ask) = asked.try_recv() {
            shutting.push(ask);
        }
        // Two clients may ask at once: one that forbids a carry on wins.
        let no_carry_on = shutting.iter().find_map(|ask| ask.no_carry_on.clone());
        let left = harness.shutdown_with(no_carry_on.as_deref()).await;
        if !left.is_empty() {
            eprintln!("harness: shut down without waiting longer for the stuck agents of sessions {}", left.join(", "));
        }
        // A client that asked for this, or was refused, gets its answer, if it takes it within a second, before its
        // connection ends.
        for ShutdownAsk { left: answer, .. } in shutting {
            let _ = answer.send(left.clone());
        }
        let _ = tokio::time::timeout(CLOSE_WITHIN, asks.answering.write()).await;
        connections.shutdown().await;
        Ok(())
    }
}

/// A client's `shutdown`, which `run` carries out: it gives the client the sessions it left.
struct ShutdownAsk {
    left: tokio::sync::oneshot::Sender<Vec<String>>,
    no_carry_on: Option<String>,
}

/// Where a client asks for `shutdown`. A client holds a read of `answering` until its answer is written, and `run`
/// waits for the write, up to `CLOSE_WITHIN`, before it ends the connections. A call that comes once that wait has
/// begun races the end of its connection, as any call then does.
#[derive(Clone)]
struct Asks {
    queue: mpsc::UnboundedSender<ShutdownAsk>,
    answering: Arc<tokio::sync::RwLock<()>>,
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn same_user(stream: &UnixStream) -> bool {
    // SAFETY: geteuid has no preconditions and cannot fail.
    stream.peer_cred().is_ok_and(|cred| cred.uid() == unsafe { libc::geteuid() })
}

/// Why a connection past the cap of those proving is turned away, after their count.
pub(crate) const STILL_PROVING: &str = "connections still proving a token: try again";

/// Tells a connection past the cap of those proving why it is closed, within a second.
async fn turn_away(stream: UnixStream, tls: TlsAcceptor, proving: usize, _slot: Counted) {
    let _ = tokio::time::timeout(Duration::from_secs(1), async {
        let (stream, _) = open(stream, &tls).await.ok()?;
        let mut ws = accept_async_with_config(stream, Some(config())).await.ok()?;
        let error = format!("the harness has {proving} {STILL_PROVING}");
        let _ = send(&mut ws, &Reply { error: Some(error), ..Reply::default() }, &mut VecDeque::new()).await;
        ws.close(None).await.ok()
    })
    .await;
}

/// The limits of a connection, both ways, from its start.
pub(crate) fn config() -> WebSocketConfig {
    WebSocketConfig::default().max_message_size(Some(MAX_MESSAGE)).max_frame_size(Some(MAX_MESSAGE))
}

pub(crate) type Ws = WebSocketStream<Box<dyn Io>>;

/// What one read of a connection gave.
pub(crate) type Incoming = Option<std::result::Result<Message, WsError>>;

/// The connection as the client began it: TLS, with the channel's binding, or the plain socket.
async fn open(stream: UnixStream, tls: &TlsAcceptor) -> std::io::Result<(Box<dyn Io>, Option<Binding>)> {
    match crate::tls::first_byte(&stream).await? {
        Some(crate::tls::HANDSHAKE) => crate::tls::accept(tls, stream).await.map(|(stream, binding)| (stream, Some(binding))),
        _ => Ok((Box::new(stream), None)),
    }
}

async fn send(ws: &mut Ws, reply: &Reply, read: &mut VecDeque<Incoming>) -> Result<()> {
    let mut text = serde_json::to_string(reply)?;
    if text.len() > MAX_MESSAGE {
        let error = format!("the answer is over the {MAX_MESSAGE}-byte limit of a message");
        text = serde_json::to_string(&Reply { id: reply.id, session: reply.session.clone(), error: Some(error), ..Reply::default() })?;
    }
    let room = |read: &VecDeque<Incoming>| read.len() < CALLS_WAITING && read.iter().map(size).sum::<usize>() < CALL_BYTES_WAITING;
    send_reading(ws, Message::text(text), read, room).await.map_err(|e| Error::Protocol(e.to_string()))
}

/// Sends `message`, and reads what the other end sends meanwhile into `read`, in order, while `room` says so and up to
/// the end of the connection. A socket holds a few KB each way, so two ends that each wrote without reading would wait
/// on each other for ever. A cancelled send leaves its frame whole in the connection's buffer, for the next write.
pub(crate) async fn send_reading(ws: &mut Ws, message: Message, read: &mut VecDeque<Incoming>, room: impl Fn(&VecDeque<Incoming>) -> bool) -> std::result::Result<(), WsError> {
    let mut message = Some(message);
    std::future::poll_fn(|cx| {
        if message.is_some() {
            match ws.poll_ready_unpin(cx) {
                Poll::Ready(Ok(())) => ws.start_send_unpin(message.take().expect("a message to send"))?,
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                Poll::Pending => {}
            }
        }
        if message.is_none() && ws.poll_flush_unpin(cx)?.is_ready() {
            return Poll::Ready(Ok(()));
        }
        for _ in 0..READS_A_TURN {
            if read.back().is_some_and(ends) || !room(read) {
                return Poll::Pending;
            }
            match ws.poll_next_unpin(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_)))) => {}
                Poll::Ready(incoming) => read.push_back(incoming),
            }
        }
        cx.waker().wake_by_ref();
        Poll::Pending
    })
    .await
}

/// Whether nothing can be read after it.
fn ends(incoming: &Incoming) -> bool {
    matches!(incoming, None | Some(Err(_)) | Some(Ok(Message::Close(_))))
}

fn size(incoming: &Incoming) -> usize {
    match incoming {
        Some(Ok(Message::Text(text))) => text.len(),
        Some(Ok(Message::Binary(bytes))) => bytes.len(),
        _ => 0,
    }
}

/// The next message: first those read while a write was under way.
async fn next(ws: &mut Ws, read: &mut VecDeque<Incoming>) -> Incoming {
    match read.pop_front() {
        Some(incoming) => incoming,
        None => ws.next().await,
    }
}

async fn connection(harness: Harness, stream: UnixStream, tls: TlsAcceptor, limits: Limits, proving: Counted, proven: Arc<AtomicUsize>, asks: Asks) {
    // Before the proof, so a revoke during it is heard too.
    let mut revoked = harness.revocations();
    let checked = tokio::time::timeout(limits.proof_within, async {
        let (stream, binding) = open(stream, &tls).await.ok()?;
        let mut ws = accept_async_with_config(stream, Some(config())).await.ok()?;
        let proof = prove(&harness, &mut ws, binding.as_ref()).await;
        Some((ws, proof))
    });
    let checked = checked.await;
    drop(proving);
    let (mut ws, slot, (key, back)) = match checked {
        Ok(Some((mut ws, proof))) => match proof.and_then(|key| Ok((key, Counted::take(&proven, limits.proven).ok_or(Error::Refused(format!("the harness has {} clients already", limits.proven)))?))) {
            Ok((key, slot)) => (ws, slot, key),
            Err(e) => {
                let _ = send(&mut ws, &Reply { error: Some(e.to_string()), ..Reply::default() }, &mut VecDeque::new()).await;
                let _ = ws.close(None).await;
                return;
            }
        },
        Ok(None) | Err(_) => return,
    };
    let _slot = slot;
    // Over TLS the client takes the connection only with the harness's own proof.
    let ok = back.map_or(json!(true), |back| json!({ "harness": encode(&back) }));
    // Messages read while a write was under way, handled in order before any more are read.
    let mut read = VecDeque::new();
    if send(&mut ws, &Reply { ok: Some(ok), ..Reply::default() }, &mut read).await.is_err() {
        return;
    }
    let (out, mut pushes) = mpsc::channel(PUSH_QUEUE);
    // Each client gets the shell as it is now: a changed rc file needs no restart. Opens wait for it.
    let setup = harness.setup().clone();
    let capturing = tokio::spawn(async move {
        if let Err(why) = setup.capture().await {
            eprintln!("harness: {why}");
        }
    });
    let mut client = Client { harness: harness.clone(), key, out, watches: JoinSet::new(), watching: HashMap::new(), ends_with_it: vec![], asks, answering: None, capturing: Some(capturing) };
    loop {
        // A revoke is heard before anything else, and during every write: nothing reaches this client after its
        // token's revoke has answered, even one that stopped reading.
        let reply = tokio::select! {
            biased;
            heard = revoked.recv() => match revoked_for(&harness, &key, heard) {
                true => break,
                false => continue,
            },
            message = next(&mut ws, &mut read) => match message {
                Some(Ok(Message::Text(text))) => client.call(text.as_str()).await,
                Some(Ok(Message::Binary(_))) => Reply { error: Some("a call is a JSON text message".into()), ..Reply::default() },
                Some(Err(tokio_tungstenite::tungstenite::Error::Capacity(_))) => {
                    let reason = format!("a message over the {MAX_MESSAGE}-byte limit");
                    let _ = tokio::time::timeout(CLOSE_WITHIN, ws.close(Some(CloseFrame { code: CloseCode::Size, reason: reason.into() }))).await;
                    return;
                }
                Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                Some(Ok(_)) => continue,
            },
            Some(push) = pushes.recv() => push,
            Some(_) = client.watches.join_next(), if !client.watches.is_empty() => continue,
        };
        let sending = send(&mut ws, &reply, &mut read);
        tokio::pin!(sending);
        let sent = loop {
            tokio::select! {
                // A revoke heard first, so a write that is ready by then does not go out after it.
                biased;
                heard = revoked.recv() => if revoked_for(&harness, &key, heard) {
                    break None;
                },
                sent = &mut sending => break Some(sent.is_ok()),
            }
        };
        // `run` waits for the answer to a shutdown before it ends the connections.
        client.answering = None;
        match sent {
            Some(true) => {}
            Some(false) => break,
            // A close would flush the write the revoke cut short, so the connection is dropped as it is.
            None => return,
        }
    }
    // Only a revoke ends the loop: it closes the connection with the reason, if the client will take it in time.
    let reason = "this connection's token was revoked";
    let _ = tokio::time::timeout(CLOSE_WITHIN, ws.close(Some(CloseFrame { code: CloseCode::Policy, reason: reason.into() }))).await;
}

/// Whether what the revocations said ends the connection that proved `key`.
fn revoked_for(harness: &Harness, key: &[u8; 32], heard: std::result::Result<[u8; 32], RecvError>) -> bool {
    match heard {
        Ok(gone) => gone == *key,
        Err(RecvError::Lagged(_)) => !harness.client_tokens().is_ok_and(|tokens| tokens.iter().any(|token| token.stored_key == *key)),
        Err(RecvError::Closed) => false,
    }
}

/// The client's answer to a fresh challenge, over the whole hello and the channel's `binding` when there is one, must
/// prove a stored token. Nothing else is read before it. The hello lives only in this call, so an answer is good for
/// this connection once. Gives the stored key it proved, and on a channel the harness's proof back.
async fn prove(harness: &Harness, ws: &mut Ws, binding: Option<&Binding>) -> Result<([u8; 32], Option<[u8; 32]>)> {
    let mut challenge = [0u8; 32];
    getrandom::fill(&mut challenge).expect("the operating system has a secure random source");
    let hello = serde_json::to_string(&Hello { protocol: PROTOCOL, build: crate::BUILD_ID.into(), challenge: encode(&challenge) })?;
    ws.send(Message::text(hello.clone())).await.map_err(|e| Error::Protocol(e.to_string()))?;
    let refused = || Error::Refused("the client did not prove a token".into());
    let Some(Ok(Message::Text(text))) = ws.next().await else { return Err(refused()) };
    if text.len() > BEFORE_PROOF_MAX {
        return Err(refused());
    }
    let proof: Proof = serde_json::from_str(text.as_str()).map_err(|_| refused())?;
    let answer = decode(&proof.proof).ok_or_else(refused)?;
    let keys: Vec<[u8; 32]> = harness.client_tokens()?.into_iter().map(|token| token.stored_key).collect();
    let key = verify_bound(&keys, hello.as_bytes(), binding, &answer).map(|at| keys[at]).ok_or_else(refused)?;
    Ok((key, binding.map(|binding| harness_proof(&key, binding, hello.as_bytes(), &answer))))
}

struct Client {
    harness: Harness,
    /// The stored key of the token this connection proved.
    key: [u8; 32],
    out: Sender<Reply>,
    /// Ends every watch when the connection ends.
    watches: JoinSet<()>,
    /// The session each watch is of: one at a time per session.
    watching: HashMap<String, AbortHandle>,
    /// Sessions this client opened as ending with it: closed when it is dropped, however the connection ends.
    ends_with_it: Vec<String>,
    asks: Asks,
    /// Held while the answer to this client's `shutdown` is on its way.
    answering: Option<tokio::sync::OwnedRwLockReadGuard<()>>,
    /// The capture of the shell for this client, until it has ended.
    capturing: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for Client {
    fn drop(&mut self) {
        for id in &self.ends_with_it {
            let _ = self.harness.client_left(id);
        }
    }
}

impl Client {
    /// Waits for this client's capture of the shell, once.
    async fn captured(&mut self) {
        if let Some(capturing) = self.capturing.take() {
            let _ = capturing.await;
        }
    }

    async fn call(&mut self, text: &str) -> Reply {
        let call: Call = match serde_json::from_str(text) {
            Ok(call) => call,
            Err(e) => {
                let id = serde_json::from_str::<Value>(text).ok().and_then(|value| value["id"].as_u64());
                return Reply { id, error: Some(format!("not a call: {e}")), ..Reply::default() };
            }
        };
        match self.dispatch(call.op).await {
            Ok(value) => Reply { id: Some(call.id), ok: Some(value), ..Reply::default() },
            Err(e) => Reply { id: Some(call.id), error: Some(e.to_string()), ..Reply::default() },
        }
    }

    async fn dispatch(&mut self, op: Op) -> Result<Value> {
        let harness = self.harness.clone();
        // A locked session that ends with its client, as Pip's turns are, takes its prompts, answers, watches and stop
        // from that client and no other: another client of the harness could otherwise answer its tool calls.
        let acts_on = match &op {
            Op::Send { session, .. }
            | Op::Cancel { session }
            | Op::Answer { session, .. }
            | Op::ToolResult { session, .. }
            | Op::Watch { session, .. }
            | Op::HandOver { session }
            | Op::Close { session } => Some(session),
            _ => None,
        };
        if let Some(session) = acts_on.filter(|session| !self.ends_with_it.contains(*session) && harness.bound_to_its_client(session)) {
            return Err(Error::Refused(format!("session {session} takes calls only from the connection that opened it")));
        }
        let done = |result: Result<()>| result.map(|()| Value::Null);
        match op {
            Op::Open { provider, cwd, repo, base, branch, locked, model, login, effort, permissions, ends_with_client, tools, result_schema, agent } => {
                self.captured().await;
                harness.check_open(&provider, login.as_deref(), effort.as_deref())?;
                harness.check_agent(&provider, locked, agent.as_deref())?;
                crate::tools::check_tools(&tools, result_schema.as_ref())?;
                let (cwd, made, notices) = match (cwd, repo) {
                    (Some(cwd), None) if base.is_none() && branch.is_none() => (cwd, None, vec![]),
                    (Some(_), None) => return Err(Error::Refused("base and branch go with repo".into())),
                    (None, Some(repo)) => {
                        let branch = branch.unwrap_or_else(|| format!("harness-{}", random_hex(4)));
                        check_work(&repo, base.as_deref(), &branch)?;
                        let made = harness.setup().prepare(&repo, base.as_deref(), &branch, |work| harness.names_worktree(work)).await?;
                        (made.worktree, Some((made.work, made.lock)), made.note.into_iter().collect())
                    }
                    _ => return Err(Error::Refused("give cwd or repo, and not both".into())),
                };
                let spec = Open { provider, cwd: cwd.clone(), locked, model, ends_with_client, login, effort, permissions, work: made.as_ref().map(|(work, _)| work.clone()), notices, tools, result_schema, agent, ..Open::default() };
                // A clone can take minutes, and the token may have been revoked meanwhile. The clone stays, as the
                // harness's own, for the next session; the worktree goes, and no session is made.
                let opened = match harness.client_tokens().map(|tokens| tokens.iter().any(|token| token.stored_key == self.key)) {
                    Ok(true) => harness.open_watched(spec),
                    Ok(false) => Err(Error::Refused("this connection's token was revoked".into())),
                    Err(e) => Err(e),
                };
                let (id, _, events) = match opened {
                    Ok(opened) => opened,
                    Err(e) => {
                        if let Some((work, lock)) = made {
                            harness.setup().discard(&work, &cwd, lock).await;
                        }
                        return Err(e);
                    }
                };
                drop(made);
                if ends_with_client {
                    self.ends_with_it.push(id.clone());
                }
                self.watch(id.clone(), (vec![], false, 0), Some(events), 0);
                Ok(json!({ "session": id }))
            }
            Op::RoleClone { from, name } => {
                self.captured().await;
                Ok(json!({ "cwd": harness.setup().clone_for_role(&from, &name).await? }))
            }
            Op::OpenLocked { provider, cwd, model, login, effort, tools, system, images, continues } => {
                self.captured().await;
                harness.check_open(&provider, login.as_deref(), effort.as_deref())?;
                crate::tools::check_tools(&tools, None)?;
                let brief = crate::driver::Brief { system, images };
                crate::session::check_brief(&brief, continues.as_deref())?;
                let cwd = match cwd {
                    Some(cwd) => cwd,
                    None => harness.setup().sandbox()?,
                };
                let spec = Open { provider, cwd, locked: true, model, ends_with_client: true, login, effort, tools, brief, continues, client_tools_only: true, ..Open::default() };
                let proven = harness.client_tokens().map(|tokens| tokens.iter().any(|token| token.stored_key == self.key))?;
                if !proven {
                    return Err(Error::Refused("this connection's token was revoked".into()));
                }
                let (id, _, events) = harness.open_watched(spec)?;
                self.ends_with_it.push(id.clone());
                self.watch(id.clone(), (vec![], false, 0), Some(events), 0);
                Ok(json!({ "session": id, "endpoint": harness.endpoint_of(&id)? }))
            }
            Op::Send { session, text, permissions } => {
                harness.set_permissions(&session, permissions)?;
                done(harness.send(&session, text))
            }
            Op::Cancel { session } => done(harness.cancel(&session)),
            Op::SetPermissions { session, permissions } => done(harness.set_permissions(&session, Some(permissions))),
            Op::Answer { session, request, decision, message } => done(harness.answer(&session, &request, decision, message)),
            Op::ToolResult { session, call, output, error } => done(harness.tool_result(&session, &call, output, error)),
            // It may resume the session, which waits for the shell as an open does.
            Op::AnswerQuestion { session, question, text, permissions } => {
                harness.set_permissions(&session, permissions)?;
                self.captured().await;
                done(harness.answer_question(&session, &question, text).await)
            }
            Op::Close { session } => done(harness.close(&session)),
            Op::HandOver { session } => done(harness.hand_over(&session)),
            // Watched in the same step, as an open is, so a locked session's client misses none of the new start.
            Op::Resume { session, carry_on, permissions } => {
                harness.set_permissions(&session, permissions)?;
                self.captured().await;
                let (feed, after) = harness.resume_watched(&session, carry_on, false)?;
                self.watch(session.clone(), (vec![], false, 0), Some(feed), after);
                Ok(json!({ "session": session }))
            }
            Op::TakeBack { session, permissions } => {
                harness.set_permissions(&session, permissions)?;
                self.captured().await;
                let (feed, after) = harness.resume_watched(&session, None, true)?;
                self.watch(session.clone(), (vec![], false, 0), Some(feed), after);
                Ok(json!({ "session": session }))
            }
            Op::CleanUp { session } => done(harness.clean_up(&session).await),
            Op::Sessions => Ok(serde_json::to_value(harness.sessions()?)?),
            Op::Workflow { run, answers } => harness.setup().workflow(&run, answers),
            Op::Capabilities { provider } => {
                let found = harness.providers().into_iter().find(|(name, _)| *name == provider);
                Ok(serde_json::to_value(found.ok_or_else(|| Error::Refused(format!("no driver for the provider {provider}")))?.1)?)
            }
            Op::Providers { logins, only_asked } => {
                if logins.len() > MAX_LOGINS_ASKED {
                    return Err(Error::Refused(format!("one call checks at most {MAX_LOGINS_ASKED} logins besides the usual ones")));
                }
                self.captured().await;
                let drivers: Vec<Value> = harness.providers().into_iter().map(|(name, capabilities)| json!({ "name": name, "capabilities": capabilities })).collect();
                let asked = if only_asked { logins } else { with_usual(logins) };
                let logins = check(harness.setup(), harness.setup().places(), &asked).await;
                Ok(json!({ "drivers": drivers, "logins": logins }))
            }
            Op::Events { session, after } => {
                let (events, more) = harness.events_page(&session, after, u64::MAX, PAGE_BYTES)?;
                Ok(json!({ "events": events, "more": more }))
            }
            Op::Watch { session, after } => {
                if self.watching.get(&session).is_some_and(|watch| !watch.is_finished()) {
                    return Err(Error::Refused(format!("this connection already watches session {session}")));
                }
                let (stored, more, upto, live) = harness.watch(&session, after)?;
                self.watch(session, (stored, more, upto), live, after);
                Ok(Value::Null)
            }
            Op::TokenNew { stored_key } => {
                let key = decode(&stored_key).ok_or_else(|| Error::Refused("a stored key is 64 hex digits".into()))?;
                done(harness.add_client_token(&key))
            }
            Op::TokenList => {
                let tokens = harness.client_tokens()?.into_iter();
                let listed = tokens.map(|token| json!({ "id": token.id, "created_ms": token.created_ms, "yours": token.stored_key == self.key }));
                Ok(Value::Array(listed.collect()))
            }
            Op::TokenRevoke { token } => done(harness.revoke_client_token(token)),
            Op::Shutdown { no_carry_on } => {
                // Taken before the ask, so `run` cannot end this connection before the answer is written.
                self.answering = self.asks.answering.clone().try_read_owned().ok();
                let (left, answer) = tokio::sync::oneshot::channel();
                self.asks.queue.send(ShutdownAsk { left, no_carry_on }).map_err(|_| Error::Refused("the harness is already shutting down".into()))?;
                Ok(json!({ "left": answer.await.unwrap_or_default() }))
            }
        }
    }

    /// `stored` is the first page of the backlog, whether more follow, and the last number it reaches.
    fn watch(&mut self, session: String, stored: (Vec<Event>, bool, u64), live: Option<Feed>, after: u64) {
        let task = forward(self.harness.clone(), session.clone(), stored, live, after, self.out.clone());
        self.watching.insert(session, self.watches.spawn(task));
    }
}

async fn push(out: &Sender<Reply>, session: &str, event: Event) -> bool {
    out.send(Reply { session: Some(session.to_owned()), event: Some(event), ..Reply::default() }).await.is_ok()
}

/// Pushes `stored`, the pages of the store that follow it while `more`, then each live event numbered past `after` and
/// not already pushed, until the session closes; then the end of the watch. The live events come on a channel that
/// drops none, so a client that falls behind misses nothing.
async fn forward(harness: Harness, session: String, stored: (Vec<Event>, bool, u64), mut live: Option<Feed>, after: u64, out: Sender<Reply>) {
    let mut last = after;
    // The store is read only up to where the feed begins: an event stored after that comes on the feed.
    let (page, more, upto) = stored;
    let mut lost = None;
    match pages(&harness, &session, page, more, upto, &mut last, &out).await {
        // A resumed session's earlier start closed too: the watch reads on while it runs.
        Some(Paged::Closed) if live.is_none() => return finish(&out, session).await,
        Some(Paged::Done | Paged::Closed) => {}
        Some(Paged::Short) => {
            lost = Some(format!("events were lost: the sweep deleted the stored events of session {session} after {last}, up to {upto}, before they were read"));
            live = None;
        }
        None => return,
    }
    loop {
        let event = match &mut live {
            None => break,
            Some(Feed::Locked { events, lost: behind, bytes }) => match events.recv().await {
                Some((event, size)) => {
                    bytes.fetch_sub(size, Ordering::Relaxed);
                    event
                }
                None => {
                    if behind.load(Ordering::Relaxed) {
                        let (count, size) = harness.locked_backlog();
                        lost = Some(format!("events were lost: this client fell more than {count} events or {size} bytes behind a locked session, whose events are not stored"));
                    }
                    break;
                }
            },
            Some(Feed::Stored(events)) => match events.recv().await {
                // Live events come one after another, and a lag is filled from the store: a gap now is one the store
                // could not fill.
                Ok(event) if event.seq > last + 1 => {
                    lost = Some(format!("events were lost: the store no longer holds the events of session {session} after {last}, before {}", event.seq));
                    break;
                }
                Ok(event) => event,
                // What it missed is in the store.
                Err(RecvError::Lagged(_)) => match pages(&harness, &session, vec![], true, u64::MAX, &mut last, &out).await {
                    Some(Paged::Done | Paged::Short) => continue,
                    Some(Paged::Closed) => break,
                    None => return,
                },
                Err(RecvError::Closed) => break,
            },
        };
        let closed = matches!(event.body, Body::Closed { .. });
        // An event numbered 0 was not stored, so it cannot have been pushed before.
        if event.seq == 0 || event.seq > last {
            last = last.max(event.seq);
            if !push(&out, &session, event).await {
                return;
            }
        }
        if closed {
            break;
        }
    }
    let _ = out.send(Reply { session: Some(session), end: true, error: lost, ..Reply::default() }).await;
}

enum Paged {
    /// The last event it pushed is a `closed`: a resumed session's earlier ones are read past.
    Closed,
    /// The store has no more up to `upto`.
    Done,
    /// The store has no more, short of `upto`: its rows went while they were read.
    Short,
}

/// Pushes `page`, then, while `more`, the store's next pages after `last` and up to `upto`. None when the client has
/// gone.
async fn pages(harness: &Harness, session: &str, mut page: Vec<Event>, mut more: bool, upto: u64, last: &mut u64, out: &Sender<Reply>) -> Option<Paged> {
    let mut closed = false;
    loop {
        for event in page {
            *last = event.seq;
            closed = matches!(event.body, Body::Closed { .. });
            if !push(out, session, event).await {
                return None;
            }
        }
        if !more {
            return Some(match () {
                _ if closed => Paged::Closed,
                _ if upto != u64::MAX && *last < upto => Paged::Short,
                _ => Paged::Done,
            });
        }
        (page, more) = harness.events_page(session, *last, upto, PAGE_BYTES).ok()?;
    }
}

async fn finish(out: &Sender<Reply>, session: String) {
    let _ = out.send(Reply { session: Some(session), end: true, ..Reply::default() }).await;
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::Body;

    fn text(seq: u64) -> Event {
        Event { seq, ms: 0, body: Body::Text { text: format!("t{seq}") }, cut: None }
    }

    #[tokio::test]
    async fn events_an_event_both_read_and_live_is_pushed_once_and_the_watch_ends_at_closed() {
        let tmp = tempfile::tempdir().unwrap();
        let harness = Harness::new(Store::open(&tmp.path().join("d")).unwrap(), vec![], Settings::default());
        let all: Vec<Event> = (1..=4).map(text).chain([Event { seq: 5, ms: 0, body: Body::Closed { by: crate::event::ClosedBy::Stop }, cut: None }]).collect();
        let (live, receiver) = mpsc::channel(64);
        let receiver = Feed::Locked { events: receiver, lost: Arc::new(std::sync::atomic::AtomicBool::new(false)), bytes: Arc::new(AtomicUsize::new(0)) };
        // The read got 1 to 3; the receiver has 2 onwards.
        for event in &all[1..] {
            live.try_send((event.clone(), 0)).unwrap();
        }
        let (out, mut pushes) = mpsc::channel(64);
        forward(harness, "s".into(), (all[..3].to_vec(), false, 3), Some(receiver), 0, out).await;
        let mut got = vec![];
        while let Ok(push) = pushes.try_recv() {
            got.push(push);
        }
        let events: Vec<Event> = got.iter().filter_map(|push| push.event.clone()).collect();
        assert_eq!(events, all, "each once, in order");
        assert!(got.last().unwrap().end, "then the end");
    }

    #[tokio::test]
    async fn events_a_lag_the_store_cannot_fill_ends_the_watch_as_lost() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(&tmp.path().join("d")).unwrap();
        // The session's rows are gone, as the sweep leaves them, so a lag cannot be filled from the store.
        store.create_session("s", "mock", false, Path::new("/"), None).unwrap();
        let harness = Harness::new(store, vec![], Settings::default());
        let (live, receiver) = tokio::sync::broadcast::channel(2);
        for event in (1..=4).map(text).chain([Event { seq: 5, ms: 0, body: Body::Closed { by: crate::event::ClosedBy::Stop }, cut: None }]) {
            live.send(event).unwrap();
        }
        let (out, mut pushes) = mpsc::channel(64);
        forward(harness, "s".into(), (vec![], false, 0), Some(Feed::Stored(receiver)), 0, out).await;
        let mut got = vec![];
        while let Ok(push) = pushes.try_recv() {
            got.push(push);
        }
        assert!(got.iter().all(|push| push.event.is_none()), "nothing after the gap was pushed: {got:?}");
        let end = got.last().unwrap();
        assert!(end.end && end.error.as_deref().is_some_and(|why| why.contains("events were lost")), "{end:?}");
    }

    #[tokio::test]
    async fn locked_a_catch_up_reads_the_store_only_up_to_where_the_live_events_begin() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(&tmp.path().join("d")).unwrap();
        store.create_session("s", "mock", true, Path::new("/"), None).unwrap();
        // Events 1 to 8 and `closed` are stored, withheld as a locked session's are. The watch began after 5, so 6 on
        // also came to its receiver, whole, while it read the store.
        let whole: Vec<Event> = (1..=8).map(text).chain([Event { seq: 9, ms: 0, body: Body::Closed { by: crate::event::ClosedBy::Stop }, cut: None }]).collect();
        for event in &whole {
            store.append("s", &event.body, 0).unwrap();
        }
        let harness = Harness::new(store, vec![], Settings::default());
        let stored = harness.events("s", 0).unwrap();
        let (live, receiver) = mpsc::channel(64);
        let receiver = Feed::Locked { events: receiver, lost: Arc::new(std::sync::atomic::AtomicBool::new(false)), bytes: Arc::new(AtomicUsize::new(0)) };
        for event in &whole[5..] {
            live.try_send((event.clone(), 0)).unwrap();
        }
        let (out, mut pushes) = mpsc::channel(64);
        // The first page held 1 and 2, more follow, and the store is read up to 5.
        forward(harness, "s".into(), (stored[..2].to_vec(), true, 5), Some(receiver), 0, out).await;
        let mut got = vec![];
        while let Ok(push) = pushes.try_recv() {
            got.extend(push.event);
        }
        let expected: Vec<Event> = stored[..5].iter().cloned().chain(whole[5..].iter().cloned()).collect();
        assert!(got == expected, "1 to 5 from the store, withheld; 6 on from the receiver, whole");
    }
}
