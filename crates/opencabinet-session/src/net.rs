// SPDX-FileCopyrightText: 2026 OpenCabinet contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Hosting a session from the desktop and joining one (RFC-0004 §6, §7).
//!
//! The host listens on its network and makes a certificate of its own for
//! the session. The invitation carries the host's address, a secret and
//! the certificate's fingerprint: whoever joins checks the host's
//! certificate against that fingerprint, so the connection is encrypted
//! with TLS and no certificate authority is needed, and the host admits
//! only who knows the secret.
//!
//! On the connection, frames carry a kind and a length. Whoever joins says
//! hello with the secret, the protocol's version and their name; the host
//! answers with the PDF and the session as it is, or with why it refuses;
//! from then on both send Automerge sync messages whenever they have
//! something to say, and a ping when they have had nothing to say for a
//! while, so a session server can tell who has gone.

use std::fmt;
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use automerge::sync::State;
use ring::digest::{SHA256, digest};
use ring::rand::{SecureRandom, SystemRandom};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{
    ClientConfig, ClientConnection, DigitallySignedStruct, ServerConfig, ServerConnection,
    SignatureScheme, StreamOwned,
};

use crate::Shared;

/// The name in the session's certificate.
const NAME: &str = "opencabinet-review";
/// The largest frame accepted: a PDF of drawings may be large.
pub(crate) const MAX_FRAME: u32 = 512 * 1024 * 1024;
/// The largest first frame accepted, before anyone has shown who they
/// are: a hello, or a request for a room, is small. Nobody unknown makes
/// a host or a server keep more than this.
pub(crate) const FIRST_FRAME: u32 = 1024;
/// The version of what is said on a connection. Whoever speaks another
/// one is refused with a message, instead of failing in a confusing way.
pub(crate) const PROTOCOL: u8 = 1;
/// How long a side that has had nothing to say waits before a ping.
const PING_EVERY: Duration = Duration::from_secs(20);
/// How long a read waits before the loop looks for something to send.
const TICK: Duration = Duration::from_millis(40);
/// The port a host listens on when it is free, so that a firewall rule
/// or a router can name it; another one otherwise.
pub const PORT: u16 = 47100;

/// The port a host tries first: [`PORT`], or the one in the
/// `OPENCABINET_SESSION_PORT` variable, where 0 is any free one. Tests run
/// side by side set 0: on Windows two hosts can listen on one port, one
/// on this computer's own address and one on every address, and a guest
/// would reach the wrong one.
fn first_port() -> u16 {
    std::env::var("OPENCABINET_SESSION_PORT")
        .ok()
        .and_then(|p| p.trim().parse().ok())
        .unwrap_or(PORT)
}
/// How long whoever joins waits for the host to answer at an address.
const KNOCK: Duration = Duration::from_secs(6);
/// How long joining may take before either side gives up: the whole
/// greeting, TLS included, not each read.
pub(crate) const GREETING: Duration = Duration::from_secs(30);

pub(crate) const HELLO: u8 = 1;
pub(crate) const WELCOME: u8 = 2;
pub(crate) const SYNC: u8 = 3;
/// Asks a session server for a room of its own (see `server`).
pub(crate) const CREATE: u8 = 4;
/// The server's answer: the room's secret.
pub(crate) const CREATED: u8 = 5;
/// Nothing to say, but still here.
pub(crate) const PING: u8 = 6;
/// Why the other side will not go on, as text; the connection then ends.
pub(crate) const REFUSED: u8 = 7;
/// Asks a session server whether it will take a room: the version, the
/// size of what [`CREATE`] will carry and, when the server asks for it,
/// its key for new rooms.
pub(crate) const OPEN: u8 = 8;
/// The server's yes to [`OPEN`]: send the room.
pub(crate) const GO: u8 = 9;

/// A hello: the secret, a zero byte, the protocol's version, the name.
/// The first Reviews sent the name right after the secret; a name never
/// starts with a zero byte, so the two are told apart.
pub(crate) fn hello_bytes(secret: [u8; 16], name: &str) -> Vec<u8> {
    let mut hello = secret.to_vec();
    hello.extend_from_slice(&[0, PROTOCOL]);
    hello.extend_from_slice(name.as_bytes());
    hello
}

/// The secret in a hello and the version it speaks; `None` for the
/// version when the hello is from before versions.
pub(crate) fn hello_parts(hello: &[u8]) -> Option<([u8; 16], Option<u8>)> {
    let secret: [u8; 16] = hello.get(..16)?.try_into().ok()?;
    let version = match hello.get(16..18) {
        Some([0, version]) => Some(*version),
        _ => None,
    };
    Some((secret, version))
}

/// What to tell someone who speaks `version`, when it is not this one.
pub(crate) fn wrong_version(version: Option<u8>) -> Option<String> {
    match version {
        Some(PROTOCOL) => None,
        Some(v) if v > PROTOCOL => Some(
            "This host or server runs an older OpenCabinet Review than yours: update it".into(),
        ),
        _ => Some(
            "This host or server runs a newer OpenCabinet Review than yours: update Review".into(),
        ),
    }
}

/// Whether two keys are equal, taking as long whatever they hold.
pub(crate) fn same_key(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

/// What someone needs to join a session.
///
/// Written `ocr1:<addresses>:<port>:<secret>:<fingerprint>`, the
/// addresses separated by commas: a computer may be on more than one
/// network, and whoever joins tries them all. An address is an IPv4
/// address or, for a session server, a name such as
/// `review.example.org`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invite {
    /// The host's addresses, the likeliest first.
    pub addresses: Vec<String>,
    /// The port the host listens on.
    pub port: u16,
    /// What proves the invitation.
    pub secret: [u8; 16],
    /// The SHA-256 of the host's certificate.
    pub fingerprint: [u8; 32],
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

fn unhex<const N: usize>(text: &str) -> Option<[u8; N]> {
    if text.len() != N * 2 {
        return None;
    }
    let mut out = [0; N];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

impl fmt::Display for Invite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "ocr1:{}:{}:{}:{}",
            self.addresses.join(","),
            self.port,
            hex(&self.secret),
            hex(&self.fingerprint)
        )
    }
}

impl FromStr for Invite {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let bad = || "This is not an invitation to a review session".to_owned();
        let parts: Vec<&str> = text.trim().split(':').collect();
        let [tag, addresses, port, secret, fingerprint] = parts[..] else {
            return Err(bad());
        };
        if tag != "ocr1" {
            return Err(bad());
        }
        let addresses: Vec<String> = addresses.split(',').map(|a| a.trim().to_owned()).collect();
        if !addresses.iter().all(|a| is_address(a)) {
            return Err(bad());
        }
        let port: u16 = port.parse().map_err(|_| bad())?;
        if addresses.is_empty() || port == 0 {
            return Err(bad());
        }
        Ok(Self {
            addresses,
            port,
            secret: unhex(secret).ok_or_else(bad)?,
            fingerprint: unhex(fingerprint).ok_or_else(bad)?,
        })
    }
}

/// Whether `text` can be an address in an invitation: an IPv4 address or
/// a host name.
pub(crate) fn is_address(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 253
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        && !text.starts_with(['.', '-'])
}

/// What a participant shares with the connections that keep it in step.
#[derive(Clone, Debug)]
pub struct Link {
    /// The participant's copy of the session.
    pub shared: Arc<Mutex<Shared>>,
    /// Bumped whenever someone else's change arrives.
    pub changed: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    /// How many connections to a host this participant has open.
    live: Arc<AtomicUsize>,
}

impl Link {
    pub(crate) fn new(shared: Shared) -> Self {
        Self {
            shared: Arc::new(Mutex::new(shared)),
            changed: Arc::new(AtomicU64::new(0)),
            stop: Arc::new(AtomicBool::new(false)),
            live: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// How many connections to a host are open.
    #[must_use]
    pub fn connections(&self) -> usize {
        self.live.load(Ordering::SeqCst)
    }

    /// Ends every connection of this participant.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    /// Whether the session has ended here.
    #[must_use]
    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }
}

pub(crate) fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// The addresses this computer is reached at on its networks, the one it
/// reaches the internet through first; the loopback address when it has
/// none.
#[must_use]
pub fn local_addresses() -> Vec<Ipv4Addr> {
    // Connecting a UDP socket sends nothing; it only picks the address.
    let routed = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .and_then(|socket| {
            socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9))?;
            socket.local_addr()
        })
        .ok()
        .and_then(|a| match a.ip() {
            IpAddr::V4(ip) => Some(ip),
            IpAddr::V6(_) => None,
        });
    // The computer's own name resolves to the addresses of every network
    // it is on.
    let name = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_default();
    let named = (name.as_str(), 0)
        .to_socket_addrs()
        .into_iter()
        .flatten()
        .filter_map(|a| match a.ip() {
            IpAddr::V4(ip) => Some(ip),
            IpAddr::V6(_) => None,
        });
    let mut addresses: Vec<Ipv4Addr> = Vec::new();
    for ip in routed.into_iter().chain(named) {
        let usable = !ip.is_loopback() && !ip.is_link_local() && !ip.is_unspecified();
        if usable && !addresses.contains(&ip) {
            addresses.push(ip);
        }
    }
    if addresses.is_empty() {
        addresses.push(Ipv4Addr::LOCALHOST);
    }
    addresses
}

/// A session hosted from this computer.
#[derive(Debug)]
pub struct Host {
    /// The invitation to send to who joins.
    pub invite: Invite,
    /// This participant's copy and its connections.
    pub link: Link,
    /// Set to stop listening and drop who joined here, while the copy
    /// stays in step through other connections.
    close: Arc<AtomicBool>,
}

impl Host {
    /// Hosts `shared`, with `pdf` the drawing everyone reviews, on this
    /// computer's network.
    ///
    /// # Errors
    /// When the computer cannot listen or make its certificate.
    pub fn start(shared: Shared, pdf: Arc<Vec<u8>>) -> Result<Self, String> {
        Self::start_on(
            shared,
            pdf,
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            &local_addresses(),
        )
    }

    /// Hosts on `bind`, telling who joins to come to one of `shown`.
    ///
    /// # Errors
    /// When the computer cannot listen or make its certificate.
    pub fn start_on(
        shared: Shared,
        pdf: Arc<Vec<u8>>,
        bind: IpAddr,
        shown: &[Ipv4Addr],
    ) -> Result<Self, String> {
        Self::start_with(Link::new(shared), pdf, bind, shown)
    }

    /// Hosts the copy `link` already holds, as when a session is handed
    /// over to this participant.
    ///
    /// # Errors
    /// When the computer cannot listen or make its certificate.
    pub fn start_with(
        link: Link,
        pdf: Arc<Vec<u8>>,
        bind: IpAddr,
        shown: &[Ipv4Addr],
    ) -> Result<Self, String> {
        let certified = rcgen::generate_simple_self_signed(vec![NAME.to_owned()])
            .map_err(|e| format!("Cannot make the session's certificate: {e}"))?;
        let certificate = certified.cert.der().clone();
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            certified.signing_key.serialize_der(),
        ));
        let mut fingerprint = [0; 32];
        fingerprint.copy_from_slice(digest(&SHA256, &certificate).as_ref());
        let mut secret = [0; 16];
        SystemRandom::new()
            .fill(&mut secret)
            .map_err(|_| "Cannot make the invitation's secret".to_owned())?;
        let config = ServerConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?
            .with_no_client_auth()
            .with_single_cert(vec![certificate], key)
            .map_err(|e| e.to_string())?;
        let config = Arc::new(config);
        let listener = TcpListener::bind((bind, first_port()))
            .or_else(|_| TcpListener::bind((bind, 0)))
            .map_err(|e| format!("Cannot listen: {e}"))?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let close = Arc::new(AtomicBool::new(false));
        let accepting = link.clone();
        let closing = Arc::clone(&close);
        thread::spawn(move || {
            while !accepting.stopped() && !closing.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let link = accepting.clone();
                        let config = Arc::clone(&config);
                        let pdf = Arc::clone(&pdf);
                        let closing = Arc::clone(&closing);
                        thread::spawn(move || {
                            let _ = admit(stream, &config, &pdf, secret, &link, &closing);
                        });
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => thread::sleep(TICK),
                    Err(_) => thread::sleep(TICK),
                }
            }
        });
        Ok(Self {
            invite: Invite {
                addresses: shown.iter().map(ToString::to_string).collect(),
                port,
                secret,
                fingerprint,
            },
            link,
            close,
        })
    }

    /// Stops listening and drops who joined here; the copy is kept.
    pub fn close(&self) {
        self.close.store(true, Ordering::SeqCst);
    }
}

/// Lets someone in when they know the secret, then keeps them in step.
fn admit(
    stream: TcpStream,
    config: &Arc<ServerConfig>,
    pdf: &[u8],
    secret: [u8; 16],
    link: &Link,
    until: &AtomicBool,
) -> Result<(), String> {
    // On Windows a connection accepted from a listener that does not
    // block does not block either: sending the PDF across a network would
    // stop at the first full buffer and drop who is joining.
    stream.set_nonblocking(false).map_err(|e| e.to_string())?;
    stream.set_nodelay(true).ok();
    let connection = ServerConnection::new(Arc::clone(config)).map_err(|e| e.to_string())?;
    let mut tls = StreamOwned::new(connection, stream);
    // Who does not say hello in time, or says too much, is not waited for.
    let mut frames = Frames::limited(FIRST_FRAME);
    let (kind, hello) = frames.read_until(&mut tls, Instant::now() + GREETING)?;
    let (given, version) = hello_parts(&hello)
        .filter(|_| kind == HELLO)
        .ok_or("not invited")?;
    if !same_key(&given, &secret) {
        return Err("not invited".into());
    }
    // A Review from before versions speaks this one.
    if let Some(why) = wrong_version(version.or(Some(PROTOCOL))) {
        let _ = write_frame(&mut tls, REFUSED, why.as_bytes());
        return Err(why);
    }
    frames.set_limit(MAX_FRAME);
    let session = link
        .shared
        .lock()
        .map_err(|_| "the session is gone")?
        .save();
    let mut welcome = u32::try_from(pdf.len())
        .map_err(|_| "the PDF is too large")?
        .to_be_bytes()
        .to_vec();
    welcome.extend_from_slice(pdf);
    welcome.extend_from_slice(&session);
    write_frame(&mut tls, WELCOME, &welcome)?;
    keep_in_step(tls, frames, link, until, None)
}

/// The PDF and the session's bytes in a welcome.
pub(crate) fn welcome_parts(welcome: &[u8]) -> Result<(&[u8], &[u8]), String> {
    let length: [u8; 4] = welcome
        .get(..4)
        .and_then(|b| b.try_into().ok())
        .ok_or("The host did not let you in")?;
    let length = usize::try_from(u32::from_be_bytes(length)).map_err(|e| e.to_string())?;
    let pdf = welcome
        .get(4..4 + length)
        .ok_or("The host sent a broken drawing")?;
    Ok((pdf, &welcome[4 + length..]))
}

/// A PDF and a session's bytes, as a welcome carries them.
pub(crate) fn welcome_bytes(pdf: &[u8], session: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = u32::try_from(pdf.len())
        .map_err(|_| "the PDF is too large")?
        .to_be_bytes()
        .to_vec();
    out.extend_from_slice(pdf);
    out.extend_from_slice(session);
    Ok(out)
}

/// A TLS connection to the host at one of `addresses`, whose certificate
/// must have `fingerprint`.
pub(crate) fn connect(
    addresses: &[String],
    port: u16,
    fingerprint: [u8; 32],
) -> Result<(StreamOwned<ClientConnection, TcpStream>, SocketAddr), String> {
    let config = ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Pinned {
            fingerprint,
            provider: provider(),
        }))
        .with_no_client_auth();
    let (stream, address) = knock(addresses, port)?;
    stream.set_nodelay(true).ok();
    stream
        .set_read_timeout(Some(GREETING))
        .map_err(|e| e.to_string())?;
    let server = ServerName::try_from(NAME).map_err(|e| e.to_string())?;
    let connection = ClientConnection::new(Arc::new(config), server).map_err(|e| e.to_string())?;
    Ok((StreamOwned::new(connection, stream), address))
}

/// Keeps `link` in step through `tls` until either side leaves; then, if
/// no other connection is open and the session did not move to another
/// host than `via`, the session has ended here.
pub(crate) fn stay(
    tls: StreamOwned<ClientConnection, TcpStream>,
    frames: Frames,
    link: Link,
    via: String,
) {
    link.live.fetch_add(1, Ordering::SeqCst);
    thread::spawn(move || {
        let never = AtomicBool::new(false);
        let _ = keep_in_step(tls, frames, &link, &never, None);
        let left = link.live.fetch_sub(1, Ordering::SeqCst) - 1;
        // While the session is being handed over, a host that goes away
        // is the old one: the copy waits for the new host instead of
        // ending. Otherwise the old host's last guest connection closing
        // at that moment ended the session for whoever was handing it on.
        let (moved, handing) = link
            .shared
            .lock()
            .map_or((None, false), |s| (s.moved_to(), s.handing_over()));
        if left == 0 && !handing && moved.is_none_or(|to| to == via) {
            link.stop();
        }
    });
}

/// A session joined from this computer.
#[derive(Debug)]
pub struct Guest {
    /// This participant's copy and its connection.
    pub link: Link,
    /// The drawing everyone reviews, as the host sent it.
    pub pdf: Vec<u8>,
}

impl Guest {
    /// Joins the session `invite` names, as `name`.
    ///
    /// # Errors
    /// A message for the user when the invitation is wrong, the host
    /// cannot be reached, or the host is not who the invitation says.
    pub fn join(invite: &str, name: &str) -> Result<Self, String> {
        let (tls, frames, welcome) = greet(invite, name)?;
        let (pdf, session) = welcome_parts(&welcome)?;
        let shared = Shared::join(session, name)?;
        let link = Link::new(shared);
        let pdf = pdf.to_vec();
        stay(tls, frames, link.clone(), invite.trim().to_owned());
        Ok(Self { link, pdf })
    }

    /// Connects `link`, already in the session, to the host `invite`
    /// names, as when the session moved to another host. The copy it has
    /// is kept: the host and it bring each other up to date.
    ///
    /// # Errors
    /// As [`Guest::join`].
    pub fn rejoin(invite: &str, link: &Link, name: &str) -> Result<(), String> {
        let (tls, frames, _) = greet(invite, name)?;
        stay(tls, frames, link.clone(), invite.trim().to_owned());
        Ok(())
    }
}

/// A connection to a host, how far it was read, and the host's welcome.
type Greeted = (StreamOwned<ClientConnection, TcpStream>, Frames, Vec<u8>);

/// Says hello to the host `invite` names, as `name`; the connection, and
/// the welcome.
fn greet(invite: &str, name: &str) -> Result<Greeted, String> {
    let invite: Invite = invite.parse()?;
    let (mut tls, address) = connect(&invite.addresses, invite.port, invite.fingerprint)?;
    write_frame(&mut tls, HELLO, &hello_bytes(invite.secret, name))
        .map_err(|e| format!("The host did not answer as expected: {e}"))?;
    let mut frames = Frames::default();
    let (kind, welcome) = frames.read_blocking(&mut tls).map_err(|e| {
        format!("The host at {address} closed the connection while letting you in: {e}")
    })?;
    if kind == REFUSED {
        return Err(refusal(&welcome));
    }
    if kind != WELCOME {
        return Err("The host did not let you in".into());
    }
    Ok((tls, frames, welcome))
}

/// The message in a refusal, for the user.
pub(crate) fn refusal(body: &[u8]) -> String {
    let why = String::from_utf8_lossy(body);
    let why = why.trim();
    if why.is_empty() {
        "The host did not let you in".into()
    } else {
        why.chars().take(300).collect()
    }
}

/// Tries every address of the invitation at once, and keeps the first
/// that answers.
fn knock(addresses: &[String], port: u16) -> Result<(TcpStream, SocketAddr), String> {
    let (answered, answers) = mpsc::channel();
    for name in addresses {
        let name = name.clone();
        let answered = answered.clone();
        thread::spawn(move || {
            // A name is looked up here, away from the others.
            let found = (name.as_str(), port)
                .to_socket_addrs()
                .ok()
                .and_then(|mut all| all.find(SocketAddr::is_ipv4));
            let Some(address) = found else {
                let unknown = std::io::Error::new(ErrorKind::NotFound, "unknown name");
                let _ = answered.send((
                    SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port),
                    Err(unknown),
                ));
                return;
            };
            let _ = answered.send((address, TcpStream::connect_timeout(&address, KNOCK)));
        });
    }
    drop(answered);
    let mut failures = Vec::new();
    for (address, result) in answers {
        match result {
            Ok(stream) => return Ok((stream, address)),
            Err(e) => failures.push(format!("{address}: {e}")),
        }
    }
    Err(format!(
        "Cannot reach the host ({}). Check that both computers are on the same network, and that the host let OpenCabinet Review through the Windows firewall (Session panel, on the host).",
        failures.join("; ")
    ))
}

/// Accepts the host's certificate only when it is the one the invitation
/// names.
#[derive(Debug)]
pub(crate) struct Pinned {
    fingerprint: [u8; 32],
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if digest(&SHA256, end_entity).as_ref() == self.fingerprint {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General(
                "the host is not the one in the invitation".into(),
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Frames read so far from a connection, and the bytes of the next one.
pub(crate) struct Frames {
    buffer: Vec<u8>,
    /// The largest frame taken; a larger one ends the connection.
    limit: u32,
    /// Whether bytes arrived since [`Frames::heard`] was last asked.
    arrived: bool,
}

impl Default for Frames {
    fn default() -> Self {
        Self::limited(MAX_FRAME)
    }
}

impl Frames {
    /// Frames of at most `limit` bytes.
    pub(crate) fn limited(limit: u32) -> Self {
        Self {
            buffer: Vec::new(),
            limit,
            arrived: false,
        }
    }

    /// Whether anything arrived since this was last asked.
    pub(crate) fn heard(&mut self) -> bool {
        std::mem::take(&mut self.arrived)
    }

    /// Takes frames of at most `limit` bytes from now on.
    pub(crate) fn set_limit(&mut self, limit: u32) {
        self.limit = limit;
    }

    /// The next whole frame in the buffer, if one has arrived.
    pub(crate) fn next(&mut self) -> Result<Option<(u8, Vec<u8>)>, String> {
        if self.buffer.len() < 5 {
            return Ok(None);
        }
        let length = u32::from_be_bytes([
            self.buffer[1],
            self.buffer[2],
            self.buffer[3],
            self.buffer[4],
        ]);
        if length > self.limit {
            return Err("a frame is too large".into());
        }
        let end = 5 + usize::try_from(length).map_err(|e| e.to_string())?;
        if self.buffer.len() < end {
            return Ok(None);
        }
        let kind = self.buffer[0];
        // A frame that is all the buffer holds, as a large one usually is,
        // becomes the body where it lies: no copy, and the buffer does not
        // keep its size afterwards.
        let body = if self.buffer.len() == end {
            let mut body = std::mem::take(&mut self.buffer);
            body.drain(..5);
            body
        } else {
            let body = self.buffer[5..end].to_vec();
            self.buffer.drain(..end);
            body
        };
        Ok(Some((kind, body)))
    }

    /// Reads what has arrived, waiting at most the socket's timeout; false
    /// when the connection closed.
    pub(crate) fn fill(&mut self, stream: &mut impl Read) -> Result<bool, String> {
        let mut chunk = [0; 16 * 1024];
        match stream.read(&mut chunk) {
            Ok(0) => Ok(false),
            Ok(n) => {
                self.buffer.extend_from_slice(&chunk[..n]);
                self.arrived = true;
                Ok(true)
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => Ok(true),
            Err(e) => Err(e.to_string()),
        }
    }

    /// Waits for the next whole frame until `deadline`, however the data
    /// trickles in; the TLS handshake, when it is still to come, counts.
    pub(crate) fn read_until<C, S>(
        &mut self,
        tls: &mut StreamOwned<C, TcpStream>,
        deadline: Instant,
    ) -> Result<(u8, Vec<u8>), String>
    where
        C: std::ops::DerefMut<Target = rustls::ConnectionCommon<S>>,
        S: rustls::SideData,
    {
        let mut chunk = vec![0; 16 * 1024];
        loop {
            if let Some(frame) = self.next()? {
                return Ok(frame);
            }
            let left = deadline
                .checked_duration_since(Instant::now())
                .filter(|left| !left.is_zero())
                .ok_or("the other side took too long")?;
            tls.sock
                .set_read_timeout(Some(left))
                .map_err(|e| e.to_string())?;
            match tls.read(&mut chunk) {
                Ok(0) => return Err("the connection closed".into()),
                Ok(n) => self.buffer.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(e) => return Err(e.to_string()),
            }
        }
    }

    /// Waits for the next whole frame, as long as data keeps arriving.
    pub(crate) fn read_blocking(
        &mut self,
        stream: &mut impl Read,
    ) -> Result<(u8, Vec<u8>), String> {
        let mut chunk = vec![0; 64 * 1024];
        loop {
            if let Some(frame) = self.next()? {
                return Ok(frame);
            }
            match stream.read(&mut chunk) {
                Ok(0) => return Err("the connection closed".into()),
                Ok(n) => self.buffer.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    return Err("the other side stopped answering".into());
                }
                Err(e) => return Err(e.to_string()),
            }
        }
    }
}

pub(crate) fn write_frame(stream: &mut impl Write, kind: u8, body: &[u8]) -> Result<(), String> {
    let length = u32::try_from(body.len()).map_err(|e| e.to_string())?;
    let mut frame = Vec::with_capacity(body.len() + 5);
    frame.push(kind);
    frame.extend_from_slice(&length.to_be_bytes());
    frame.extend_from_slice(body);
    stream.write_all(&frame).map_err(|e| e.to_string())?;
    stream.flush().map_err(|e| e.to_string())
}

/// Sends what this side has to say and takes in what the other says,
/// until either side leaves, or, with `idle`, until the other side has
/// said nothing, not even a ping, for that long.
pub(crate) fn keep_in_step<C, S>(
    mut tls: StreamOwned<C, TcpStream>,
    mut frames: Frames,
    link: &Link,
    until: &AtomicBool,
    idle: Option<Duration>,
) -> Result<(), String>
where
    C: std::ops::DerefMut<Target = rustls::ConnectionCommon<S>>,
    S: rustls::SideData,
{
    tls.sock
        .set_read_timeout(Some(TICK))
        .map_err(|e| e.to_string())?;
    let mut state = State::new();
    let (mut said, mut heard) = (Instant::now(), Instant::now());
    while !link.stopped() && !until.load(Ordering::SeqCst) {
        let outgoing = link
            .shared
            .lock()
            .map_err(|_| "the session is gone")?
            .outgoing(&mut state);
        if let Some(message) = outgoing {
            write_frame(&mut tls, SYNC, &message)?;
            said = Instant::now();
        } else if said.elapsed() >= PING_EVERY {
            write_frame(&mut tls, PING, &[])?;
            said = Instant::now();
        }
        if !frames.fill(&mut tls)? {
            return Ok(());
        }
        if frames.heard() {
            heard = Instant::now();
        }
        if idle.is_some_and(|idle| heard.elapsed() > idle) {
            return Err("the other side went silent".into());
        }
        while let Some((kind, body)) = frames.next()? {
            if kind != SYNC {
                continue;
            }
            let changed = link
                .shared
                .lock()
                .map_err(|_| "the session is gone")?
                .incoming(&mut state, &body)?;
            if changed {
                link.changed.fetch_add(1, Ordering::SeqCst);
            }
        }
    }
    // Say goodbye properly, so the other side knows this was on purpose.
    tls.conn.send_close_notify();
    let _ = tls.conn.complete_io(&mut tls.sock);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hello_says_its_version_and_older_ones_are_told_apart() {
        let hello = hello_bytes([3; 16], "María");
        assert_eq!(hello_parts(&hello), Some(([3; 16], Some(PROTOCOL))));
        // The first Reviews sent the name right after the secret.
        let mut old = vec![3; 16];
        old.extend_from_slice("María".as_bytes());
        assert_eq!(hello_parts(&old), Some(([3; 16], None)));
        assert_eq!(hello_parts(&[3; 15]), None);
        assert!(wrong_version(Some(PROTOCOL)).is_none());
        assert!(wrong_version(Some(PROTOCOL + 1)).unwrap().contains("older"));
        assert!(wrong_version(None).unwrap().contains("newer"));
        assert!(same_key(&[1, 2], &[1, 2]));
        assert!(!same_key(&[1, 2], &[1, 3]));
        assert!(!same_key(&[1, 2], &[1]));
    }

    #[test]
    fn frames_larger_than_the_limit_are_refused_before_they_arrive() {
        let mut frames = Frames::limited(8);
        frames.buffer.extend_from_slice(&[HELLO, 0, 0, 0, 9]);
        assert!(frames.next().is_err());
        let mut frames = Frames::limited(8);
        frames
            .buffer
            .extend_from_slice(&[SYNC, 0, 0, 0, 2, 7, 8, PING, 0, 0]);
        assert_eq!(frames.next().unwrap(), Some((SYNC, vec![7, 8])));
        assert_eq!(frames.next().unwrap(), None);
        frames.buffer.extend_from_slice(&[0, 0]);
        // The last frame becomes the body where it lies.
        assert_eq!(frames.next().unwrap(), Some((PING, vec![])));
        assert_eq!(frames.buffer.capacity(), 0);
    }

    #[test]
    fn an_invitation_is_written_and_read_back() {
        let invite = Invite {
            addresses: vec!["192.168.1.20".into(), "10.0.0.5".into()],
            port: 52000,
            secret: [7; 16],
            fingerprint: [0xab; 32],
        };
        let text = invite.to_string();
        assert!(text.starts_with("ocr1:192.168.1.20,10.0.0.5:52000:0707"));
        assert_eq!(text.parse::<Invite>().unwrap(), invite);
        // One address, as the first invitations were written.
        let one = text.replacen(",10.0.0.5", "", 1);
        assert_eq!(one.parse::<Invite>().unwrap().addresses.len(), 1);
        assert!("hello".parse::<Invite>().is_err());
        assert!("ocr1:1.2.3.4:1:00:00".parse::<Invite>().is_err());
        // A session server is named, not numbered.
        let named = text.replacen("192.168.1.20,10.0.0.5", "review.example.org", 1);
        assert_eq!(
            named.parse::<Invite>().unwrap().addresses,
            ["review.example.org"]
        );
        assert!(
            text.replacen("192.168.1.20", "bad name!", 1)
                .parse::<Invite>()
                .is_err()
        );
        assert!(
            text.replacen(":52000:", ":0:", 1)
                .parse::<Invite>()
                .is_err()
        );
    }

    #[test]
    fn this_computer_has_an_address() {
        let addresses = local_addresses();
        assert_ne!(addresses.len(), 0);
        assert!(addresses.iter().all(|a| !a.is_link_local()));
    }
}
