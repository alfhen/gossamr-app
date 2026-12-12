//! TLS for a client that reaches the harness from another machine, through an SSH forward of its socket. The client
//! proof is bound to the channel (RFC 9266, `tls-exporter`), and so is the harness's own proof back (`auth`). Neither
//! side checks a certificate: the harness shows a raw public key (RFC 7250) it makes at each start, never pinned, and the
//! two proofs are what make the channel trusted. So the token alone is the trust: whoever holds it, or the store's hash
//! of it, can pose as the harness. A relay in the middle holds two TLS sessions with two exporters, so neither proof
//! passes through it. A client on the same machine may skip TLS; the harness tells the two apart by the first byte.

use std::io;
use std::sync::Arc;

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::Ed25519KeyPair;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_rustls::rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use tokio_rustls::rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms, verify_tls13_signature_with_raw_key};
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, SubjectPublicKeyInfoDer, UnixTime};
use tokio_rustls::rustls::server::AlwaysResolvesServerRawPublicKeys;
use tokio_rustls::rustls::sign::CertifiedKey;
use tokio_rustls::rustls::{self, ClientConfig, DigitallySignedStruct, ServerConfig, SignatureScheme, version};
use tokio_rustls::{TlsAcceptor, TlsConnector};

use crate::error::{Error, Result};

/// The exporter label of RFC 9266, used with no context.
const LABEL: &[u8] = b"EXPORTER-Channel-Binding";
/// A TLS handshake record starts with this byte. A WebSocket upgrade starts with `G`.
pub const HANDSHAKE: u8 = 0x16;

/// The `tls-exporter` value of one TLS session.
pub type Binding = [u8; 32];

/// A stream the API runs over: a plain socket, or TLS on it.
pub trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

fn refused(e: impl std::fmt::Display) -> Error {
    Error::Protocol(format!("TLS: {e}"))
}

/// A harness past its caps drops a connection before TLS starts, which the handshake sees as the socket closing. That is
/// a drop before the proof, so connecting again is safe; a handshake the harness answered and failed is not.
fn handshake_failed(e: io::Error) -> Error {
    use io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset, UnexpectedEof};
    match e.kind() {
        BrokenPipe | ConnectionReset | ConnectionAborted | UnexpectedEof => Error::Dropped(format!("TLS: {e}")),
        _ => refused(e),
    }
}

/// TLS 1.3 only, with a raw Ed25519 key made now: nothing of it is kept, and nothing checks it but the handshake.
pub fn acceptor() -> Result<TlsAcceptor> {
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(refused)?;
    let provider = provider();
    let key = provider.key_provider.load_private_key(PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pkcs8.as_ref().to_vec()))).map_err(refused)?;
    let spki = key.public_key().ok_or_else(|| refused("the key has no public half"))?.as_ref().to_vec();
    let certified = Arc::new(CertifiedKey::new(vec![CertificateDer::from(spki)], key));
    let config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&version::TLS13])
        .map_err(refused)?
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(AlwaysResolvesServerRawPublicKeys::new(certified)));
    Ok(TlsAcceptor::from(Arc::new(config)))
}

/// Accepts TLS on `stream` and gives the channel's binding.
pub async fn accept(acceptor: &TlsAcceptor, stream: impl Io + 'static) -> io::Result<(Box<dyn Io>, Binding)> {
    let tls = acceptor.accept(stream).await?;
    let binding = tls.get_ref().1.export_keying_material([0u8; 32], LABEL, None).map_err(io::Error::other)?;
    Ok((Box::new(tls), binding))
}

/// Starts TLS on `stream` to the harness and gives the channel's binding.
pub async fn connect(stream: impl Io + 'static) -> Result<(Box<dyn Io>, Binding)> {
    let provider = provider();
    let any_key = AnyKey(provider.signature_verification_algorithms);
    let config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&version::TLS13])
        .map_err(refused)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(any_key))
        .with_no_client_auth();
    let name = ServerName::try_from("harness").map_err(refused)?;
    let tls = TlsConnector::from(Arc::new(config)).connect(name, stream).await.map_err(handshake_failed)?;
    let binding = tls.get_ref().1.export_keying_material([0u8; 32], LABEL, None).map_err(refused)?;
    Ok((Box::new(tls), binding))
}

/// Takes any raw key the harness shows, and checks only that the handshake was signed with it: the proofs over the
/// binding are what trust the channel.
#[derive(Debug)]
struct AnyKey(WebPkiSupportedAlgorithms);

impl ServerCertVerifier for AnyKey {
    fn verify_server_cert(&self, _: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(&self, _: &[u8], _: &CertificateDer<'_>, _: &DigitallySignedStruct) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("the harness speaks TLS 1.3 only".into()))
    }

    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature_with_raw_key(message, &SubjectPublicKeyInfoDer::from(cert.as_ref()), dss, &self.0)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_schemes()
    }

    fn requires_raw_public_keys(&self) -> bool {
        true
    }
}

/// The first byte the peer sent on `stream`, left in the socket. None when it closed first.
pub async fn first_byte(stream: &tokio::net::UnixStream) -> io::Result<Option<u8>> {
    use std::os::fd::AsRawFd;
    loop {
        stream.readable().await?;
        let mut byte = 0u8;
        let peeked = stream.try_io(tokio::io::Interest::READABLE, || {
            // SAFETY: one byte into a local of ours; MSG_PEEK leaves it in the socket for the real read.
            let n = unsafe { libc::recv(stream.as_raw_fd(), (&raw mut byte).cast(), 1, libc::MSG_PEEK) };
            if n < 0 { Err(io::Error::last_os_error()) } else { Ok(n) }
        });
        match peeked {
            Ok(0) => return Ok(None),
            Ok(_) => return Ok(Some(byte)),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
            Err(e) => return Err(e),
        }
    }
}
