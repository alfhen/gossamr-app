mod common;

use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use common::*;
use futures_util::{SinkExt, StreamExt};
use harness::api::{DESCRIPTOR, Descriptor, Hello, Op, PROTOCOL, Proof, SOCKET};
use harness::auth::{Token, decode, encode};
use harness::client::{Client, Push};
use harness::driver::Driver;
use harness::error::Error;
use harness::event::{Body, ClosedBy, Decision, Event};
use harness::mock::Mock;
use harness::server::{Limits, Server};
use harness::session::Harness;
use serde_json::{Value, json};
use tokio::net::{UnixListener, UnixStream};
use tokio_tungstenite::tungstenite::Message;

/// How long a test waits for what must come. Only a failure waits this long; a big event's redaction under load can
/// take seconds.
const WAIT: Duration = Duration::from_secs(60);

/// Waits at a permission request, then plays a client tool call, a cancel and a second turn.
const SCRIPT: &str = r#"{"prompt": null}
{"say": "one"}
{"say": "two"}
{"permission": {"kind": "command", "tool": "Bash", "input": {"command": "ls"}}}
{"call": {"name": "read_ticket", "input": {"key": "T-1"}}}
{"end": "done"}
{"prompt": null}
"cancel"
{"end": "cancelled"}
{"prompt": null}"#;

struct Served {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    token: Token,
    mock: Mock,
    harness: Harness,
    task: tokio::task::JoinHandle<harness::error::Result<()>>,
}

impl Drop for Served {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn serve(script: &str) -> Served {
    serve_with(script, Limits::default())
}

fn serve_with(script: &str, limits: Limits) -> Served {
    serve_set(script, limits, settings(4))
}

fn serve_set(script: &str, limits: Limits, settings: harness::session::Settings) -> Served {
    let (tmp, dir) = data_dir();
    let (token, mock) = (Token::random(), common::mock(script));
    let drivers: Vec<(String, Arc<dyn Driver>)> = vec![("mock".into(), Arc::new(mock.clone()))];
    let first = token.clone();
    let server = Server::bind(&dir, move || Some(first), drivers, settings).unwrap().limits(limits);
    let harness = server.harness().clone();
    let task = tokio::spawn(server.run());
    Served { _tmp: tmp, dir, token, mock, harness, task }
}

async fn connect(served: &Served) -> Client {
    Client::connect(&served.dir, &served.token).await.unwrap()
}

async fn open(client: &mut Client) -> String {
    open_as(client, false, false).await
}

async fn open_as(client: &mut Client, locked: bool, ends_with_client: bool) -> String {
    let opened = client.call(Op::Open { provider: "mock".into(), cwd: Some("/nowhere".into()), repo: None, base: None, branch: None, locked, model: None, login: None, effort: None, permissions: Default::default(), ends_with_client, tools: tools(), result_schema: None, agent: None }).await.unwrap();
    opened["session"].as_str().unwrap().to_owned()
}

async fn next_event(client: &mut Client) -> Event {
    match tokio::time::timeout(WAIT, client.push()).await.expect("a push within the wait").unwrap() {
        Some(Push::Event { event, .. }) => event,
        other => panic!("expected an event, got {other:?}"),
    }
}

/// Events up to and including the first that `last` takes.
async fn events_until(client: &mut Client, last: impl Fn(&Body) -> bool) -> Vec<Event> {
    let mut seen = vec![];
    loop {
        let event = next_event(client).await;
        let done = last(&event.body);
        seen.push(event);
        if done {
            return seen;
        }
    }
}

/// A raw WebSocket on the harness's socket, before any proof, and the hello it was given.
async fn raw(served: &Served) -> (tokio_tungstenite::WebSocketStream<UnixStream>, String) {
    let stream = UnixStream::connect(served.dir.join(SOCKET)).await.unwrap();
    let (mut ws, _) = tokio_tungstenite::client_async("ws://harness/", stream).await.unwrap();
    let Some(Ok(Message::Text(hello_text))) = ws.next().await else { panic!("no hello") };
    let hello: Hello = serde_json::from_str(hello_text.as_str()).unwrap();
    assert!(decode(&hello.challenge).is_some(), "a challenge is 32 bytes in hex");
    (ws, hello_text.as_str().to_owned())
}

/// What the harness says after a first message, until it closes the connection.
async fn after_first(mut ws: tokio_tungstenite::WebSocketStream<UnixStream>, first: Value) -> Vec<Value> {
    // The harness may close the connection before a large message is all sent.
    let _ = ws.send(Message::text(first.to_string())).await;
    // A call sent after a refused proof must not be served either.
    let _ = ws.send(Message::text(json!({ "id": 2, "op": "sessions" }).to_string())).await;
    let mut said = vec![];
    while let Ok(Some(Ok(message))) = tokio::time::timeout(WAIT, ws.next()).await {
        match message {
            Message::Text(text) => said.push(serde_json::from_str(text.as_str()).unwrap()),
            Message::Close(_) => break,
            _ => {}
        }
    }
    said
}

fn refused(said: &[Value]) -> bool {
    said.len() == 1 && said[0]["error"].as_str().is_some_and(|error| error.contains("did not prove a token")) && said[0].get("id").is_none()
}

#[tokio::test]
async fn auth_no_token_a_wrong_token_and_a_sessions_tools_token_are_refused() {
    let served = serve(SCRIPT);
    let mut client = connect(&served).await;
    let id = open(&mut client).await;
    let Body::Started { provider_session, .. } = next_event(&mut client).await.body else { panic!("expected started") };
    let tools = Token::parse(&served.mock.tokens(&provider_session)[0]).expect("a tools token is 32 bytes in hex");

    let (ws, _) = raw(&served).await;
    let open_call = json!({ "id": 1, "op": "open", "provider": "mock", "cwd": "/nowhere" });
    assert!(refused(&after_first(ws, open_call).await), "a call with no proof");
    let (ws, _) = raw(&served).await;
    assert!(refused(&after_first(ws, json!({ "proof": "" })).await), "an empty proof");
    let (ws, hello) = raw(&served).await;
    let wrong = json!(Proof { proof: encode(&Token::random().answer(hello.as_bytes())) });
    assert!(refused(&after_first(ws, wrong).await), "a wrong token");
    let (ws, hello) = raw(&served).await;
    let of_tools = json!(Proof { proof: encode(&tools.answer(hello.as_bytes())) });
    assert!(refused(&after_first(ws, of_tools).await), "the session's tools token");
    let (ws, _) = raw(&served).await;
    let replayed = json!(Proof { proof: encode(&served.token.answer(hello.as_bytes())) });
    assert!(refused(&after_first(ws, replayed).await), "a right answer to another connection's hello");

    match Client::connect(&served.dir, &tools).await {
        Err(Error::Said(_)) => {}
        other => assert!(other.is_err(), "the client module is refused with the tools token too"),
    }
    let sessions = client.call(Op::Sessions).await.unwrap();
    assert_eq!(sessions.as_array().unwrap().len(), 1, "no refused client made a session");
    assert_eq!(sessions[0]["id"], id.as_str());
}

#[tokio::test]
async fn auth_token_new_without_a_valid_token_is_refused_and_adds_none() {
    let served = serve(SCRIPT);
    let (ws, _) = raw(&served).await;
    let new = Token::random();
    let call = json!({ "id": 1, "op": "token_new", "stored_key": encode(&new.stored_key()) });
    assert!(refused(&after_first(ws, call).await), "`token new` as the first message");
    let (ws, hello) = raw(&served).await;
    let wrong = json!(Proof { proof: encode(&Token::random().answer(hello.as_bytes())) });
    assert!(refused(&after_first(ws, wrong).await), "`token new` after a wrong proof");
    let keys: Vec<[u8; 32]> = served.harness.client_tokens().unwrap().into_iter().map(|token| token.stored_key).collect();
    assert_eq!(keys, [served.token.stored_key()], "only the first token");
    assert!(Client::connect(&served.dir, &new).await.is_err(), "the new token opens nothing");

    let mut client = connect(&served).await;
    client.call(Op::TokenNew { stored_key: encode(&new.stored_key()) }).await.unwrap();
    Client::connect(&served.dir, &new).await.expect("added with a valid token, the new one works");
}

#[tokio::test]
async fn auth_the_token_never_crosses_the_socket_a_fake_server_sees_only_the_answer() {
    let tmp = tempfile::tempdir().unwrap();
    let listener = UnixListener::bind(tmp.path().join(SOCKET)).unwrap();
    let hello = serde_json::to_string(&Hello { protocol: PROTOCOL, build: "fake".into(), challenge: encode(&Token::random().stored_key()) }).unwrap();
    let sent = hello.clone();
    let fake = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        ws.send(Message::text(sent)).await.unwrap();
        let mut seen = vec![];
        if let Some(Ok(Message::Text(text))) = ws.next().await {
            seen.push(text.as_str().to_owned());
        }
        ws.send(Message::text(json!({ "error": "refused" }).to_string())).await.unwrap();
        while let Some(Ok(message)) = ws.next().await {
            if let Message::Text(text) = message {
                seen.push(text.as_str().to_owned());
            }
        }
        seen
    });
    let token = Token::random();
    assert!(Client::connect(tmp.path(), &token).await.is_err(), "a server that refuses is refused");
    let seen = fake.await.unwrap();
    let answer = json!(Proof { proof: encode(&token.answer(hello.as_bytes())) }).to_string();
    assert!(seen == [answer], "the fake server got the challenge answer and nothing else");
    assert!(!seen.iter().any(|text| text.contains(&token.hex()) || text.contains(&encode(&token.stored_key()))), "no token or stored key");
}

#[tokio::test]
async fn events_a_client_that_reconnects_after_n_gets_exactly_what_it_missed() {
    let served = serve(SCRIPT);
    let mut first = connect(&served).await;
    let id = open(&mut first).await;
    first.call(Op::Send { permissions: None, session: id.clone(), text: "go".into() }).await.unwrap();
    let seen = events_until(&mut first, |body| matches!(body, Body::Text { .. })).await;
    let after = seen.last().unwrap().seq;
    drop(first);

    let mut second = connect(&served).await;
    second.call(Op::Watch { session: id.clone(), after }).await.unwrap();
    let request = events_until(&mut second, |body| matches!(body, Body::Permission { .. })).await;
    let Body::Permission { id: request_id, .. } = &request.last().unwrap().body else { unreachable!() };
    second.call(Op::Answer { session: id.clone(), request: request_id.clone(), decision: Decision::Allow, message: None }).await.unwrap();
    let call = events_until(&mut second, |body| matches!(body, Body::ClientToolCall { .. })).await;
    let Body::ClientToolCall { id: call_id, .. } = &call.last().unwrap().body else { unreachable!() };
    second.call(Op::ToolResult { session: id.clone(), call: call_id.clone(), output: json!("ticket"), error: false }).await.unwrap();
    let ended = events_until(&mut second, |body| matches!(body, Body::TurnEnded { .. })).await;
    second.call(Op::Close { session: id.clone() }).await.unwrap();
    let rest = events_until(&mut second, |body| matches!(*body, Body::Closed { .. })).await;
    assert_eq!(tokio::time::timeout(WAIT, second.push()).await.unwrap().unwrap(), Some(Push::End { session: id.clone() }));

    let got: Vec<Event> = [request, call, ended, rest].concat();
    let missed = served.harness.events(&id, after).unwrap();
    assert!(got == missed, "exactly the stored events after {after}, once each, in order");
    let seqs: Vec<u64> = got.iter().map(|event| event.seq).collect();
    assert_eq!(seqs, (after + 1..=after + got.len() as u64).collect::<Vec<_>>());
}

#[tokio::test]
async fn requests_each_request_of_the_api_works_against_the_mock() {
    let served = serve(SCRIPT);
    let mut client = connect(&served).await;
    let providers = client.call(Op::Providers { logins: vec![], only_asked: false }).await.unwrap();
    assert_eq!(providers["drivers"][0]["name"], "mock");
    assert_eq!(providers["drivers"].as_array().unwrap().len(), 1);
    let id = open(&mut client).await;
    let s = || id.clone();
    client.call(Op::Send { permissions: None, session: s(), text: "go".into() }).await.unwrap();
    let asked = events_until(&mut client, |body| matches!(body, Body::Permission { .. })).await;
    let Body::Permission { id: request, .. } = &asked.last().unwrap().body else { unreachable!() };
    let wrong = client.call(Op::Answer { session: s(), request: "p-never".into(), decision: Decision::Allow, message: None }).await;
    assert!(matches!(wrong, Err(Error::Said(_))), "an answer to no request is refused: {wrong:?}");
    client.call(Op::Answer { session: s(), request: request.clone(), decision: Decision::Allow, message: None }).await.unwrap();
    let called = events_until(&mut client, |body| matches!(body, Body::ClientToolCall { .. })).await;
    assert!(matches!(&called[0].body, Body::Answered { decision: Decision::Allow, .. }));
    let Body::ClientToolCall { id: call, .. } = &called.last().unwrap().body else { unreachable!() };
    client.call(Op::ToolResult { session: s(), call: call.clone(), output: json!({ "title": "T" }), error: false }).await.unwrap();
    let ended = events_until(&mut client, |body| matches!(body, Body::TurnEnded { .. })).await;
    assert!(matches!(&ended[0].body, Body::ToolResult { output, error: false, .. } if output["title"] == "T"));
    assert_eq!(served.mock.replies(&provider_session(&served, &id))[0].as_ref().unwrap().output["title"], "T", "the agent got the result");

    client.call(Op::Send { permissions: None, session: s(), text: "again".into() }).await.unwrap();
    events_until(&mut client, |body| *body == Body::TurnStarted).await;
    client.call(Op::Cancel { session: s() }).await.unwrap();
    events_until(&mut client, |body| matches!(body, Body::TurnEnded { .. })).await;
    client.call(Op::Close { session: s() }).await.unwrap();
    events_until(&mut client, |body| matches!(*body, Body::Closed { .. })).await;
    client.call(Op::CleanUp { session: s() }).await.unwrap();

    let page = client.call(Op::Events { session: s(), after: 0 }).await.unwrap();
    assert_eq!(page["more"], json!(false));
    let stored: Vec<Event> = serde_json::from_value(page["events"].clone()).unwrap();
    assert!(stored.iter().all(|event| matches!(event.body, Body::Withheld { .. })), "cleaned up, the payload is gone");
    let sessions = client.call(Op::Sessions).await.unwrap();
    assert_eq!((sessions[0]["id"].as_str(), &sessions[0]["cleaned"], &sessions[0]["running"]), (Some(id.as_str()), &json!(true), &json!(false)));
    assert!(matches!(client.call(Op::Watch { session: "nope".into(), after: 0 }).await, Err(Error::Said(_))), "no such session");
}

fn provider_session(served: &Served, id: &str) -> String {
    match &served.harness.events(id, 0).unwrap()[0].body {
        Body::Started { provider_session, .. } => provider_session.clone(),
        other => panic!("expected started, got {other:?}"),
    }
}

#[tokio::test]
async fn serve_the_socket_is_private_and_the_hello_and_descriptor_name_protocol_and_build() {
    let served = serve(SCRIPT);
    let mode = |path: PathBuf| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(served.dir.clone()), 0o700, "the data folder is the user's alone");
    assert!(std::fs::metadata(served.dir.join(SOCKET)).unwrap().file_type().is_socket());
    assert_eq!(mode(served.dir.join(SOCKET)), 0o600);
    assert_eq!(mode(served.dir.join(DESCRIPTOR)), 0o600);
    let descriptor: Descriptor = serde_json::from_slice(&std::fs::read(served.dir.join(DESCRIPTOR)).unwrap()).unwrap();
    assert_eq!(descriptor, Descriptor { protocol: PROTOCOL, build: harness::BUILD_ID.into(), pid: std::process::id() });
    let client = connect(&served).await;
    assert_eq!((client.hello.protocol, client.hello.build.as_str()), (PROTOCOL, harness::BUILD_ID));
    let (_, first) = raw(&served).await;
    let (_, second) = raw(&served).await;
    assert!(first != second, "each connection gets its own challenge");
}

#[tokio::test]
async fn serve_a_harness_with_no_token_and_none_handed_over_does_not_start() {
    let (_tmp, dir) = data_dir();
    let refused = Server::bind(&dir, || None, vec![], settings(4));
    assert!(matches!(refused, Err(Error::Refused(_))), "no first token");
    assert!(!dir.join(SOCKET).exists());
}

/// True when the harness closes `stream` within 5 s without saying anything.
async fn closed_by_the_harness(mut stream: UnixStream) -> bool {
    use tokio::io::AsyncReadExt;
    let mut buf = [0u8; 64];
    matches!(tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf)).await, Ok(Ok(0) | Err(_)))
}

#[tokio::test]
async fn serve_a_connection_that_never_does_the_handshake_is_closed_at_the_proof_limit() {
    let served = serve_with(SCRIPT, Limits { proof_within: Duration::from_millis(200), ..Limits::default() });
    let idle = UnixStream::connect(served.dir.join(SOCKET)).await.unwrap();
    assert!(closed_by_the_harness(idle).await, "the time limit covers the handshake too");
}

#[tokio::test]
async fn serve_a_connection_past_the_cap_of_those_proving_is_closed_at_once_and_proven_ones_go_on() {
    let served = serve_with(SCRIPT, Limits { proving: 2, ..Limits::default() });
    let mut client = connect(&served).await;
    let _kept = [UnixStream::connect(served.dir.join(SOCKET)).await.unwrap(), UnixStream::connect(served.dir.join(SOCKET)).await.unwrap()];
    let third = UnixStream::connect(served.dir.join(SOCKET)).await.unwrap();
    assert!(closed_by_the_harness(third).await, "a third connection still proving is one past the cap");
    client.call(Op::Sessions).await.expect("a proven client is not counted among those proving");
}

#[tokio::test]
async fn serve_a_client_past_the_cap_of_proven_ones_is_told_so() {
    let served = serve_with(SCRIPT, Limits { proven: 1, ..Limits::default() });
    let _first = connect(&served).await;
    match Client::connect(&served.dir, &served.token).await {
        Err(Error::Said(why)) => assert!(why.contains("1 clients already"), "{why}"),
        other => panic!("expected the cap, got {:?}", other.err()),
    }
}

#[tokio::test]
async fn serve_a_first_message_past_a_few_kb_is_refused_before_it_is_read() {
    let served = serve(SCRIPT);
    let (ws, hello) = raw(&served).await;
    let padded = json!({ "proof": encode(&served.token.answer(hello.as_bytes())), "padding": "x".repeat(8 * 1024) });
    let said = after_first(ws, padded).await;
    assert!(said.iter().all(|reply| reply.get("ok").is_none()), "not taken as a proof, though it holds the right answer: {said:?}");
}

#[tokio::test]
async fn locked_a_client_that_stops_reading_misses_no_event_and_gets_each_whole() {
    // Many long lines of a locked session: far more than the socket, the pushes queue and a 1024-event channel hold.
    let says = 3_000;
    let script: String = std::iter::once("{\"prompt\": null}".to_owned())
        .chain((0..says).map(|n| format!("{{\"say\": \"{n} {}\"}}", "x".repeat(400))))
        .chain(std::iter::once("{\"end\": \"done\"}".to_owned()))
        .collect::<Vec<_>>()
        .join("\n");
    let served = serve(&script);
    let mut slow = connect(&served).await;
    let id = open_as(&mut slow, true, false).await;
    let mut done = served.harness.subscribe(&id).unwrap();
    slow.call(Op::Send { permissions: None, session: id.clone(), text: "go".into() }).await.unwrap();
    // The client reads nothing until the session has closed.
    loop {
        match done.recv().await {
            Ok(event) if matches!(event.body, Body::Closed { .. }) => break,
            Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(e) => panic!("{e}"),
        }
    }
    let mut got = vec![];
    while let Some(Push::Event { event, .. }) = tokio::time::timeout(WAIT, slow.push()).await.unwrap().unwrap() {
        got.push(event);
    }
    let seqs: Vec<u64> = got.iter().map(|event| event.seq).collect();
    assert_eq!(seqs, (1..=got.len() as u64).collect::<Vec<_>>(), "every event once, in order");
    assert!(matches!(got.last().unwrap().body.withheld(), Body::Withheld { of, .. } if of == "closed"), "the last is `closed`");
    // A locked session's text is not in the store, so a client that fell behind gets it only if nothing was dropped.
    assert!(got.iter().all(|event| !matches!(event.body, Body::Withheld { .. })), "every event whole");
    assert_eq!(got.iter().filter(|event| matches!(event.body, Body::Text { .. })).count(), says);
}

#[tokio::test]
async fn events_a_watch_from_past_the_end_pushes_nothing_at_or_below_its_number() {
    let served = serve(SCRIPT);
    let mut client = connect(&served).await;
    let id = open(&mut client).await;
    client.call(Op::Send { permissions: None, session: id.clone(), text: "go".into() }).await.unwrap();
    events_until(&mut client, |body| matches!(body, Body::Permission { .. })).await;
    let mut watcher = connect(&served).await;
    watcher.call(Op::Watch { session: id.clone(), after: 1_000 }).await.unwrap();
    client.call(Op::Close { session: id.clone() }).await.unwrap();
    let pushed = tokio::time::timeout(WAIT, watcher.push()).await.unwrap().unwrap();
    assert_eq!(pushed, Some(Push::End { session: id }), "no event numbered 1000 or less, then the end");
}

#[tokio::test]
async fn events_one_connection_watches_a_session_once_at_a_time() {
    let served = serve(SCRIPT);
    let mut client = connect(&served).await;
    let id = open(&mut client).await;
    let again = client.call(Op::Watch { session: id.clone(), after: 0 }).await;
    assert!(matches!(again, Err(Error::Said(ref why)) if why.contains("already watches")), "{again:?}");
    client.call(Op::Close { session: id.clone() }).await.unwrap();
    while let Some(push) = tokio::time::timeout(WAIT, client.push()).await.unwrap().unwrap() {
        if push == (Push::End { session: id.clone() }) {
            break;
        }
    }
    let mut ended = false;
    for _ in 0..100 {
        // The ended watch's task finishes just after it pushes its end.
        match client.call(Op::Watch { session: id.clone(), after: 0 }).await {
            Ok(_) => {
                ended = true;
                break;
            }
            Err(_) => tokio::task::yield_now().await,
        }
    }
    assert!(ended, "once a watch has ended the session can be watched again");
}

#[tokio::test]
async fn events_for_an_unknown_session_is_an_error() {
    let served = serve(SCRIPT);
    let mut client = connect(&served).await;
    assert!(matches!(client.call(Op::Events { session: "nope".into(), after: 0 }).await, Err(Error::Said(_))));
}

#[tokio::test]
async fn locked_a_reconnecting_client_gets_kept_fields_and_not_the_text() {
    let served = serve(SCRIPT);
    let mut first = connect(&served).await;
    let id = open_as(&mut first, true, false).await;
    first.call(Op::Send { permissions: None, session: id.clone(), text: "a private prompt".into() }).await.unwrap();
    let live = events_until(&mut first, |body| matches!(body, Body::Permission { .. })).await;
    assert!(live.iter().any(|event| event.body == Body::Text { text: "two".into() }), "the connected client gets the text");
    drop(first);

    let mut second = connect(&served).await;
    second.call(Op::Watch { session: id.clone(), after: 0 }).await.unwrap();
    let mut read = vec![];
    for _ in 0..live.len() {
        read.push(next_event(&mut second).await);
    }
    assert_eq!(read.iter().map(|event| event.seq).collect::<Vec<_>>(), live.iter().map(|event| event.seq).collect::<Vec<_>>());
    for (stored, seen) in read.iter().zip(&live) {
        assert!(stored.body == seen.body.withheld(), "seq {}: only the kept fields come back", stored.seq);
    }
    let printed = serde_json::to_string(&read).unwrap();
    assert!(!printed.contains("a private prompt") && !printed.contains("\"two\""), "no text after a reconnect");
}

#[tokio::test]
async fn leave_a_session_that_ends_with_its_client_closes_when_it_leaves_and_is_not_resumed() {
    let served = serve(SCRIPT);
    let mut first = connect(&served).await;
    let ends = open_as(&mut first, false, true).await;
    let stays = open_as(&mut first, false, false).await;
    let mut watcher = connect(&served).await;
    watcher.call(Op::Watch { session: ends.clone(), after: 0 }).await.unwrap();
    next_event(&mut watcher).await;
    drop(first);
    events_until(&mut watcher, |body| matches!(*body, Body::Closed { .. })).await;
    assert!(matches!(served.harness.resume(&ends).await, Err(Error::EndedWithClient(_))), "never resumed");
    let sessions = watcher.call(Op::Sessions).await.unwrap();
    let row = |id: &str| sessions.as_array().unwrap().iter().find(|row| row["id"] == id).unwrap().clone();
    assert_eq!((&row(&ends)["ends_with_client"], &row(&ends)["running"]), (&json!(true), &json!(false)));
    assert_eq!(row(&stays)["running"], json!(true), "a session opened without the option goes on");
}

#[tokio::test]
async fn shutdown_stops_every_session_and_frees_the_data_folder() {
    let mut served = serve(SCRIPT);
    let mut client = connect(&served).await;
    let (idle, asking) = (open(&mut client).await, open(&mut client).await);
    client.call(Op::Send { permissions: None, session: asking.clone(), text: "go".into() }).await.unwrap();
    loop {
        match next_event(&mut client).await.body {
            Body::Permission { .. } => break,
            _ => continue,
        }
    }
    let shut = tokio::time::timeout(Duration::from_secs(10), client.call(Op::Shutdown { no_carry_on: None })).await;
    shut.expect("shutdown answers once every session has stopped").unwrap();
    let store = harness::store::Store::open(&served.dir).expect("the data folder is free once shutdown answers");
    for id in [&idle, &asking] {
        let last = store.events(id, 0).unwrap().pop().unwrap();
        assert!(matches!(last.body, Body::Closed { .. }), "{id} recorded its close");
    }
    drop(store);
    assert!(matches!(served.harness.open(harness::session::Open { provider: "mock".into(), ..Default::default() }).await, Err(Error::ShutDown)));
    tokio::time::timeout(Duration::from_secs(10), &mut served.task).await.expect("serve ends").unwrap().unwrap();
    assert!(!served.dir.join(SOCKET).exists() && !served.dir.join(DESCRIPTOR).exists());
}

/// Asks a question, then thanks for the answer in the next turn.
const QUESTION: &str = r#"{"prompt": null}
{"question": "which one?"}
{"end": "done"}
{"prompt": null}
{"say": "thanks"}
{"end": "done"}
{"prompt": null}"#;

#[tokio::test]
async fn requests_a_question_is_answered_as_the_next_prompt_and_hand_over_keeps_the_provider_id() {
    let served = serve(QUESTION);
    let mut client = connect(&served).await;
    let id = open(&mut client).await;
    client.call(Op::Send { permissions: None, session: id.clone(), text: "go".into() }).await.unwrap();
    let asked = events_until(&mut client, |body| matches!(body, Body::Question { .. })).await;
    let Body::Question { id: question, .. } = &asked.last().unwrap().body else { unreachable!() };
    client.call(Op::AnswerQuestion { permissions: None, session: id.clone(), question: question.clone(), text: "this one".into() }).await.unwrap();
    let again = client.call(Op::AnswerQuestion { permissions: None, session: id.clone(), question: question.clone(), text: "twice".into() }).await;
    assert!(matches!(again, Err(Error::Said(_))), "a question is answered once: {again:?}");
    let answered = events_until(&mut client, |body| *body == Body::Text { text: "thanks".into() }).await;
    assert!(answered.iter().any(|event| event.body == Body::Prompted { text: "this one".into() }), "the answer went as the next prompt");
    events_until(&mut client, |body| matches!(body, Body::TurnEnded { .. })).await;

    client.call(Op::HandOver { session: id.clone() }).await.unwrap();
    let rest = events_until(&mut client, |body| matches!(*body, Body::Closed { .. })).await;
    assert_eq!(rest.iter().map(|event| event.body.type_name()).collect::<Vec<_>>(), ["handed_over", "closed"]);
    let provider = provider_session(&served, &id);
    assert!(matches!(served.harness.resume(&id).await, Err(Error::HandedOver(_))), "not resumed while Terminal may hold it");
    let mut resumed = served.harness.take_back(&id).await.expect("taken back, it resumes from the kept id");
    assert_eq!(resumed.recv().await.unwrap().body, Body::Started { provider_session: provider, resumed: true });
}

#[tokio::test]
async fn serve_the_descriptor_follows_no_link_and_is_made_private() {
    let (_tmp, dir) = data_dir();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let elsewhere = dir.parent().unwrap().join("elsewhere");
    std::fs::write(&elsewhere, "untouched").unwrap();
    std::os::unix::fs::symlink(&elsewhere, dir.join(DESCRIPTOR)).unwrap();
    let first = Token::random();
    let server = Server::bind(&dir, move || Some(first), vec![], settings(4)).unwrap();
    assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), "untouched", "the link was not followed");
    let meta = std::fs::symlink_metadata(dir.join(DESCRIPTOR)).unwrap();
    assert!(meta.is_file() && meta.permissions().mode() & 0o777 == 0o600, "a private file in its place");
    drop(server);

    std::fs::set_permissions(dir.join(DESCRIPTOR), std::fs::Permissions::from_mode(0o644)).unwrap();
    std::fs::remove_file(dir.join(SOCKET)).unwrap();
    let _server = Server::bind(&dir, || None, vec![], settings(4)).unwrap();
    assert_eq!(std::fs::metadata(dir.join(DESCRIPTOR)).unwrap().permissions().mode() & 0o777, 0o600, "an old file is replaced");
}

#[tokio::test]
async fn serve_a_socket_path_the_platform_cannot_take_says_its_length_and_the_limit() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("d".repeat(120));
    let Err(e) = Server::bind(&dir, || Some(Token::random()), vec![], settings(4)) else { panic!("a path that long was taken") };
    let said = e.to_string();
    let len = dir.join(SOCKET).as_os_str().len();
    assert!(said.contains(&len.to_string()) && said.contains(&(harness::api::SOCKET_PATH_MAX - 1).to_string()), "{said}");
    assert!(!dir.exists(), "nothing was made");
    assert!(matches!(Client::connect(&dir, &Token::random()).await, Err(Error::SocketPathTooLong { .. })), "the client says so too");
}

#[tokio::test]
async fn tokens_a_list_shows_ids_and_times_marks_yours_and_holds_no_key() {
    let served = serve(SCRIPT);
    let mut client = connect(&served).await;
    let other = Token::random();
    client.call(Op::TokenNew { stored_key: encode(&other.stored_key()) }).await.unwrap();
    let listed = client.call(Op::TokenList).await.unwrap();
    let rows = listed.as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows.iter().map(|row| row["yours"].clone()).collect::<Vec<_>>(), [json!(true), json!(false)]);
    for row in rows {
        let mut fields: Vec<&String> = row.as_object().unwrap().keys().collect();
        fields.sort();
        assert_eq!(fields, ["created_ms", "id", "yours"], "only these, never a key");
    }
    let printed = listed.to_string();
    for key in [served.token.stored_key(), other.stored_key()] {
        assert!(!printed.contains(&encode(&key)), "no stored key in the list");
    }
}

#[tokio::test]
async fn tokens_a_revoked_token_is_refused_and_its_open_connection_ends_at_its_next_call() {
    let served = serve(SCRIPT);
    let mut first = connect(&served).await;
    let other = Token::random();
    first.call(Op::TokenNew { stored_key: encode(&other.stored_key()) }).await.unwrap();
    let mut second = Client::connect(&served.dir, &other).await.unwrap();
    let listed = first.call(Op::TokenList).await.unwrap();
    let id = listed.as_array().unwrap().iter().find(|row| row["yours"] == json!(false)).unwrap()["id"].as_i64().unwrap();
    first.call(Op::TokenRevoke { token: id }).await.unwrap();
    assert!(second.call(Op::Sessions).await.is_err(), "the open connection of a revoked token ends");
    assert!(Client::connect(&served.dir, &other).await.is_err(), "and the token opens nothing again");
    let own = listed.as_array().unwrap().iter().find(|row| row["yours"] == json!(true)).unwrap()["id"].as_i64().unwrap();
    assert!(matches!(first.call(Op::TokenRevoke { token: own }).await, Err(Error::Said(_))), "the last token stays");
    first.call(Op::Sessions).await.expect("the first token still works");
}

/// A session that says a text of `len` bytes, then "after".
fn big_say(len: usize) -> String {
    format!("{{\"prompt\": null}}\n{{\"say\": \"{}\"}}\n{{\"say\": \"after\"}}\n{{\"end\": \"done\"}}", "y".repeat(len))
}

#[tokio::test]
async fn limits_an_event_over_the_cap_is_cut_stored_and_sent_cut_and_readers_go_on_past_it() {
    // Just over the cap shows the cut; a larger event would only time the redaction of a debug build (#458 item 6).
    let len = 2 << 20;
    for locked in [false, true] {
        let served = serve(&big_say(len));
        let mut client = connect(&served).await;
        let id = open_as(&mut client, locked, false).await;
        client.call(Op::Send { permissions: None, session: id.clone(), text: "go".into() }).await.unwrap();
        let seen = events_until(&mut client, |body| *body == Body::Text { text: "after".into() }).await;
        let big = seen.iter().find(|event| matches!(&event.body, Body::Text { text } if text.starts_with('y'))).expect("the big text came, cut");
        let Body::Text { text } = &big.body else { unreachable!() };
        assert!(text.len() <= harness::event::EVENT_MAX, "locked {locked}: cut to the cap");
        assert_eq!(big.cut, Some((len - text.len()) as u64), "locked {locked}: it says how much was cut");
        let stored = served.harness.events(&id, big.seq - 1).unwrap();
        assert_eq!(stored[0].cut, big.cut, "locked {locked}: the cut is kept in the store");
        assert_eq!(matches!(stored[0].body, Body::Withheld { .. }), locked, "a locked session's text is still withheld");
        let mut read = vec![];
        client.events(&id, 0, |event| read.push(event)).await.unwrap();
        assert!(read.iter().any(|event| event.seq > big.seq), "locked {locked}: a reader goes on past it");
    }
}

#[tokio::test]
async fn limits_events_come_in_pages_and_the_client_reads_them_all() {
    // About 12 MiB stored: more than a page and more than a message.
    let says = 40;
    let script: String = std::iter::once("{\"prompt\": null}".to_owned())
        .chain((0..says).map(|n| format!("{{\"say\": \"{n} {}\"}}", "z".repeat(300_000))))
        .chain(std::iter::once("{\"end\": \"done\"}".to_owned()))
        .collect::<Vec<_>>()
        .join("\n");
    let served = serve(&script);
    let mut client = connect(&served).await;
    let id = open(&mut client).await;
    client.call(Op::Send { permissions: None, session: id.clone(), text: "go".into() }).await.unwrap();
    events_until(&mut client, |body| matches!(body, Body::TurnEnded { .. })).await;
    let first = client.call(Op::Events { session: id.clone(), after: 0 }).await.unwrap();
    assert_eq!(first["more"], json!(true), "the first page is not all");
    assert!(first.to_string().len() <= harness::api::PAGE_BYTES + harness::event::EVENT_MAX, "a page holds about a page");
    let mut read = vec![];
    client.events(&id, 0, |event| read.push(event)).await.unwrap();
    assert!(read == served.harness.events(&id, 0).unwrap(), "every page, each event once, in order");
    assert_eq!(read.iter().filter(|event| matches!(event.body, Body::Text { .. })).count(), says);

    // A watch from the start reads the same backlog page by page, then ends at `closed`. The script has ended.
    events_until(&mut client, |body| matches!(*body, Body::Closed { .. })).await;
    let mut watcher = connect(&served).await;
    watcher.call(Op::Watch { session: id.clone(), after: 0 }).await.unwrap();
    let mut watched = vec![];
    while let Some(Push::Event { event, .. }) = tokio::time::timeout(WAIT, watcher.push()).await.unwrap().unwrap() {
        watched.push(event);
    }
    assert!(watched == served.harness.events(&id, 0).unwrap(), "a watch pages through the store too");
}

#[tokio::test]
async fn limits_a_page_of_many_small_events_fits_in_a_message() {
    let served = serve(SCRIPT);
    let mut client = connect(&served).await;
    let id = open(&mut client).await;
    client.call(Op::Close { session: id.clone() }).await.unwrap();
    events_until(&mut client, |body| matches!(*body, Body::Closed { .. })).await;
    // Small events whose payload fits a page several times over as stored, but not once as sent.
    let small = 240_000;
    let raw = rusqlite::Connection::open(served.dir.join("harness.sqlite")).unwrap();
    raw.execute(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?2)
         INSERT INTO events (session, seq, ms, type, payload, withheld) SELECT ?1, 1000 + i, 0, 'waiting', '{\"type\":\"waiting\"}', 0 FROM n",
        rusqlite::params![id, small],
    )
    .unwrap();
    let mut read = 0;
    client.events(&id, 999, |_| read += 1).await.expect("every page fits in a message");
    assert_eq!(read, small);
}

#[tokio::test]
async fn limits_a_call_over_the_limit_is_refused_and_the_connection_goes_on() {
    let served = serve(SCRIPT);
    let mut client = connect(&served).await;
    let id = open(&mut client).await;
    let big = json!("w".repeat(harness::api::MAX_MESSAGE));
    match client.call(Op::ToolResult { session: id.clone(), call: "c1".into(), output: big, error: false }).await {
        Err(e @ Error::TooLarge { .. }) => assert!(e.to_string().contains(&harness::api::MAX_MESSAGE.to_string()), "it names the limit: {e}"),
        other => panic!("expected the limit, got {other:?}"),
    }
    client.call(Op::Sessions).await.expect("the connection goes on");
}

#[tokio::test]
async fn serve_a_call_sent_with_the_proof_is_answered() {
    let served = serve(SCRIPT);
    let (mut ws, hello) = raw(&served).await;
    let proof = json!(Proof { proof: encode(&served.token.answer(hello.as_bytes())) });
    // Both in one flush, before the answer to the proof.
    ws.feed(Message::text(proof.to_string())).await.unwrap();
    ws.feed(Message::text(json!({ "id": 1, "op": "sessions" }).to_string())).await.unwrap();
    ws.flush().await.unwrap();
    let mut said = vec![];
    while said.len() < 2 {
        let Some(Ok(Message::Text(text))) = tokio::time::timeout(WAIT, ws.next()).await.unwrap() else { panic!("closed") };
        said.push(serde_json::from_str::<Value>(text.as_str()).unwrap());
    }
    assert_eq!((&said[0]["ok"], &said[1]["id"], &said[1]["ok"]), (&json!(true), &json!(1), &json!([])));
}

#[tokio::test]
async fn serve_a_binary_frame_after_the_proof_gets_an_error() {
    let served = serve(SCRIPT);
    let (mut ws, hello) = raw(&served).await;
    ws.send(Message::text(json!(Proof { proof: encode(&served.token.answer(hello.as_bytes())) }).to_string())).await.unwrap();
    ws.next().await;
    ws.send(Message::binary(b"{\"id\":1,\"op\":\"sessions\"}".to_vec())).await.unwrap();
    let Some(Ok(Message::Text(text))) = tokio::time::timeout(WAIT, ws.next()).await.unwrap() else { panic!("no answer") };
    let said: Value = serde_json::from_str(text.as_str()).unwrap();
    assert!(said["error"].as_str().is_some_and(|error| error.contains("text")), "{said}");
}

#[tokio::test]
async fn auth_a_client_gives_up_on_a_harness_that_never_says_hello() {
    let tmp = tempfile::tempdir().unwrap();
    let listener = UnixListener::bind(tmp.path().join(SOCKET)).unwrap();
    let _silent = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let _ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        std::future::pending::<()>().await;
    });
    let gave_up = tokio::time::timeout(WAIT, Client::connect_within(tmp.path(), &Token::random(), Duration::from_millis(200))).await;
    assert!(matches!(gave_up, Ok(Err(Error::Protocol(ref why))) if why.contains("did not answer")), "{:?}", gave_up.map(|r| r.err()));
}

/// A permission request whose input is over the event cap, then one whose tool name is.
fn big_permissions() -> String {
    let big = "q".repeat(2 << 20);
    format!(
        "{{\"prompt\": null}}\n{{\"permission\": {{\"kind\": \"command\", \"tool\": \"Bash\", \"input\": {{\"command\": \"{big}\"}}}}}}\n{{\"permission\": {{\"kind\": \"tool\", \"tool\": \"{big}\"}}}}\n{{\"end\": \"done\"}}\n{{\"prompt\": null}}"
    )
}

#[tokio::test]
async fn limits_a_cut_permission_request_can_only_be_denied_and_one_too_large_to_show_is_denied_at_once() {
    let served = serve(&big_permissions());
    let mut client = connect(&served).await;
    let id = open(&mut client).await;
    client.call(Op::Send { permissions: None, session: id.clone(), text: "go".into() }).await.unwrap();
    let asked = events_until(&mut client, |body| matches!(body, Body::Permission { .. })).await;
    let event = asked.last().unwrap();
    assert!(event.cut.is_some(), "its input was cut");
    let Body::Permission { id: request, .. } = &event.body else { unreachable!() };
    let allow = client.call(Op::Answer { session: id.clone(), request: request.clone(), decision: Decision::Allow, message: None }).await;
    assert!(matches!(allow, Err(Error::Said(ref why)) if why.contains("only be denied")), "{allow:?}");
    client.call(Op::Answer { session: id.clone(), request: request.clone(), decision: Decision::Deny, message: None }).await.unwrap();

    // The second request's kept fields alone are over the cap: no one could answer it, so it is denied at once.
    let rest = events_until(&mut client, |body| matches!(body, Body::TurnEnded { .. })).await;
    let kinds: Vec<String> = rest.iter().map(|event| event.body.type_name()).collect();
    assert_eq!(kinds, ["answered", "withheld", "answered", "turn_ended"], "{kinds:?}");
    assert!(matches!(&rest[1].body, Body::Withheld { of, .. } if of == "permission") && rest[1].cut.is_some());
    assert!(matches!(&rest[2].body, Body::Answered { decision: Decision::Deny, message: Some(why), .. } if why.contains("too large")));
    let started = provider_session(&served, &id);
    let denied = served.mock.received(&started).iter().filter(|command| matches!(command, harness::driver::Command::Answer { decision: Decision::Deny, .. })).count();
    assert_eq!(denied, 2, "the agent heard both denials");
}

#[tokio::test]
async fn serve_a_client_turned_away_because_too_many_are_proving_is_told_why() {
    let served = serve_with(SCRIPT, Limits { proving: 1, ..Limits::default() });
    let _held = UnixStream::connect(served.dir.join(SOCKET)).await.unwrap();
    match Client::connect(&served.dir, &served.token).await {
        Err(Error::Said(why)) => assert!(why.contains("still proving"), "{why}"),
        other => panic!("expected a refusal that says why, got {:?}", other.err()),
    }
}

#[tokio::test]
async fn serve_a_client_dropped_or_turned_away_before_its_proof_may_connect_again_and_one_refused_may_not() {
    let served = serve_with(SCRIPT, Limits { proving: 1, ..Limits::default() });
    // One proving and one being told why fill both caps: the next is dropped without a word.
    let held = UnixStream::connect(served.dir.join(SOCKET)).await.unwrap();
    let told = UnixStream::connect(served.dir.join(SOCKET)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let dropped = Client::connect(&served.dir, &served.token).await.err().unwrap();
    assert!(harness::client::worth_retrying(&dropped), "{dropped:?}");
    drop(told);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let turned = Client::connect(&served.dir, &served.token).await.err().unwrap();
    assert!(matches!(turned, Error::Said(_)) && harness::client::worth_retrying(&turned), "{turned:?}");
    drop(held);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let refused = Client::connect(&served.dir, &Token::random()).await.err().unwrap();
    assert!(!harness::client::worth_retrying(&refused), "{refused:?}");
    let mut client = Client::connect(&served.dir, &served.token).await.expect("a client once the caps are free");
    let failed = client.call(Op::Close { session: "none".into() }).await.expect_err("no such session");
    assert!(!harness::client::worth_retrying(&failed), "a call that went is never one to repeat: {failed:?}");
}

#[tokio::test]
async fn limits_a_message_over_the_limit_from_another_client_closes_its_connection_with_1009() {
    let served = serve(SCRIPT);
    let (mut ws, hello) = raw(&served).await;
    ws.send(Message::text(json!(Proof { proof: encode(&served.token.answer(hello.as_bytes())) }).to_string())).await.unwrap();
    ws.next().await;
    let big = json!({ "id": 1, "op": "send", "session": "s", "text": "v".repeat(harness::api::MAX_MESSAGE) });
    let _ = ws.send(Message::text(big.to_string())).await;
    let mut code = None;
    while let Ok(Some(Ok(message))) = tokio::time::timeout(Duration::from_secs(60), ws.next()).await {
        if let Message::Close(frame) = message {
            code = frame.map(|frame| u16::from(frame.code));
            break;
        }
    }
    assert_eq!(code, Some(1009), "closed as too big");
}

/// Says one line per prompt, then waits for the next.
const ONE_A_PROMPT: &str = r#"{"prompt": null}
{"say": "one"}
{"end": "done"}
{"prompt": null}
{"say": "two"}
{"end": "done"}
{"prompt": null}"#;

#[tokio::test]
async fn tokens_a_watching_connection_of_a_revoked_token_gets_nothing_after_the_revoke_answers() {
    let served = serve(ONE_A_PROMPT);
    let mut first = connect(&served).await;
    let other = Token::random();
    first.call(Op::TokenNew { stored_key: encode(&other.stored_key()) }).await.unwrap();
    let id = open_as(&mut first, true, false).await;
    first.call(Op::Send { permissions: None, session: id.clone(), text: "go".into() }).await.unwrap();
    events_until(&mut first, |body| matches!(body, Body::TurnEnded { .. })).await;
    let mut watcher = Client::connect(&served.dir, &other).await.unwrap();
    watcher.call(Op::Watch { session: id.clone(), after: 0 }).await.unwrap();
    let seen = served.harness.events(&id, 0).unwrap().len();
    for _ in 0..seen {
        next_event(&mut watcher).await;
    }
    let listed = first.call(Op::TokenList).await.unwrap();
    let other_id = listed.as_array().unwrap().iter().find(|row| row["yours"] == json!(false)).unwrap()["id"].as_i64().unwrap();
    first.call(Op::TokenRevoke { token: other_id }).await.unwrap();
    // A locked session's text, made after the revoke has answered.
    first.call(Op::Send { permissions: None, session: id.clone(), text: "again".into() }).await.unwrap();
    events_until(&mut first, |body| matches!(body, Body::TurnEnded { .. })).await;
    match tokio::time::timeout(Duration::from_secs(60), watcher.push()).await.unwrap() {
        Ok(None) | Err(_) => {}
        Ok(Some(push)) => panic!("the revoked connection got {push:?}"),
    }
}

#[tokio::test]
async fn locked_a_client_past_the_backlog_is_told_events_were_lost() {
    let says = 3_000;
    let script: String = std::iter::once("{\"prompt\": null}".to_owned())
        .chain((0..says).map(|n| format!("{{\"say\": \"{n} {}\"}}", "x".repeat(400))))
        .chain(std::iter::once("{\"end\": \"done\"}".to_owned()))
        .collect::<Vec<_>>()
        .join("\n");
    let settings = harness::session::Settings { locked_backlog: 100, ..settings(4) };
    let served = serve_set(&script, Limits::default(), settings);
    let mut slow = connect(&served).await;
    let id = open_as(&mut slow, true, false).await;
    let mut done = served.harness.subscribe(&id).unwrap();
    slow.call(Op::Send { permissions: None, session: id.clone(), text: "go".into() }).await.unwrap();
    // The client reads nothing until the session has closed.
    loop {
        match done.recv().await {
            Ok(event) if matches!(event.body, Body::Closed { .. }) => break,
            Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(e) => panic!("{e}"),
        }
    }
    let mut got = vec![];
    let end = loop {
        match tokio::time::timeout(Duration::from_secs(60), slow.push()).await.unwrap().unwrap() {
            Some(Push::Event { event, .. }) => got.push(event),
            other => break other,
        }
    };
    assert!(matches!(&end, Some(Push::Lost { reason, .. }) if reason.contains("events were lost") && reason.contains("100")), "{end:?}");
    let seqs: Vec<u64> = got.iter().map(|event| event.seq).collect();
    assert_eq!(seqs, (1..=got.len() as u64).collect::<Vec<_>>(), "what came, came in order and whole");
    assert!(got.len() < says, "not all of it");
}

#[tokio::test]
async fn events_an_unlocked_client_that_stops_reading_reads_what_it_missed_from_the_store() {
    let says = 3_000;
    let script: String = std::iter::once("{\"prompt\": null}".to_owned())
        .chain((0..says).map(|n| format!("{{\"say\": \"{n} {}\"}}", "x".repeat(400))))
        .chain(std::iter::once("{\"end\": \"done\"}".to_owned()))
        .collect::<Vec<_>>()
        .join("\n");
    let settings = harness::session::Settings { locked_backlog: 100, ..settings(4) };
    let served = serve_set(&script, Limits::default(), settings);
    let mut slow = connect(&served).await;
    let id = open(&mut slow).await;
    let mut done = served.harness.subscribe(&id).unwrap();
    slow.call(Op::Send { permissions: None, session: id.clone(), text: "go".into() }).await.unwrap();
    loop {
        match done.recv().await {
            Ok(event) if matches!(event.body, Body::Closed { .. }) => break,
            Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(e) => panic!("{e}"),
        }
    }
    let mut got = vec![];
    while let Some(Push::Event { event, .. }) = tokio::time::timeout(Duration::from_secs(60), slow.push()).await.unwrap().unwrap() {
        got.push(event);
    }
    assert!(got == served.harness.events(&id, 0).unwrap(), "every event once, in order, whole: the store has them");
}

#[tokio::test]
async fn serve_aborting_the_server_stops_its_sweeper_and_frees_the_data_folder() {
    let (_tmp, dir) = data_dir();
    let first = Token::random();
    let server = Server::bind(&dir, move || Some(first), vec![], settings(4)).unwrap();
    let task = tokio::spawn(server.run());
    tokio::task::yield_now().await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    let mut opened = harness::store::Store::open(&dir);
    for _ in 0..1000 {
        if opened.is_ok() {
            break;
        }
        // The sweeper's task ends on the runtime's next turn.
        tokio::task::yield_now().await;
        opened = harness::store::Store::open(&dir);
    }
    assert!(opened.is_ok(), "nothing holds the harness, so the folder is free");
}

/// A locked session that says `says` long lines in one turn.
fn many_lines(says: usize) -> String {
    std::iter::once("{\"prompt\": null}".to_owned())
        .chain((0..says).map(|n| format!("{{\"say\": \"{n} {}\"}}", "x".repeat(400))))
        .chain(std::iter::once("{\"end\": \"done\"}".to_owned()))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Waits until the session has closed, reading nothing from the client. It subscribes now, so a session that closes
/// before the wait is polled is still seen to close.
fn until_closed(served: &Served, id: &str) -> impl std::future::Future<Output = ()> + use<> {
    let mut done = served.harness.subscribe(id).unwrap();
    async move {
        loop {
            match done.recv().await {
                Ok(event) if matches!(event.body, Body::Closed { .. }) => return,
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(e) => panic!("{e}"),
            }
        }
    }
}

#[tokio::test]
async fn locked_a_client_past_the_backlogs_bytes_is_told_events_were_lost() {
    let settings = harness::session::Settings { locked_backlog_bytes: 50_000, ..settings(4) };
    let served = serve_set(&many_lines(3_000), Limits::default(), settings);
    let mut slow = connect(&served).await;
    let id = open_as(&mut slow, true, false).await;
    let closing = until_closed(&served, &id);
    slow.call(Op::Send { permissions: None, session: id.clone(), text: "go".into() }).await.unwrap();
    closing.await;
    let end = loop {
        match tokio::time::timeout(Duration::from_secs(60), slow.push()).await.unwrap().unwrap() {
            Some(Push::Event { .. }) => continue,
            other => break other,
        }
    };
    assert!(matches!(&end, Some(Push::Lost { reason, .. }) if reason.contains("50000 bytes")), "{end:?}");
}

#[tokio::test]
async fn tokens_a_revoke_ends_a_connection_whose_client_stopped_reading() {
    let served = serve_set(&many_lines(3_000), Limits { proven: 2, ..Limits::default() }, settings(4));
    let mut admin = connect(&served).await;
    let other = Token::random();
    admin.call(Op::TokenNew { stored_key: encode(&other.stored_key()) }).await.unwrap();
    let id = open(&mut admin).await;
    let closing = until_closed(&served, &id);
    // The watcher reads nothing, so the harness's writes to it block once the socket is full.
    let mut stuck = Client::connect(&served.dir, &other).await.unwrap();
    stuck.call(Op::Watch { session: id.clone(), after: 0 }).await.unwrap();
    admin.call(Op::Send { permissions: None, session: id.clone(), text: "go".into() }).await.unwrap();
    closing.await;
    let listed = admin.call(Op::TokenList).await.unwrap();
    let other_id = listed.as_array().unwrap().iter().find(|row| row["yours"] == json!(false)).unwrap()["id"].as_i64().unwrap();
    admin.call(Op::TokenRevoke { token: other_id }).await.unwrap();
    // Its slot of the two is free once the revoked connection has ended.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        if Client::connect(&served.dir, &served.token).await.is_ok() {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "the revoked connection still holds its slot");
        tokio::task::yield_now().await;
    }
    drop(stuck);
}

#[tokio::test]
async fn shutdown_a_client_that_leaves_before_the_answer_still_stops_the_server() {
    let mut served = serve(SCRIPT);
    let (mut ws, hello) = raw(&served).await;
    ws.send(Message::text(json!(Proof { proof: encode(&served.token.answer(hello.as_bytes())) }).to_string())).await.unwrap();
    ws.next().await;
    ws.send(Message::text(json!({ "id": 1, "op": "shutdown" }).to_string())).await.unwrap();
    drop(ws);
    tokio::time::timeout(Duration::from_secs(60), &mut served.task).await.expect("the server stops").unwrap().unwrap();
}

#[tokio::test]
async fn leave_a_session_that_ends_with_its_client_closes_when_the_server_is_aborted() {
    let served = serve(SCRIPT);
    let mut client = connect(&served).await;
    let id = open_as(&mut client, false, true).await;
    let mut events = served.harness.subscribe(&id).unwrap();
    served.task.abort();
    loop {
        match tokio::time::timeout(Duration::from_secs(60), events.recv()).await.expect("the session closes") {
            Ok(event) if matches!(event.body, Body::Closed { .. }) => break,
            Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(e) => panic!("{e}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn events_the_opener_of_an_unlocked_session_gets_its_first_event() {
    let served = serve(SCRIPT);
    let mut client = connect(&served).await;
    for _ in 0..50 {
        let id = open(&mut client).await;
        let first = next_event(&mut client).await;
        assert!(first.seq == 1 && matches!(first.body, Body::Started { .. }), "{id}: {first:?}");
        client.call(Op::Close { session: id.clone() }).await.unwrap();
        events_until(&mut client, |body| matches!(*body, Body::Closed { .. })).await;
        let end = tokio::time::timeout(Duration::from_secs(60), client.push()).await.unwrap().unwrap();
        assert_eq!(end, Some(Push::End { session: id }));
    }
}

#[tokio::test]
async fn shutdown_the_socket_and_descriptor_are_gone_when_a_client_gets_its_answer() {
    let served = serve(SCRIPT);
    let mut client = connect(&served).await;
    let answer = client.call(Op::Shutdown { no_carry_on: None }).await.unwrap();
    assert_eq!(answer, json!({ "left": [] }));
    assert!(!served.dir.join(SOCKET).exists() && !served.dir.join(DESCRIPTOR).exists(), "removed before the store was let go");
}

#[tokio::test]
async fn serve_past_the_proving_cap_only_as_many_as_may_prove_are_told_why_and_the_rest_are_dropped() {
    let served = serve_with(SCRIPT, Limits { proving: 1, ..Limits::default() });
    // One proving and one being told why, neither of which says anything.
    let _held = UnixStream::connect(served.dir.join(SOCKET)).await.unwrap();
    let _told = UnixStream::connect(served.dir.join(SOCKET)).await.unwrap();
    match Client::connect(&served.dir, &served.token).await {
        Err(Error::Said(why)) => panic!("a third was told why: {why}"),
        Err(_) => {}
        Ok(_) => panic!("a third connected past the cap"),
    }
}

#[tokio::test]
async fn tokens_a_revoke_that_cuts_a_write_short_drops_the_connection_without_flushing_it() {
    let served = serve_set(&many_lines(3_000), Limits { proven: 2, ..Limits::default() }, settings(4));
    let mut admin = connect(&served).await;
    let other = Token::random();
    admin.call(Op::TokenNew { stored_key: encode(&other.stored_key()) }).await.unwrap();
    let id = open(&mut admin).await;
    let closing = until_closed(&served, &id);
    // The watcher reads nothing, so the harness's write to it is cut short by the revoke.
    let (mut stuck, hello) = raw(&served).await;
    stuck.send(Message::text(json!(Proof { proof: encode(&other.answer(hello.as_bytes())) }).to_string())).await.unwrap();
    stuck.next().await;
    stuck.send(Message::text(json!({ "id": 1, "op": "watch", "session": id, "after": 0 }).to_string())).await.unwrap();
    admin.call(Op::Send { permissions: None, session: id.clone(), text: "go".into() }).await.unwrap();
    closing.await;
    let listed = admin.call(Op::TokenList).await.unwrap();
    let other_id = listed.as_array().unwrap().iter().find(|row| row["yours"] == json!(false)).unwrap()["id"].as_i64().unwrap();
    admin.call(Op::TokenRevoke { token: other_id }).await.unwrap();
    // What reaches it now is only what the socket already held: no close follows, as a close would send the rest first.
    loop {
        match tokio::time::timeout(Duration::from_secs(60), stuck.next()).await.expect("the connection ends") {
            Some(Ok(Message::Close(frame))) => panic!("a close came after the revoke: {frame:?}"),
            Some(Ok(_)) => continue,
            Some(Err(_)) | None => break,
        }
    }
}

#[tokio::test]
async fn shutdown_two_clients_that_ask_at_once_both_get_the_answer() {
    let served = serve(SCRIPT);
    let (mut first, mut second) = (connect(&served).await, connect(&served).await);
    let (one, two) = tokio::join!(first.call(Op::Shutdown { no_carry_on: None }), second.call(Op::Shutdown { no_carry_on: None }));
    for answer in [one, two] {
        assert!(answer.as_ref().is_ok_and(|said| said["left"].is_array()), "{answer:?}");
    }
}

#[tokio::test]
async fn events_a_watch_whose_stored_events_were_swept_says_they_were_lost() {
    let served = serve(SCRIPT);
    let mut client = connect(&served).await;
    let id = open(&mut client).await;
    let closing = until_closed(&served, &id);
    client.call(Op::Close { session: id.clone() }).await.unwrap();
    closing.await;
    // The watch `open` began ends at `closed`.
    while !matches!(tokio::time::timeout(Duration::from_secs(60), client.push()).await.unwrap().unwrap(), Some(Push::End { .. }) | None) {}
    // As if it had been idle 91 days: the sweep deletes its rows.
    let old = harness::store::now_ms() - 91 * 24 * 60 * 60 * 1000;
    let raw = rusqlite::Connection::open(served.dir.join("harness.sqlite")).unwrap();
    raw.execute("UPDATE sessions SET last_ms = ?1", [old]).unwrap();
    served.harness.sweep().unwrap();
    client.call(Op::Watch { session: id.clone(), after: 0 }).await.unwrap();
    let mut end = None;
    while let Some(push) = tokio::time::timeout(Duration::from_secs(60), client.push()).await.unwrap().unwrap() {
        if !matches!(push, Push::Event { .. }) {
            end = Some(push);
            break;
        }
    }
    assert!(matches!(&end, Some(Push::Lost { reason, .. }) if reason.contains("sweep")), "{end:?}");
}

#[tokio::test]
async fn shutdown_a_client_that_asks_once_it_has_begun_is_told_so() {
    let (_tmp, dir) = data_dir();
    let let_go = Arc::new(tokio::sync::Notify::new());
    let drivers: Vec<(String, Arc<dyn Driver>)> = vec![("stuck".into(), Arc::new(Stopper { going: Going::WhenLet(let_go.clone()) }))];
    let token = Token::random();
    let first = token.clone();
    let server = Server::bind(&dir, move || Some(first), drivers, settings(4)).unwrap();
    let harness = server.harness().clone();
    let task = tokio::spawn(server.run());
    let (mut asking, mut late) = (Client::connect(&dir, &token).await.unwrap(), Client::connect(&dir, &token).await.unwrap());
    let opened = asking.call(Op::Open { provider: "stuck".into(), cwd: Some("/nowhere".into()), repo: None, base: None, branch: None, locked: false, model: None, login: None, effort: None, permissions: Default::default(), ends_with_client: false, tools: vec![], result_schema: None, agent: None }).await.unwrap();
    let id = opened["session"].as_str().unwrap().to_owned();
    let mut events = harness.subscribe(&id).unwrap();
    asking.call(Op::Send { permissions: None, session: id, text: "run".into() }).await.unwrap();
    until(&mut events, |body| matches!(body, Body::TurnStarted)).await;
    let first_ask = tokio::spawn(async move { asking.call(Op::Shutdown { no_carry_on: None }).await });
    // On this one thread, `run` removes the socket and closes the asks in one step; the stuck agent then holds the
    // shutdown open while the late client asks.
    while dir.join(SOCKET).exists() {
        tokio::task::yield_now().await;
    }
    let refused = late.call(Op::Shutdown { no_carry_on: None }).await;
    assert!(matches!(&refused, Err(Error::Said(why)) if why.contains("already shutting down")), "{refused:?}");
    let answered = first_ask.await.unwrap();
    assert!(answered.as_ref().is_ok_and(|said| said["left"].as_array().is_some_and(|left| left.len() == 1)), "{answered:?}");
    tokio::time::timeout(Duration::from_secs(60), task).await.expect("the server stops").unwrap().unwrap();
    let_go.notify_one();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tokens_watchers_in_the_middle_of_pushes_get_nothing_stored_after_the_revoke_returns() {
    // One line a prompt, for as many prompts as the test sends.
    let script = std::iter::once("{\"prompt\": null}".to_owned())
        .chain((0..5_000).map(|n| format!("{{\"say\": \"{n}\"}}\n{{\"end\": \"done\"}}\n{{\"prompt\": null}}")))
        .collect::<Vec<_>>()
        .join("\n");
    let served = serve(&script);
    let (mut feeder, mut admin) = (connect(&served).await, connect(&served).await);
    let other = Token::random();
    admin.call(Op::TokenNew { stored_key: encode(&other.stored_key()) }).await.unwrap();
    let id = open(&mut feeder).await;
    let mut watchers = tokio::task::JoinSet::new();
    for _ in 0..16 {
        let mut watcher = Client::connect(&served.dir, &other).await.unwrap();
        watcher.call(Op::Watch { session: id.clone(), after: 0 }).await.unwrap();
        watchers.spawn(async move {
            let mut seen = 0;
            while let Ok(Some(push)) = watcher.push().await {
                if let Push::Event { event, .. } = push {
                    seen = seen.max(event.seq);
                }
            }
            seen
        });
    }
    let feeding = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let feeds = feeding.clone();
    let session = id.clone();
    // Why the feeder stopped, if it did, for the waits to report.
    let failed: Arc<std::sync::Mutex<Option<String>>> = Arc::default();
    let said = failed.clone();
    let feed = tokio::spawn(async move {
        while feeds.load(std::sync::atomic::Ordering::Relaxed) {
            if let Err(e) = feeder.call(Op::Send { permissions: None, session: session.clone(), text: "go".into() }).await {
                *said.lock().unwrap() = Some(e.to_string());
                return;
            }
        }
    });
    let stored = |harness: &Harness| harness.sessions().unwrap().into_iter().find(|row| row.id == id).map_or(0, |row| row.last_seq);
    // Each wait has a deadline, and ends early if the feeder stopped.
    let reach = async |seq: u64| {
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while stored(&served.harness) < seq {
            assert!(!feed.is_finished(), "the feeder stopped at event {}: {:?}", stored(&served.harness), failed.lock().unwrap());
            assert!(std::time::Instant::now() < deadline, "the session reached only event {} of {seq}", stored(&served.harness));
            tokio::task::yield_now().await;
        }
    };
    reach(300).await;
    let listed = admin.call(Op::TokenList).await.unwrap();
    let other_id = listed.as_array().unwrap().iter().find(|row| row["yours"] == json!(false)).unwrap()["id"].as_i64().unwrap();
    admin.call(Op::TokenRevoke { token: other_id }).await.unwrap();
    let revoked_at = stored(&served.harness);
    // Events go on after the revoke, while each watcher's connection may still have pushes to write.
    reach(revoked_at + 300).await;
    feeding.store(false, std::sync::atomic::Ordering::Relaxed);
    feed.await.unwrap();
    assert!(failed.lock().unwrap().is_none(), "the feeder failed: {:?}", failed.lock().unwrap());
    while let Some(seen) = tokio::time::timeout(Duration::from_secs(60), watchers.join_next()).await.expect("each watcher ends") {
        let seen = seen.unwrap();
        assert!(seen <= revoked_at, "a watcher got event {seen}, stored after the revoke returned at {revoked_at}");
    }
}


#[test]
#[should_panic(expected = "the sweep needs an interval above zero")]
fn serve_a_sweep_interval_of_zero_is_refused_before_the_server_runs() {
    let (_tmp, dir) = data_dir();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let _entered = runtime.enter();
    let token = Token::random();
    let drivers: Vec<(String, Arc<dyn Driver>)> = vec![];
    let _ = Server::bind(&dir, move || Some(token), drivers, settings(4)).unwrap().sweep_every(Duration::ZERO);
}

#[tokio::test]
async fn client_a_proof_the_harness_does_not_know_is_not_proven() {
    let served = serve(SCRIPT);
    let refused = Client::connect(&served.dir, &Token::random()).await;
    assert!(refused.as_ref().is_err_and(harness::client::not_proven), "{:?}", refused.err());
    assert!(Client::connect(&served.dir, &served.token).await.is_ok(), "the known token still proves");
}

#[tokio::test]
async fn client_proves_and_shuts_down_a_harness_of_another_protocol_and_sends_it_nothing_else() {
    let tmp = tempfile::tempdir().unwrap();
    let listener = UnixListener::bind(tmp.path().join(SOCKET)).unwrap();
    let token = Token::random();
    let key = token.stored_key();
    let other = PROTOCOL + 1;
    let fake = tokio::spawn(async move {
        let hello = || serde_json::to_string(&Hello { protocol: other, build: "other".into(), challenge: encode(&Token::random().stored_key()) }).unwrap();
        // The usual client reads the hello and goes.
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        ws.send(Message::text(hello())).await.unwrap();
        assert!(!matches!(ws.next().await, Some(Ok(Message::Text(_)))), "the usual client sends no proof");
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let hello = hello();
        ws.send(Message::text(hello.clone())).await.unwrap();
        let Some(Ok(Message::Text(text))) = ws.next().await else { panic!("no proof") };
        let proof: Proof = serde_json::from_str(text.as_str()).unwrap();
        assert_eq!(harness::auth::verify(&[key], hello.as_bytes(), &decode(&proof.proof).unwrap()), Some(0), "the token is proven");
        ws.send(Message::text(json!({ "ok": true }).to_string())).await.unwrap();
        let mut calls = vec![];
        while let Some(Ok(Message::Text(text))) = ws.next().await {
            let call: Value = serde_json::from_str(text.as_str()).unwrap();
            ws.send(Message::text(json!({ "id": call["id"], "ok": { "left": [] } }).to_string())).await.unwrap();
            calls.push(call["op"].as_str().unwrap().to_owned());
        }
        calls
    });
    assert!(matches!(Client::connect(tmp.path(), &token).await, Err(Error::Protocol(_))), "the usual client refuses it");
    let mut client = Client::connect_any_protocol(tmp.path(), &token, WAIT).await.unwrap();
    assert_eq!(client.hello.protocol, other);
    assert!(matches!(client.call(Op::Sessions).await, Err(Error::Protocol(ref why)) if why.contains("only `shutdown`")), "nothing else is sent");
    assert_eq!(client.call(Op::Shutdown { no_carry_on: None }).await.unwrap(), json!({ "left": [] }));
    drop(client);
    assert_eq!(fake.await.unwrap(), vec!["shutdown"], "the fake saw only the shutdown");
}

/// The messages every protocol keeps, as literal text. A change here breaks every older and newer app: it could no
/// longer prove a token to, or stop, a harness of another protocol, and would have to kill a process it cannot prove is
/// that harness. Change `PROTOCOL` for anything else, never these.
#[tokio::test]
async fn api_the_hello_the_proof_its_refusal_and_shutdown_keep_their_shape_in_every_protocol() {
    let served = serve(SCRIPT);
    let (ws, hello) = raw(&served).await;
    let said: Value = serde_json::from_str(&hello).unwrap();
    let (build, challenge) = (said["build"].as_str().unwrap(), said["challenge"].as_str().unwrap());
    let literal: Value = serde_json::from_str(&format!(r#"{{"protocol": {PROTOCOL}, "build": "{build}", "challenge": "{challenge}"}}"#)).unwrap();
    assert_eq!(said, literal, "the hello");
    assert!(said["protocol"].is_u64() && challenge.len() == 64, "a number and 32 bytes in hex");

    let refused = after_first(ws, serde_json::from_str(&format!(r#"{{"proof": "{}"}}"#, "0".repeat(64))).unwrap()).await;
    let refusal = "refused: the client did not prove a token";
    assert_eq!(refused, [serde_json::from_str::<Value>(&format!(r#"{{"error": "{refusal}"}}"#)).unwrap()], "the refusal");
    assert!(harness::client::not_proven(&Error::Said(refusal.into())), "the client reads that refusal as not proven");

    let (mut ws, hello) = raw(&served).await;
    let answer = encode(&served.token.answer(hello.as_bytes()));
    ws.send(Message::text(format!(r#"{{"proof": "{answer}"}}"#))).await.unwrap();
    assert_eq!(next_text(&mut ws).await, serde_json::from_str::<Value>(r#"{"ok": true}"#).unwrap(), "the answer to a proof");
    ws.send(Message::text(r#"{"id": 1, "op": "shutdown"}"#)).await.unwrap();
    assert_eq!(next_text(&mut ws).await, serde_json::from_str::<Value>(r#"{"id": 1, "ok": {"left": []}}"#).unwrap(), "shutdown and what it left");
}

async fn next_text(ws: &mut tokio_tungstenite::WebSocketStream<UnixStream>) -> Value {
    match tokio::time::timeout(WAIT, ws.next()).await {
        Ok(Some(Ok(Message::Text(text)))) => serde_json::from_str(text.as_str()).unwrap(),
        other => panic!("no answer: {other:?}"),
    }
}

#[tokio::test]
async fn claude_a_client_opens_a_claude_session_through_the_socket_with_the_claude_on_its_shells_path() {
    // The providers `harness serve` offers, with the wire replay as the `claude` only the captured PATH holds.
    let (tmp, dir) = data_dir();
    let bin = tmp.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_wire-replay"), bin.join("claude")).unwrap();
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../spikes/acp/fixtures/claude/native/6-model.jsonl");
    let out = tmp.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    let env = vec![
        ("PATH".to_owned(), format!("{}:/usr/bin:/bin", bin.display())),
        ("WIRE_REPLAY_FIXTURE".to_owned(), fixture.display().to_string()),
        ("WIRE_REPLAY_OUT".to_owned(), out.display().to_string()),
    ];
    let setup = harness::work::Setup::new(None, dir.clone()).with_shell_env(harness::env::RunEnv::from_pairs(env));
    let drivers = harness::serve_drivers(None, &harness::binary::CliPlaces::none());
    let token = Token::random();
    let first = token.clone();
    let server = Server::bind_with(&dir, move || Some(first), drivers, settings(4), setup).unwrap();
    let task = tokio::spawn(server.run());
    let mut client = Client::connect(&dir, &token).await.unwrap();
    let providers = client.call(Op::Providers { logins: vec![], only_asked: false }).await.unwrap();
    let names: Vec<&str> = providers["drivers"].as_array().unwrap().iter().filter_map(|driver| driver["name"].as_str()).collect();
    assert_eq!(names, ["claude", "codex", "gemini"], "no mock with no script");
    // The login check ran the same `claude` the session will, which the replay reports as a short read; only the
    // session's own run is judged.
    let _ = std::fs::remove_file(out.join("report.txt"));
    let cwd = tmp.path().to_path_buf();
    let open = Op::Open { provider: "claude".into(), cwd: Some(cwd), repo: None, base: None, branch: None, locked: false, model: None, login: None, effort: None, permissions: Default::default(), ends_with_client: false, tools: vec![], result_schema: None, agent: None };
    let id = client.call(open).await.unwrap()["session"].as_str().unwrap().to_owned();
    let prompt = std::fs::read_to_string(&fixture).unwrap().lines().map(|line| serde_json::from_str::<Value>(line).unwrap()).find(|line| line["dir"] == "to_agent" && line["data"]["type"] == "user").unwrap();
    client.call(Op::Send { permissions: None, session: id.clone(), text: prompt["data"]["message"]["content"][0]["text"].as_str().unwrap().into() }).await.unwrap();
    let seen = events_until(&mut client, |body| body.ends_turn()).await;
    assert!(seen.iter().any(|event| matches!(event.body, Body::Text { .. })), "Claude's text came over the socket");
    assert_eq!(seen.last().map(|event| &event.body), Some(&Body::TurnEnded { how: harness::event::TurnEnd::Done }));
    client.call(Op::Close { session: id }).await.unwrap();
    events_until(&mut client, |body| matches!(*body, Body::Closed { .. })).await;
    assert_eq!(std::fs::read_to_string(out.join("report.txt")).unwrap_or_default(), "", "the replay took every line");
    task.abort();
}

#[tokio::test]
async fn api_an_answer_that_is_neither_allow_nor_deny_is_refused() {
    let served = serve(SCRIPT);
    let mut client = Client::connect(&served.dir, &served.token).await.unwrap();
    let answered = client.call(Op::Answer { session: "s1".into(), request: "p1".into(), decision: harness::event::Decision::Other, message: None }).await;
    assert!(answered.is_err_and(|e| e.to_string().contains("an answer is allow or deny")));
}

/// A turn that says it works, then runs until it is stopped.
const LONG_TURN: &str = "{\"prompt\": null}\n{\"say\": \"working\"}\n{\"sleep\": 600000}\n{\"end\": \"done\"}\n{\"prompt\": null}";

/// The client's session in its long turn: it has said it works.
async fn working(client: &mut Client, ends_with_client: bool) -> String {
    let id = open_as(client, false, ends_with_client).await;
    client.call(Op::Send { permissions: None, session: id.clone(), text: "go".into() }).await.unwrap();
    events_until(client, |body| *body == Body::Text { text: "working".into() }).await;
    id
}

/// The `by` of the `closed` a client sees for its session.
async fn closed_by(client: &mut Client) -> ClosedBy {
    match events_until(client, |body| matches!(body, Body::Closed { .. })).await.pop().unwrap().body {
        Body::Closed { by } => by,
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn closed_by_a_stop_a_hand_over_a_client_that_left_and_a_shutdown_each_say_so() {
    let served = serve(LONG_TURN);
    for (op, by) in [("close", ClosedBy::Stop), ("hand_over", ClosedBy::HandOver)] {
        let mut client = connect(&served).await;
        let id = working(&mut client, false).await;
        let op = if op == "close" { Op::Close { session: id } } else { Op::HandOver { session: id } };
        client.call(op).await.unwrap();
        assert_eq!(closed_by(&mut client).await, by);
    }
    let mut leaving = connect(&served).await;
    let id = working(&mut leaving, true).await;
    let mut watcher = connect(&served).await;
    watcher.call(Op::Watch { session: id, after: 0 }).await.unwrap();
    drop(leaving);
    assert_eq!(closed_by(&mut watcher).await, ClosedBy::ClientLeft);
    let mut client = connect(&served).await;
    working(&mut client, false).await;
    assert!(served.harness.shutdown().await.is_empty());
    assert_eq!(closed_by(&mut client).await, ClosedBy::Shutdown, "a turn the shutdown cut");
}

#[tokio::test]
async fn closed_by_an_agent_that_dies_in_the_middle_of_its_turn_says_agent() {
    let served = serve("{\"prompt\": null}\n{\"say\": \"working\"}");
    let mut client = connect(&served).await;
    let id = open(&mut client).await;
    client.call(Op::Send { permissions: None, session: id, text: "go".into() }).await.unwrap();
    let seen = events_until(&mut client, |body| matches!(body, Body::Closed { .. })).await;
    assert!(seen.iter().any(|event| matches!(event.body, Body::Failed { kind: harness::event::FailKind::AgentStopped, .. })));
    assert_eq!(seen.last().unwrap().body, Body::Closed { by: ClosedBy::Agent });
}

#[tokio::test]
async fn closed_by_is_kept_for_a_locked_session() {
    let served = serve(LONG_TURN);
    let mut client = connect(&served).await;
    let id = open_as(&mut client, true, false).await;
    client.call(Op::Close { session: id.clone() }).await.unwrap();
    assert_eq!(closed_by(&mut client).await, ClosedBy::Stop, "whole to the client");
    let stored = served.harness.events(&id, 0).unwrap().pop().unwrap().body;
    assert!(matches!(&stored, Body::Withheld { of, kept } if of == "closed" && kept["by"] == "stop"), "{stored:?}");
}

#[test]
fn closed_by_an_older_reader_reads_it_and_a_newer_one_reads_what_it_does_not_know_as_unknown() {
    #[derive(serde::Deserialize, Debug, PartialEq)]
    #[serde(tag = "type", rename_all = "snake_case")]
    enum Before {
        Closed,
    }
    let now = serde_json::to_string(&Body::Closed { by: ClosedBy::Shutdown }).unwrap();
    assert_eq!(now, r#"{"type":"closed","by":"shutdown"}"#);
    assert_eq!(serde_json::from_str::<Before>(&now).unwrap(), Before::Closed, "a reader from before the field");
    for (text, by) in [(r#"{"type":"closed"}"#, ClosedBy::Unknown), (r#"{"type":"closed","by":"a later reason"}"#, ClosedBy::Unknown)] {
        assert_eq!(serde_json::from_str::<Body>(text).unwrap(), Body::Closed { by }, "{text}");
    }
}

#[tokio::test]
async fn closed_by_says_signal_only_for_what_a_logout_sends_and_agent_for_a_crash_a_kill_or_an_exit() {
    let killed = |signal: i32| format!("{{\"killed\": {signal}}}");
    let cases = [
        (killed(libc::SIGTERM), ClosedBy::Signal, "signal 15 (SIGTERM)".to_owned()),
        (killed(libc::SIGHUP), ClosedBy::Signal, "(SIGHUP)".into()),
        (killed(libc::SIGINT), ClosedBy::Signal, "(SIGINT)".into()),
        // A Node out of heap aborts: the agent's own crash, and the turn's `failed` says which signal.
        (killed(libc::SIGABRT), ClosedBy::Agent, format!("signal {} (SIGABRT)", libc::SIGABRT)),
        (killed(libc::SIGSEGV), ClosedBy::Agent, "(SIGSEGV)".into()),
        (killed(libc::SIGKILL), ClosedBy::Agent, "signal 9 (SIGKILL)".into()),
        (killed(libc::SIGUSR1), ClosedBy::Agent, format!("signal {}", libc::SIGUSR1)),
        ("{\"exit\": 1}".to_owned(), ClosedBy::Agent, "the agent stopped in the middle of a turn".into()),
    ];
    for (end, by, said) in cases {
        let served = serve(&format!("{{\"prompt\": null}}\n{{\"say\": \"working\"}}\n{end}"));
        let mut client = connect(&served).await;
        let id = open(&mut client).await;
        client.call(Op::Send { permissions: None, session: id, text: "go".into() }).await.unwrap();
        let seen = events_until(&mut client, |body| matches!(body, Body::Closed { .. })).await;
        let failed = seen.iter().find_map(|event| match &event.body {
            Body::Failed { reason, .. } => Some(reason.clone()),
            _ => None,
        });
        assert!(failed.as_deref().is_some_and(|reason| reason.contains(&said)), "{end}: {failed:?}");
        assert_eq!(seen.last().unwrap().body, Body::Closed { by }, "{end}");
    }
}

const TWO_TURNS: &str = r#"{"prompt": null}
{"say": "one"}
{"end": "done"}
{"prompt": null}
{"say": "two"}
{"end": "done"}
{"prompt": null}"#;

/// The session's `permissions` as `sessions` lists it.
async fn listed_permissions(client: &mut Client, id: &str) -> Value {
    let rows = client.call(Op::Sessions).await.unwrap();
    rows.as_array().unwrap().iter().find(|row| row["id"] == id).expect("listed")["permissions"].clone()
}

#[tokio::test]
async fn permissions_a_send_with_a_choice_switches_the_agent_before_its_prompt_and_set_permissions_alone_switches_it_back() {
    let served = serve(TWO_TURNS);
    let mut client = connect(&served).await;
    let id = open(&mut client).await;
    assert_eq!(listed_permissions(&mut client, &id).await, "ask");
    client.call(Op::Send { session: id.clone(), text: "go".into(), permissions: Some(harness::driver::Permissions::Auto) }).await.unwrap();
    events_until(&mut client, |body| matches!(body, Body::TurnEnded { .. })).await;
    assert_eq!(listed_permissions(&mut client, &id).await, "auto", "kept for the next start");
    let started = provider_session(&served, &id);
    let received = served.mock.received(&started);
    let switched = received.iter().position(|command| *command == harness::driver::Command::SetPermissions(harness::driver::Permissions::Auto));
    let prompted = received.iter().position(|command| *command == harness::driver::Command::Prompt("go".into()));
    assert!(switched.is_some() && switched < prompted, "the switch, then the prompt: {received:?}");
    client.call(Op::SetPermissions { session: id.clone(), permissions: harness::driver::Permissions::Ask }).await.unwrap();
    client.call(Op::Send { session: id.clone(), text: "again".into(), permissions: None }).await.unwrap();
    events_until(&mut client, |body| matches!(body, Body::TurnEnded { .. })).await;
    assert_eq!(listed_permissions(&mut client, &id).await, "ask", "a send with none keeps what it has");
    assert!(served.mock.received(&started).contains(&harness::driver::Command::SetPermissions(harness::driver::Permissions::Ask)));
}

fn open_locked(images: Vec<harness::driver::Image>, continues: Option<&str>) -> Op {
    Op::OpenLocked { provider: "mock".into(), cwd: Some("/nowhere".into()), model: None, login: None, effort: None, tools: tools(), system: Some("Be brief.".into()), images, continues: continues.map(str::to_owned) }
}

#[tokio::test]
async fn open_locked_answers_the_endpoint_name_serves_the_clients_tools_alone_and_ends_with_the_client() {
    let served = serve("{\"prompt\": null}\n{\"say\": \"hi\"}\n{\"end\": \"done\"}\n{\"prompt\": null}");
    let mut client = connect(&served).await;
    let opened = client.call(open_locked(vec![], None)).await.unwrap();
    let (session, endpoint) = (opened["session"].as_str().unwrap().to_owned(), opened["endpoint"].as_str().unwrap().to_owned());
    assert!(endpoint.len() == harness::tools::NAME_LEN && endpoint.bytes().all(|b| b.is_ascii_alphanumeric()), "{endpoint}");
    client.call(Op::Send { session: session.clone(), text: "go".into(), permissions: None }).await.unwrap();
    let mut said = vec![];
    while !said.iter().any(|event: &Event| matches!(event.body, Body::Tools { .. })) {
        match tokio::time::timeout(WAIT, client.push()).await.expect("a push within the wait").unwrap() {
            Some(Push::Event { event, .. }) => said.push(event),
            other => panic!("{other:?} after {said:?}"),
        }
    }
    let names: Vec<String> = tools().iter().map(|tool| format!("mcp__{endpoint}__{}", tool.name)).collect();
    assert_eq!(said.last().unwrap().body, Body::Tools { names }, "exactly the client's tools, with no `result` and no `ask`");
    let sessions = client.call(Op::Sessions).await.unwrap();
    let row = sessions.as_array().unwrap().iter().find(|row| row["id"] == session.as_str()).unwrap().clone();
    assert_eq!((&row["locked"], &row["ends_with_client"]), (&json!(true), &json!(true)));
    drop(client);
    let mut other = connect(&served).await;
    let given = std::time::Instant::now() + WAIT;
    while other.call(Op::Sessions).await.unwrap().as_array().unwrap().iter().any(|row| row["id"] == session.as_str() && row["running"] == true) {
        assert!(std::time::Instant::now() < given, "the session ended with its client");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(matches!(served.harness.resume(&session).await, Err(Error::EndedWithClient(_))), "never resumed");
}

#[tokio::test]
async fn open_locked_with_no_folder_works_in_a_private_folder_of_the_harnesss_own_for_a_client_on_another_machine() {
    let served = serve("{\"prompt\": null}");
    let mut client = connect(&served).await;
    let Op::OpenLocked { provider, model, login, effort, tools, system, images, continues, .. } = open_locked(vec![], None) else { unreachable!() };
    let opened = client.call(Op::OpenLocked { provider, cwd: None, model, login, effort, tools, system, images, continues }).await.unwrap();
    let sessions = client.call(Op::Sessions).await.unwrap();
    let row = sessions.as_array().unwrap().iter().find(|row| row["id"] == opened["session"]).unwrap().clone();
    let sandbox = served.dir.join(harness::work::SANDBOX).canonicalize().unwrap();
    assert_eq!(row["cwd"].as_str(), Some(sandbox.to_str().unwrap()), "{row}");
    assert_eq!(std::fs::metadata(&sandbox).unwrap().permissions().mode() & 0o777, 0o700, "only you can open it");
}

#[tokio::test]
async fn open_locked_refuses_an_image_that_is_not_one_and_a_session_to_go_on_from_that_could_read_as_a_flag() {
    let served = serve("{\"prompt\": null}");
    let mut client = connect(&served).await;
    let image = |media_type: &str, data: &str| harness::driver::Image { media_type: media_type.into(), data: data.into() };
    for (images, continues) in [(vec![image("text/html", "PGI+")], None), (vec![image("image/png", "not base64!")], None), (vec![], Some("--dangerously-skip-permissions")), (vec![], Some(""))] {
        let refused = client.call(open_locked(images.clone(), continues)).await;
        assert!(refused.is_err(), "{images:?} {continues:?}");
    }
    assert!(client.call(Op::Sessions).await.unwrap().as_array().unwrap().is_empty(), "nothing was opened");
    assert!(client.call(open_locked(vec![image("image/png", "iVBORw0KGgo=")], Some("mock-1"))).await.is_err(), "the mock has no session mock-1 to go on from");
    let fine = client.call(open_locked(vec![image("image/png", "iVBORw0KGgo=")], None)).await;
    assert!(fine.is_ok(), "{fine:?}");
}

#[tokio::test]
async fn open_locked_takes_calls_only_from_the_connection_that_opened_it() {
    let served = serve("{\"prompt\": null}\n{\"call\": {\"name\": \"read_ticket\", \"input\": {\"key\": \"T-1\"}}}\n{\"end\": \"done\"}\n{\"prompt\": null}");
    let mut owner = connect(&served).await;
    let opened = owner.call(open_locked(vec![], None)).await.unwrap();
    let session = opened["session"].as_str().unwrap().to_owned();
    owner.call(Op::Send { session: session.clone(), text: "go".into(), permissions: None }).await.unwrap();
    let mut said = vec![];
    let call = loop {
        match tokio::time::timeout(WAIT, owner.push()).await.expect("a push within the wait").unwrap() {
            Some(Push::Event { event: Event { body: Body::ClientToolCall { id, .. }, .. }, .. }) => break id,
            Some(Push::Event { event, .. }) => said.push(event),
            other => panic!("{other:?} after {said:?}"),
        }
    };
    let mut other = connect(&served).await;
    let refusals = [
        Op::ToolResult { session: session.clone(), call: call.clone(), output: json!("from another client"), error: false },
        Op::Send { session: session.clone(), text: "prompted by another client".into(), permissions: None },
        Op::Answer { session: session.clone(), request: "p1".into(), decision: Decision::Allow, message: None },
        Op::Cancel { session: session.clone() },
        Op::Watch { session: session.clone(), after: 0 },
        Op::HandOver { session: session.clone() },
        Op::Close { session: session.clone() },
    ];
    for op in refusals {
        let refused = other.call(op.clone()).await.expect_err("another connection is refused");
        assert!(refused.to_string().contains("only from the connection that opened it"), "{op:?}: {refused}");
    }
    owner.call(Op::ToolResult { session: session.clone(), call, output: json!({"title": "T"}), error: false }).await.unwrap();
    // While it stops and once it has gone, the rule still holds: it is read from the session's row.
    owner.call(Op::Close { session: session.clone() }).await.unwrap();
    for op in [Op::Watch { session: session.clone(), after: 0 }, Op::Close { session: session.clone() }] {
        let refused = other.call(op.clone()).await.expect_err("another connection is refused while it stops");
        assert!(refused.to_string().contains("only from the connection that opened it"), "{op:?}: {refused}");
    }
    drop(owner);
    let refused = other.call(Op::Watch { session: session.clone(), after: 0 }).await.expect_err("and after its connection has gone");
    assert!(refused.to_string().contains("only from the connection that opened it"), "{refused}");
    let mut normal = connect(&served).await;
    let open = open(&mut normal).await;
    other.call(Op::Watch { session: open, after: 0 }).await.expect("a session opened the usual way is any client's");
}

/// More than a Unix socket holds each way, on macOS (8 KB) and on Linux (a few hundred KB).
const PAST_THE_SOCKET: usize = 1 << 20;

fn big_tool_result(session: &str) -> Op {
    Op::ToolResult { session: session.into(), call: "c1".into(), output: json!("r".repeat(PAST_THE_SOCKET)), error: false }
}

/// A raw connection that watches a session flooding it with events and has read none of them, so the harness's writes
/// to it are blocked, as they were to an older client that wrote a call without reading.
async fn stuck_watching_a_flood(served: &Served) -> (tokio_tungstenite::WebSocketStream<UnixStream>, String) {
    let mut admin = connect(served).await;
    let id = open(&mut admin).await;
    let closing = until_closed(served, &id);
    let (mut stuck, hello) = raw(served).await;
    stuck.send(Message::text(json!(Proof { proof: encode(&served.token.answer(hello.as_bytes())) }).to_string())).await.unwrap();
    stuck.next().await;
    stuck.send(Message::text(json!({ "id": 1, "op": "watch", "session": id, "after": 0 }).to_string())).await.unwrap();
    admin.call(Op::Send { permissions: None, session: id.clone(), text: "go".into() }).await.unwrap();
    closing.await;
    (stuck, id)
}

#[tokio::test]
async fn serve_a_large_call_from_a_client_that_has_not_read_a_flood_of_events_is_read_and_answered() {
    let served = serve(&many_lines(3_000));
    let (mut stuck, id) = stuck_watching_a_flood(&served).await;
    let call = serde_json::to_string(&harness::api::Call { id: 2, op: big_tool_result(&id) }).unwrap();
    tokio::time::timeout(Duration::from_secs(10), stuck.send(Message::text(call))).await.expect("the harness reads the call while it writes").unwrap();
    let answer = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match stuck.next().await {
                Some(Ok(Message::Text(text))) => {
                    let reply: Value = serde_json::from_str(text.as_str()).unwrap();
                    if reply["id"] == json!(2) {
                        return reply;
                    }
                }
                Some(Ok(_)) => {}
                other => panic!("the connection ended: {other:?}"),
            }
        }
    });
    let answer = answer.await.expect("and answers it once the client reads");
    assert!(answer.get("ok").is_some() || answer.get("error").is_some(), "{answer}");
}

#[tokio::test]
async fn serve_a_client_that_sends_calls_without_reading_is_read_no_further_than_the_waiting_calls_hold() {
    let served = serve(&many_lines(3_000));
    let (mut stuck, _) = stuck_watching_a_flood(&served).await;
    // Far more small calls than the waiting calls and both sockets hold, and fewer bytes than a message.
    let flood = async {
        for id in 2..200_000u64 {
            stuck.feed(Message::text(json!({ "id": id, "op": "sessions" }).to_string())).await.unwrap();
        }
        stuck.flush().await.unwrap();
    };
    assert!(tokio::time::timeout(Duration::from_secs(5), flood).await.is_err(), "the harness stopped reading the calls");
}

#[tokio::test]
async fn client_a_large_call_to_a_harness_that_writes_without_reading_is_answered_and_every_push_is_kept() {
    let tmp = tempfile::tempdir().unwrap();
    let listener = UnixListener::bind(tmp.path().join(SOCKET)).unwrap();
    let pushes = 200;
    let fake = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let hello = Hello { protocol: PROTOCOL, build: "fake".into(), challenge: encode(&[0; 32]) };
        ws.send(Message::text(serde_json::to_string(&hello).unwrap())).await.unwrap();
        ws.next().await;
        ws.send(Message::text(json!({ "ok": true }).to_string())).await.unwrap();
        // As a harness from before did: every push is written before the call that came meanwhile is read.
        for seq in 1..=pushes {
            ws.send(Message::text(json!({ "session": "s1", "event": { "seq": seq, "ms": 0, "type": "text", "text": "p".repeat(10_000) } }).to_string())).await.unwrap();
        }
        let Some(Ok(Message::Text(call))) = ws.next().await else { panic!("no call") };
        let call: Value = serde_json::from_str(call.as_str()).unwrap();
        ws.send(Message::text(json!({ "id": call["id"], "ok": null }).to_string())).await.unwrap();
        ws
    });
    let mut client = Client::connect(tmp.path(), &Token::random()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), client.call(big_tool_result("s1"))).await.expect("the client reads while it writes").unwrap();
    let mut seqs = vec![];
    for _ in 0..pushes {
        match client.push().await.unwrap() {
            Some(Push::Event { session, event }) if session == "s1" => seqs.push(event.seq),
            other => panic!("expected an event, got {other:?}"),
        }
    }
    assert_eq!(seqs, (1..=pushes).collect::<Vec<u64>>(), "every push kept, in order");
    drop(fake.await.unwrap());
}
