// SPDX-FileCopyrightText: 2026 OpenCabinet contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Sessions held by a server instead of a desktop (RFC-0004 §7), so people
//! in different offices can review together.
//!
//! A server keeps rooms. Whoever starts a session first asks the server
//! whether it will take one, with the protocol's version, the size of the
//! room and, when the server asks for one, its key for new rooms; only on
//! its yes does it send the PDF and the session as they are, and get back
//! the room's secret. The invitation is then an ordinary one, with the
//! server's address and the fingerprint of its certificate, and whoever
//! joins does so exactly as with a desktop host. The server holds a copy
//! of each room only to pass changes on; it is not a person in the
//! session.
//!
//! Nobody unknown makes the server keep more than a small first frame for
//! a short while: the greeting has a deadline as a whole, the number of
//! connections and the memory rooms take are capped, and a member who has
//! said nothing for a while is let go, so a room nobody is really in
//! empties and is dropped.
//!
//! The server's certificate and its key for new rooms are kept on its
//! disk, so its fingerprint, and the server address people type, stay the
//! same between runs.

use std::collections::HashMap;
use std::fmt;
use std::io::{ErrorKind, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use ring::digest::{SHA256, digest};
use ring::rand::{SecureRandom, SystemRandom};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};

use crate::net::{
    CREATE, CREATED, FIRST_FRAME, Frames, GO, GREETING, HELLO, MAX_FRAME, OPEN, PROTOCOL, REFUSED,
    WELCOME, connect, hello_parts, hex, is_address, keep_in_step, provider, refusal, same_key,
    stay, welcome_bytes, welcome_parts, write_frame, wrong_version,
};
use crate::{Invite, Link, Shared};

/// How long a room nobody is in is kept.
const EMPTY_ROOM: Duration = Duration::from_hours(1);
/// The most rooms a server keeps at once.
const MAX_ROOMS: usize = 1000;
/// How often the server looks for new connections and old rooms.
const TICK: Duration = Duration::from_millis(40);
/// How long a member may say nothing, not even the ping Review sends
/// every 20 seconds, before the server lets them go.
const SILENCE: Duration = Duration::from_secs(90);
/// How long a write may wait for the other side to take what is sent.
const STUCK: Duration = Duration::from_secs(60);

/// Where a session server is: written `ocs1:<address>:<port>:<fingerprint>`,
/// or `ocs2:<address>:<port>:<fingerprint>:<key>` when it asks for a key
/// to start a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerAddress {
    /// Its name or IPv4 address.
    pub address: String,
    /// The port it listens on.
    pub port: u16,
    /// The SHA-256 of its certificate.
    pub fingerprint: [u8; 32],
    /// What it asks of whoever starts a session there, if anything.
    pub key: Option<[u8; 16]>,
}

impl fmt::Display for ServerAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let fingerprint = hex(&self.fingerprint);
        match self.key {
            Some(key) => write!(
                f,
                "ocs2:{}:{}:{fingerprint}:{}",
                self.address,
                self.port,
                hex(&key)
            ),
            None => write!(f, "ocs1:{}:{}:{fingerprint}", self.address, self.port),
        }
    }
}

/// `text`, in hex, as `N` bytes.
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

impl FromStr for ServerAddress {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let bad = || "This is not a session server's address (ocs2:…)".to_owned();
        let parts: Vec<&str> = text.trim().split(':').collect();
        let (address, port, fingerprint, key) = match parts[..] {
            ["ocs1", address, port, fingerprint] => (address, port, fingerprint, None),
            ["ocs2", address, port, fingerprint, key] => (
                address,
                port,
                fingerprint,
                Some(unhex(key).ok_or_else(bad)?),
            ),
            _ => return Err(bad()),
        };
        let port: u16 = port.parse().map_err(|_| bad())?;
        if !is_address(address) || port == 0 {
            return Err(bad());
        }
        Ok(Self {
            address: address.to_owned(),
            port,
            fingerprint: unhex(fingerprint).ok_or_else(bad)?,
            key,
        })
    }
}

/// Writes `bytes` to `path`, readable by this account only where the
/// system has such permissions.
fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    file.write_all(bytes)
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// A server's certificate and key.
#[derive(Clone, Debug)]
pub struct Identity {
    certificate: Vec<u8>,
    key: Vec<u8>,
}

impl Identity {
    /// A new certificate and key.
    ///
    /// # Errors
    /// When they cannot be made.
    pub fn new() -> Result<Self, String> {
        let certified = rcgen::generate_simple_self_signed(vec!["opencabinet-review".to_owned()])
            .map_err(|e| format!("Cannot make the server's certificate: {e}"))?;
        Ok(Self {
            certificate: certified.cert.der().to_vec(),
            key: certified.signing_key.serialize_der(),
        })
    }

    /// The certificate and key kept in `folder`, made and kept there the
    /// first time; the private key readable by this account only.
    ///
    /// # Errors
    /// When the folder cannot be read or written.
    pub fn kept_in(folder: &Path) -> Result<Self, String> {
        let (certificate, key) = (folder.join("certificate.der"), folder.join("key.der"));
        if let (Ok(certificate), Ok(key)) = (std::fs::read(&certificate), std::fs::read(&key)) {
            return Ok(Self { certificate, key });
        }
        let made = Self::new()?;
        std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
        write_private(&key, &made.key)?;
        std::fs::write(&certificate, &made.certificate).map_err(|e| e.to_string())?;
        Ok(made)
    }

    /// The SHA-256 of the certificate.
    #[must_use]
    pub fn fingerprint(&self) -> [u8; 32] {
        let mut out = [0; 32];
        out.copy_from_slice(digest(&SHA256, &self.certificate).as_ref());
        out
    }
}

/// A new key for starting sessions on a server.
///
/// # Errors
/// When there is no randomness.
pub fn new_room_key() -> Result<[u8; 16], String> {
    let mut key = [0; 16];
    SystemRandom::new()
        .fill(&mut key)
        .map_err(|_| "no randomness")?;
    Ok(key)
}

/// The key for starting sessions kept in `folder` (`room.key`), made and
/// kept there, readable by this account only, the first time.
///
/// # Errors
/// When the folder cannot be read or written.
pub fn room_key_kept_in(folder: &Path) -> Result<[u8; 16], String> {
    let path = folder.join("room.key");
    if let Ok(kept) = std::fs::read(&path) {
        return kept
            .try_into()
            .map_err(|_| format!("{} is damaged: delete it to make a new key", path.display()));
    }
    let key = new_room_key()?;
    std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
    write_private(&path, &key)?;
    Ok(key)
}

/// Where the server says what happens: a line at a time, without secrets.
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;

/// What a server allows.
#[derive(Clone)]
pub struct Settings {
    /// The key whoever starts a session must give; `None` lets anyone
    /// who reaches the server start one.
    pub room_key: Option<[u8; 16]>,
    /// The most connections open at once, members and greetings alike.
    pub max_connections: usize,
    /// The largest message taken from a member, and the largest room.
    pub max_message: u32,
    /// The most bytes rooms may hold together, those being sent included.
    pub max_memory: u64,
    /// Where it says what happens.
    pub log: Log,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            room_key: None,
            max_connections: 64,
            max_message: MAX_FRAME,
            max_memory: 1024 * 1024 * 1024,
            log: Arc::new(|_| {}),
        }
    }
}

impl fmt::Debug for Settings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Settings")
            .field("room_key", &self.room_key.map(|_| "…"))
            .field("max_connections", &self.max_connections)
            .field("max_message", &self.max_message)
            .field("max_memory", &self.max_memory)
            .finish_non_exhaustive()
    }
}

/// A session kept by the server.
struct Room {
    link: Link,
    pdf: Arc<Vec<u8>>,
    /// What it was counted as against [`Settings::max_memory`].
    bytes: u64,
    /// How many are in it, and since when it is empty.
    present: usize,
    empty_since: Instant,
    /// A name for the log that does not give the secret away.
    name: String,
}

impl fmt::Debug for Room {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Room")
            .field("name", &self.name)
            .field("present", &self.present)
            .finish_non_exhaustive()
    }
}

/// What a server keeps: its rooms, how much they hold, who is connected.
struct Kept {
    rooms: Mutex<Rooms>,
    connections: AtomicUsize,
    settings: Settings,
    stop: AtomicBool,
}

/// The rooms and the bytes counted for them and for those on their way.
#[derive(Default)]
struct Rooms {
    by_secret: HashMap<[u8; 16], Room>,
    bytes: u64,
}

impl Kept {
    fn log(&self, line: &str) {
        (self.settings.log)(line);
    }
}

/// A running session server.
pub struct Server {
    /// Where people reach it.
    pub address: ServerAddress,
    kept: Arc<Kept>,
}

impl fmt::Debug for Server {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Server")
            .field("address", &self.address)
            .finish_non_exhaustive()
    }
}

/// Lowers the count of connections when one ends, however it ends.
struct Counted(Arc<Kept>);

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.connections.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Server {
    /// Listens on `bind` with `identity` and the default [`Settings`],
    /// telling people to come to `address`, a name or IPv4 address others
    /// reach it at.
    ///
    /// # Errors
    /// When it cannot listen.
    pub fn start(bind: SocketAddr, address: &str, identity: &Identity) -> Result<Self, String> {
        Self::start_with(bind, address, identity, Settings::default())
    }

    /// As [`Server::start`], allowing what `settings` say.
    ///
    /// # Errors
    /// When it cannot listen.
    pub fn start_with(
        bind: SocketAddr,
        address: &str,
        identity: &Identity,
        settings: Settings,
    ) -> Result<Self, String> {
        if !is_address(address) {
            return Err(format!("{address} is not a name or an IPv4 address"));
        }
        let config = ServerConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(identity.certificate.clone())],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(identity.key.clone())),
            )
            .map_err(|e| e.to_string())?;
        let config = Arc::new(config);
        let listener = TcpListener::bind(bind).map_err(|e| format!("Cannot listen: {e}"))?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let key = settings.room_key;
        let kept = Arc::new(Kept {
            rooms: Mutex::default(),
            connections: AtomicUsize::new(0),
            settings,
            stop: AtomicBool::new(false),
        });
        let accepting = Arc::clone(&kept);
        thread::spawn(move || {
            while !accepting.stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, from)) => {
                        let open = accepting.connections.fetch_add(1, Ordering::SeqCst);
                        let counted = Counted(Arc::clone(&accepting));
                        if open >= accepting.settings.max_connections {
                            accepting.log(&format!("{from}: refused, already {open} connections"));
                            drop(stream);
                            continue;
                        }
                        let config = Arc::clone(&config);
                        thread::spawn(move || {
                            let kept = Arc::clone(&counted.0);
                            if let Err(why) = serve(stream, &config, &kept) {
                                kept.log(&format!("{from}: {why}"));
                            }
                            drop(counted);
                        });
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        forget_empty(&accepting);
                        thread::sleep(TICK);
                    }
                    Err(_) => thread::sleep(TICK),
                }
            }
        });
        Ok(Self {
            address: ServerAddress {
                address: address.to_owned(),
                port,
                fingerprint: identity.fingerprint(),
                key,
            },
            kept,
        })
    }

    /// How many rooms it keeps.
    #[must_use]
    pub fn rooms(&self) -> usize {
        self.kept.rooms.lock().map_or(0, |r| r.by_secret.len())
    }

    /// How many connections are open.
    #[must_use]
    pub fn connections(&self) -> usize {
        self.kept.connections.load(Ordering::SeqCst)
    }

    /// How many bytes its rooms hold, those on their way included.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.kept.rooms.lock().map_or(0, |r| r.bytes)
    }

    /// Stops listening and closes every room.
    pub fn stop(&self) {
        self.kept.stop.store(true, Ordering::SeqCst);
        if let Ok(rooms) = self.kept.rooms.lock() {
            for room in rooms.by_secret.values() {
                room.link.stop();
            }
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Drops the rooms nobody has been in for a while.
fn forget_empty(kept: &Kept) {
    let mut gone = Vec::new();
    if let Ok(mut rooms) = kept.rooms.lock() {
        let mut freed = 0;
        rooms.by_secret.retain(|_, room| {
            let keep = room.present > 0 || room.empty_since.elapsed() < EMPTY_ROOM;
            if !keep {
                room.link.stop();
                freed += room.bytes;
                gone.push(room.name.clone());
            }
            keep
        });
        rooms.bytes = rooms.bytes.saturating_sub(freed);
    }
    for name in gone {
        kept.log(&format!("room {name}: closed, empty for an hour"));
    }
}

/// A name for room `secret` in the log, from which the secret cannot be
/// worked out.
fn room_name(secret: &[u8; 16]) -> String {
    hex(&digest(&SHA256, secret).as_ref()[..4])
}

/// Says why to the other side, and gives it as the error.
fn refuse<T>(tls: &mut impl std::io::Write, why: &str) -> Result<T, String> {
    let _ = write_frame(tls, REFUSED, why.as_bytes());
    Err(format!("refused: {why}"))
}

/// Gives back `bytes` counted for a room that did not come to be.
fn release(kept: &Kept, bytes: u64) {
    if let Ok(mut rooms) = kept.rooms.lock() {
        rooms.bytes = rooms.bytes.saturating_sub(bytes);
    }
}

/// Lets a connection into its room, or makes it a new one, then keeps it
/// in step.
fn serve(stream: TcpStream, config: &Arc<ServerConfig>, kept: &Kept) -> Result<(), String> {
    stream.set_nonblocking(false).map_err(|e| e.to_string())?;
    stream.set_nodelay(true).ok();
    stream
        .set_write_timeout(Some(STUCK))
        .map_err(|e| e.to_string())?;
    let connection = ServerConnection::new(Arc::clone(config)).map_err(|e| e.to_string())?;
    let mut tls = StreamOwned::new(connection, stream);
    // Until it shows it was invited or may start a room, a connection
    // gets a small first frame, sent whole within the greeting's time.
    let mut frames = Frames::limited(FIRST_FRAME);
    let (kind, body) = frames.read_until(&mut tls, Instant::now() + GREETING)?;
    let (secret, link, name) = match kind {
        HELLO => {
            let (secret, version) = hello_parts(&body).ok_or("not invited")?;
            if let Some(why) = wrong_version(version) {
                return refuse(&mut tls, &why);
            }
            let (link, pdf, name, present) = {
                let mut rooms = kept.rooms.lock().map_err(|_| "the server stopped")?;
                let Some(room) = rooms.by_secret.get_mut(&secret) else {
                    drop(rooms);
                    return refuse(
                        &mut tls,
                        "This session has ended, or the invitation is wrong",
                    );
                };
                room.present += 1;
                (
                    room.link.clone(),
                    Arc::clone(&room.pdf),
                    room.name.clone(),
                    room.present,
                )
            };
            kept.log(&format!("room {name}: someone joined, {present} in it"));
            let welcome = link
                .shared
                .lock()
                .map_err(|_| "the room is gone".to_owned())
                .and_then(|mut shared| welcome_bytes(&pdf, &shared.save()));
            if let Err(e) = welcome.and_then(|w| write_frame(&mut tls, WELCOME, &w)) {
                leave(kept, secret);
                return Err(e);
            }
            (secret, link, name)
        }
        OPEN => {
            let (secret, link, name) = create(&mut tls, &mut frames, &body, kept)?;
            (secret, link, name)
        }
        _ => {
            return refuse(
                &mut tls,
                "Update OpenCabinet Review to start a session here",
            );
        }
    };
    frames.set_limit(kept.settings.max_message);
    let result = keep_in_step(tls, frames, &link, &kept.stop, Some(SILENCE));
    let present = leave(kept, secret);
    kept.log(&format!("room {name}: someone left, {present} in it"));
    // Closing Review without saying goodbye is leaving all the same.
    match result {
        Err(e) if e.contains("close_notify") => Ok(()),
        result => result,
    }
}

/// Makes a room for whoever asked with `open`, once the server can take
/// it: its secret, its link and its name for the log.
fn create(
    tls: &mut StreamOwned<ServerConnection, TcpStream>,
    frames: &mut Frames,
    open: &[u8],
    kept: &Kept,
) -> Result<([u8; 16], Link, String), String> {
    let Some((&version, rest)) = open.split_first() else {
        return refuse(tls, "Update OpenCabinet Review to start a session here");
    };
    if let Some(why) = wrong_version(Some(version)) {
        return refuse(tls, &why);
    }
    let size = rest
        .get(..4)
        .and_then(|s| s.try_into().ok())
        .map(u32::from_be_bytes)
        .ok_or("a broken request for a room")?;
    if let Some(key) = kept.settings.room_key
        && !rest.get(4..).is_some_and(|given| same_key(given, &key))
    {
        return refuse(
            tls,
            "This server asks for its key to start a session: paste its whole address (ocs2:…)",
        );
    }
    if size > kept.settings.max_message {
        let most = kept.settings.max_message / (1024 * 1024);
        return refuse(
            tls,
            &format!("This drawing is too large for this server, which takes up to {most} MB"),
        );
    }
    // The room is counted before it is sent, so those sending at once
    // cannot together take more than the server allows.
    let bytes = u64::from(size);
    {
        let mut rooms = kept.rooms.lock().map_err(|_| "the server stopped")?;
        if rooms.by_secret.len() >= MAX_ROOMS || rooms.bytes + bytes > kept.settings.max_memory {
            drop(rooms);
            return refuse(tls, "This server is full: try again later");
        }
        rooms.bytes += bytes;
    }
    let made = receive(tls, frames, size, kept);
    if made.is_err() {
        release(kept, bytes);
    }
    made
}

/// Takes the room announced as `size` bytes and keeps it.
fn receive(
    tls: &mut StreamOwned<ServerConnection, TcpStream>,
    frames: &mut Frames,
    size: u32,
    kept: &Kept,
) -> Result<([u8; 16], Link, String), String> {
    write_frame(tls, GO, &[])?;
    frames.set_limit(size);
    tls.sock
        .set_read_timeout(Some(GREETING))
        .map_err(|e| e.to_string())?;
    let (kind, mut body) = frames.read_blocking(tls)?;
    if kind != CREATE || body.len() != size as usize {
        return Err("a room other than the one announced".into());
    }
    let (pdf, session) = welcome_parts(&body)?;
    let (length, shared) = (pdf.len(), Shared::relay(session)?);
    // The PDF stays where it arrived: no second copy of a large drawing.
    body.truncate(4 + length);
    body.drain(..4);
    body.shrink_to_fit();
    let secret = new_room_key()?;
    let name = room_name(&secret);
    let link = Link::new(shared);
    let rooms_now = {
        let mut rooms = kept.rooms.lock().map_err(|_| "the server stopped")?;
        rooms.by_secret.insert(
            secret,
            Room {
                link: link.clone(),
                pdf: Arc::new(body),
                bytes: u64::from(size),
                present: 1,
                empty_since: Instant::now(),
                name: name.clone(),
            },
        );
        rooms.by_secret.len()
    };
    kept.log(&format!(
        "room {name}: started, {:.1} MB, {rooms_now} rooms",
        f64::from(size) / 1_048_576.0
    ));
    if let Err(e) = write_frame(tls, CREATED, &secret) {
        leave(kept, secret);
        return Err(e);
    }
    Ok((secret, link, name))
}

/// One fewer is in room `secret`; how many are left.
fn leave(kept: &Kept, secret: [u8; 16]) -> usize {
    if let Ok(mut rooms) = kept.rooms.lock()
        && let Some(room) = rooms.by_secret.get_mut(&secret)
    {
        room.present = room.present.saturating_sub(1);
        if room.present == 0 {
            room.empty_since = Instant::now();
        }
        return room.present;
    }
    0
}

/// Starts a session on the server at `server` with `shared` and `pdf`;
/// this participant's copy and the invitation to send.
///
/// # Errors
/// A message for the user when the address is wrong, the server cannot be
/// reached or is not who the address says, or it refuses.
pub fn start_on_server(server: &str, shared: Shared, pdf: &[u8]) -> Result<(Link, Invite), String> {
    let server: ServerAddress = server.parse()?;
    let (mut tls, _) = connect(
        std::slice::from_ref(&server.address),
        server.port,
        server.fingerprint,
    )
    .map_err(|e| e.replace("the host", "the server"))?;
    let link = Link::new(shared);
    let session = link
        .shared
        .lock()
        .map_err(|_| "the session is gone")?
        .save();
    let room = welcome_bytes(pdf, &session)?;
    let size = u32::try_from(room.len()).map_err(|_| "This drawing is too large to share")?;
    let mut open = vec![PROTOCOL];
    open.extend_from_slice(&size.to_be_bytes());
    if let Some(key) = server.key {
        open.extend_from_slice(&key);
    }
    write_frame(&mut tls, OPEN, &open)?;
    let mut frames = Frames::default();
    let answer = |frames: &mut Frames, tls: &mut _, wanted: u8| {
        let (kind, body) = frames
            .read_blocking(tls)
            .map_err(|e| format!("The server did not start the session: {e}"))?;
        match kind {
            REFUSED => {
                Err(refusal(&body).replace("The host did not let you in", "The server refused"))
            }
            kind if kind == wanted => Ok(body),
            _ => Err("The server did not start the session".to_owned()),
        }
    };
    answer(&mut frames, &mut tls, GO)?;
    write_frame(&mut tls, CREATE, &room)?;
    drop(room);
    let body = answer(&mut frames, &mut tls, CREATED)?;
    let secret: [u8; 16] = body
        .get(..16)
        .and_then(|s| s.try_into().ok())
        .ok_or("The server did not start the session")?;
    let invite = Invite {
        addresses: vec![server.address],
        port: server.port,
        secret,
        fingerprint: server.fingerprint,
    };
    stay(tls, frames, link.clone(), invite.to_string());
    Ok((link, invite))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_address_is_written_and_read_back() {
        let address = ServerAddress {
            address: "review.example.org".into(),
            port: 47100,
            fingerprint: [0xcd; 32],
            key: None,
        };
        let text = address.to_string();
        assert!(text.starts_with("ocs1:review.example.org:47100:cdcd"));
        assert_eq!(text.parse::<ServerAddress>().unwrap(), address);
        assert!("ocr1:a:1:00".parse::<ServerAddress>().is_err());
        assert!(
            text.replacen(":47100:", ":0:", 1)
                .parse::<ServerAddress>()
                .is_err()
        );
        // With a key, the address carries it.
        let keyed = ServerAddress {
            key: Some([0x5a; 16]),
            ..address
        };
        let text = keyed.to_string();
        assert!(text.starts_with("ocs2:review.example.org:47100:cdcd"));
        assert!(text.ends_with(":5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a"));
        assert_eq!(text.parse::<ServerAddress>().unwrap(), keyed);
        assert!(format!("{text}0").parse::<ServerAddress>().is_err());
        assert!(
            text.replacen("ocs2", "ocs1", 1)
                .parse::<ServerAddress>()
                .is_err()
        );
    }

    #[test]
    fn an_identity_is_kept_between_runs() {
        let folder = std::env::temp_dir().join(format!("oc-server-{}", std::process::id()));
        let first = Identity::kept_in(&folder).unwrap();
        let again = Identity::kept_in(&folder).unwrap();
        assert_eq!(first.fingerprint(), again.fingerprint());
        let key = room_key_kept_in(&folder).unwrap();
        assert_eq!(room_key_kept_in(&folder).unwrap(), key);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            for private in ["key.der", "room.key"] {
                let mode = std::fs::metadata(folder.join(private))
                    .unwrap()
                    .permissions()
                    .mode();
                assert_eq!(mode & 0o077, 0, "{private} is readable by others");
            }
        }
        std::fs::remove_dir_all(&folder).ok();
    }
}
