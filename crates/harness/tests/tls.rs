//! A client on another machine reaches the harness through a forward of its socket, over TLS, with both proofs bound
//! to the channel. A forward that only carries bytes, as SSH does, works; a relay that ends TLS on each side does not.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use common::*;
use harness::api::{Op, SOCKET};
use harness::auth::Token;
use harness::client::Client;
use harness::driver::Driver;
use harness::error::Error;
use harness::server::Server;
use tokio::net::{UnixListener, UnixStream};

const WAIT: Duration = Duration::from_secs(20);

struct Served {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    token: Token,
    task: tokio::task::JoinHandle<harness::error::Result<()>>,
}

impl Drop for Served {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn serve() -> Served {
    let (tmp, dir) = data_dir();
    let token = Token::random();
    let drivers: Vec<(String, Arc<dyn Driver>)> = vec![("mock".into(), Arc::new(mock(r#"{"prompt": null}"#)))];
    let first = token.clone();
    let server = Server::bind(&dir, move || Some(first), drivers, settings(4)).unwrap();
    Served { _tmp: tmp, dir, token, task: tokio::spawn(server.run()) }
}

/// Listens at `near` and joins each connection to `far`, as `ssh -L near:far` does. With `tls`, it ends TLS from the
/// client with a key of its own and starts its own TLS to the harness, passing what it reads each way.
fn relay(near: &Path, far: PathBuf, tls: bool) -> tokio::task::JoinHandle<()> {
    let listener = UnixListener::bind(near).unwrap();
    let acceptor = harness::tls::acceptor().unwrap();
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            let (far, acceptor) = (far.clone(), acceptor.clone());
            tokio::spawn(async move {
                let Ok(harness) = UnixStream::connect(&far).await else { return };
                if !tls {
                    let (mut client, mut harness) = (client, harness);
                    let _ = tokio::io::copy_bidirectional(&mut client, &mut harness).await;
                    return;
                }
                let Ok((mut client, _)) = harness::tls::accept(&acceptor, client).await else { return };
                let Ok((mut harness, _)) = harness::tls::connect(harness).await else { return };
                let _ = tokio::io::copy_bidirectional(&mut client, &mut harness).await;
            });
        }
    })
}

#[tokio::test]
async fn tls_a_client_through_a_forward_proves_its_token_and_the_harness_proves_it_back() {
    let served = serve();
    let tmp = tempfile::tempdir().unwrap();
    let near = tmp.path().join("near.sock");
    let _forward = relay(&near, served.dir.join(SOCKET), false);
    let mut client = Client::connect_tls(&near, &served.token, WAIT).await.unwrap();
    assert_eq!(client.call(Op::Sessions).await.unwrap(), serde_json::json!([]), "calls go through");
    let refused = Client::connect_tls(&near, &Token::random(), WAIT).await.err().unwrap();
    assert!(harness::client::not_proven(&refused), "a token the harness does not hold: {refused}");
    // The same harness still takes a plain client on its own machine.
    Client::connect(&served.dir, &served.token).await.unwrap().call(Op::Sessions).await.unwrap();
}

#[tokio::test]
async fn tls_a_relay_that_ends_tls_on_each_side_cannot_pass_the_proof_on() {
    let served = serve();
    let tmp = tempfile::tempdir().unwrap();
    let near = tmp.path().join("near.sock");
    let _relay = relay(&near, served.dir.join(SOCKET), true);
    let refused = Client::connect_tls(&near, &served.token, WAIT).await.err().unwrap();
    assert!(harness::client::not_proven(&refused), "the harness refuses the proof made on the relay's channel: {refused}");
}

#[tokio::test]
async fn tls_a_program_posing_as_the_harness_without_its_stored_key_is_refused_by_the_client() {
    // It speaks the protocol and takes any proof, but cannot prove the token back.
    let tmp = tempfile::tempdir().unwrap();
    let near = tmp.path().join("near.sock");
    let listener = UnixListener::bind(&near).unwrap();
    let acceptor = harness::tls::acceptor().unwrap();
    tokio::spawn(async move {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;
        let (stream, _) = listener.accept().await.unwrap();
        let (stream, _) = harness::tls::accept(&acceptor, stream).await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let hello = serde_json::json!({ "protocol": harness::api::PROTOCOL, "build": "b", "challenge": "00" });
        ws.send(Message::text(hello.to_string())).await.unwrap();
        let _proof = ws.next().await;
        ws.send(Message::text(r#"{"ok": {"harness": "00"}}"#)).await.unwrap();
        let _ = ws.next().await;
    });
    let token = Token::random();
    match Client::connect_tls(&near, &token, WAIT).await {
        Err(Error::Protocol(why)) => assert!(why.contains("did not prove"), "{why}"),
        other => panic!("refused, not {:?}", other.map(|_| "a client")),
    }
}

#[tokio::test]
async fn tls_a_connection_the_harness_drops_before_the_handshake_is_worth_retrying_and_a_failed_handshake_is_not() {
    let tmp = tempfile::tempdir().unwrap();
    let near = tmp.path().join("dropped.sock");
    let listener = UnixListener::bind(&near).unwrap();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        drop(stream);
    });
    let dropped = Client::connect_tls(&near, &Token::random(), WAIT).await.err().unwrap();
    assert!(harness::client::worth_retrying(&dropped), "dropped before TLS: {dropped:?}");

    let garbled = tmp.path().join("garbled.sock");
    let listener = UnixListener::bind(&garbled).unwrap();
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut hello = [0u8; 512];
        let _ = stream.read(&mut hello).await;
        let _ = stream.write_all(b"HTTP/1.1 400 not TLS\r\n\r\n").await;
        let _ = stream.read(&mut hello).await;
    });
    let failed = Client::connect_tls(&garbled, &Token::random(), WAIT).await.err().unwrap();
    assert!(!harness::client::worth_retrying(&failed), "a handshake answered with something not TLS: {failed:?}");
}

#[test]
fn tls_token_first_makes_a_first_token_once_and_never_while_a_harness_serves() {
    let (_tmp, dir) = data_dir();
    let program = env!("CARGO_BIN_EXE_harness");
    let first = |dir: &Path| std::process::Command::new(program).args(["token", "first", "--data"]).arg(dir).output().unwrap();
    let made = first(&dir);
    assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
    let token = Token::parse(&String::from_utf8_lossy(&made.stdout)).expect("a token, printed once");
    let store = harness::store::Store::open(&dir).unwrap();
    assert_eq!(store.client_tokens().unwrap().iter().map(|t| t.stored_key).collect::<Vec<_>>(), vec![token.stored_key()], "only its hash is kept");
    drop(store);
    let again = first(&dir);
    assert!(!again.status.success() && String::from_utf8_lossy(&again.stderr).contains("has a client token already"), "a second time");
    let (_other_tmp, other) = data_dir();
    let held = harness::store::Store::open(&other).unwrap();
    let busy = first(&other);
    assert!(!busy.status.success() && String::from_utf8_lossy(&busy.stderr).contains("another harness is using"), "{}", String::from_utf8_lossy(&busy.stderr));
    drop(held);
}
