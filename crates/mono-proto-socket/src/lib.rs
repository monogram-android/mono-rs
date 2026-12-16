#![forbid(unsafe_code)]
pub(crate) mod proxy;
pub use crate::proxy::tls::https_get;
pub mod tcp;

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use crate::proxy::{http::http_connect, socks5::socks5_connect, tls::TlsStream};
use mono_proto_transport::{
    Connection, Error as TransportError, ObfuscatedProtocol, ObfuscatedStream,
};
use thiserror::Error;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProxyKind {
    Socks5,
    Http,
    Https,
    Mtproto,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransportMode {
    PaddedIntermediate,
    Http,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TransportConfig {
    pub proxy: Option<ProxyConfig>,
    pub mode: TransportMode,
    pub try_ipv6: bool,
    pub prefer_ipv6: bool,
}

impl Default for TransportConfig {
    fn default() -> Self {
        Self {
            proxy: None,
            mode: TransportMode::PaddedIntermediate,
            try_ipv6: false,
            prefer_ipv6: false,
        }
    }
}
#[derive(Clone, Eq, PartialEq)]
pub struct ProxyConfig {
    pub kind: ProxyKind,
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
    pub secret: Option<[u8; 16]>,
    pub fake_tls_domain: Option<String>,
}

impl std::fmt::Debug for ProxyConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProxyConfig")
            .field("kind", &self.kind)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("credentials", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

impl ProxyConfig {
    /// `None` means no secret. Fake-TLS secrets (`ee` + key + domain) keep the
    /// 16-byte key and the SNI domain; `dd` secrets keep only the key.
    pub fn decode_mtproto_secret(
        bytes: &[u8],
    ) -> Result<Option<([u8; 16], Option<String>)>, ProxyError> {
        if bytes.is_empty() {
            return Ok(None);
        }
        if bytes.len() > 17 + 182 {
            return Err(ProxyError::InvalidConfig("invalid proxy secret"));
        }
        let (prefix, start) = match (bytes.len(), bytes.first().copied()) {
            (17.., Some(0xdd) | Some(0xee)) => (Some(bytes[0]), 1),
            _ => (None, 0),
        };
        let valid = match prefix {
            None => bytes.len() == 16,
            Some(0xdd) => bytes.len() == 17,
            Some(0xee) => bytes.len() > 17,
            _ => false,
        };
        if !valid {
            return Err(ProxyError::InvalidConfig("invalid proxy secret"));
        }
        let mut key = [0_u8; 16];
        key.copy_from_slice(&bytes[start..start + 16]);
        let domain = if prefix == Some(0xee) {
            let domain = std::str::from_utf8(&bytes[start + 16..])
                .map_err(|_| ProxyError::InvalidConfig("invalid proxy secret"))?;
            if !valid_fake_tls_domain(domain) {
                return Err(ProxyError::InvalidConfig("invalid proxy secret"));
            }
            Some(domain.to_owned())
        } else {
            None
        };
        Ok(Some((key, domain)))
    }
}

fn valid_fake_tls_domain(domain: &str) -> bool {
    !domain.is_empty()
        && domain.len() <= 182
        && domain.is_ascii()
        && domain.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label.as_bytes()[0].is_ascii_alphanumeric()
                && label.as_bytes()[label.len() - 1].is_ascii_alphanumeric()
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

impl ProxyConfig {
    pub fn validate(&self) -> Result<(), ProxyError> {
        if self.host.is_empty() || self.host.len() > 255 || self.host.bytes().any(|b| b <= 0x20) {
            return Err(ProxyError::InvalidConfig("invalid proxy host"));
        }
        if self.port == 0 {
            return Err(ProxyError::InvalidConfig("invalid proxy port"));
        }
        match self.kind {
            ProxyKind::Mtproto => {
                if self.secret.is_none() || self.username.is_some() || self.password.is_some() {
                    return Err(ProxyError::InvalidConfig(
                        "invalid MTProto proxy credentials",
                    ));
                }
            }
            ProxyKind::Socks5 | ProxyKind::Http | ProxyKind::Https => {
                if self.username.is_some() != self.password.is_some() || self.secret.is_some() {
                    return Err(ProxyError::InvalidConfig("invalid proxy credentials"));
                }
            }
        }
        Ok(())
    }

    pub fn mtproto_secret_hex(&self) -> Option<String> {
        self.secret
            .map(|secret| secret.iter().map(|byte| format!("{byte:02x}")).collect())
    }
}

#[derive(Debug, Error)]
pub enum ProxyError {
    #[error("invalid proxy configuration: {0}")]
    InvalidConfig(&'static str),
    #[error("proxy handshake failed: {0}")]
    Handshake(String),
    #[error("proxy I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("TLS failed: {0}")]
    Tls(String),
    #[error("transport failed: {0}")]
    Transport(String),
}

impl From<ProxyError> for TransportError {
    fn from(error: ProxyError) -> Self {
        TransportError::Connection(error.to_string())
    }
}

pub struct TcpConnection {
    stream: ProxyStream,
    socket: std::sync::Arc<TcpStream>,
    timeout: Duration,
}
enum ProxyStream {
    Plain(TcpStream),
    Tls(TlsStream),
    FakeTls(crate::proxy::faketls::FakeTlsStream),
}

impl Read for ProxyStream {
    fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Plain(stream) => stream.read(output),
            Self::Tls(stream) => stream.read(output),
            Self::FakeTls(stream) => stream.read(output),
        }
    }
}
impl Write for ProxyStream {
    fn write(&mut self, input: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Plain(stream) => stream.write(input),
            Self::Tls(stream) => stream.write(input),
            Self::FakeTls(stream) => stream.write(input),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Plain(stream) => stream.flush(),
            Self::Tls(stream) => stream.flush(),
            Self::FakeTls(stream) => stream.flush(),
        }
    }
}

impl TcpConnection {
    pub fn connect_controlled(
        target: &str,
        timeout: Duration,
        proxy: Option<&ProxyConfig>,
        mut register: impl FnMut(&std::sync::Arc<TcpStream>) -> Result<(), ProxyError>,
        mut check: impl FnMut() -> Result<(), ProxyError>,
    ) -> Result<Self, ProxyError> {
        let connection =
            Self::connect_registered(target, timeout, proxy, &mut register, &mut check)?;
        check()?;
        Ok(connection)
    }

    pub fn into_http(self, target: &str) -> Result<HttpTransport, ProxyError> {
        match self.into_transport(target, TransportMode::Http, None, None)? {
            TransportConnection::Http(connection) => Ok(connection),
            TransportConnection::Obfuscated(_) => {
                Err(ProxyError::Transport("unexpected transport mode".into()))
            }
        }
    }

    pub fn into_transport(
        self,
        _target: &str,
        _mode: TransportMode,
        dc_id: Option<i16>,
        secret: Option<[u8; 16]>,
    ) -> Result<TransportConnection, ProxyError> {
        match _mode {
            TransportMode::PaddedIntermediate => Ok(TransportConnection::Obfuscated(
                self.into_obfuscated(secret, dc_id)?,
            )),
            TransportMode::Http => Ok(TransportConnection::Http(HttpTransport {
                inner: self,
                host: _target
                    .rsplit_once(':')
                    .map(|(host, _)| host.to_owned())
                    .unwrap_or_else(|| _target.to_owned()),
                response: Vec::new(),
            })),
        }
    }
}

pub type ObfuscatedConnection = ObfuscatedTcp;
pub type HttpConnection = ObfuscatedTcp;
pub type HttpTransportConnection = HttpTransport;

pub struct HttpTransport {
    inner: TcpConnection,
    host: String,
    response: Vec<u8>,
}

pub enum TransportConnection {
    Obfuscated(ObfuscatedConnection),
    Http(HttpTransportConnection),
}
impl HttpTransport {
    pub fn set_io_timeout_ms(&mut self, timeout: u64) -> Result<(), ProxyError> {
        self.inner
            .set_timeout(Duration::from_millis(timeout.max(50)))
    }

    pub fn set_read_timeout(&mut self, timeout: Duration) -> Result<(), ProxyError> {
        self.inner.set_read_timeout(timeout)
    }
}

impl Connection for HttpTransport {
    fn send(&mut self, packet: &[u8]) -> Result<(), TransportError> {
        let request = mono_proto_transport::http_request(&self.host, packet);
        self.inner.send(&request)
    }

    fn receive(&mut self, output: &mut [u8]) -> Result<usize, TransportError> {
        const MAX_PACKET: usize = 1024 * 1024;
        let mut chunk = [0_u8; 16 * 1024];
        loop {
            match mono_proto_transport::http_response(&self.response, MAX_PACKET) {
                Ok(packet) => {
                    if packet.payload.len() > output.len() {
                        return Err(TransportError::Connection(
                            "HTTP response exceeds output buffer".into(),
                        ));
                    }
                    let count = packet.payload.len();
                    output[..count].copy_from_slice(&packet.payload);
                    self.response.drain(..packet.consumed);
                    return Ok(count);
                }
                Err(mono_proto_transport::Error::Incomplete { .. }) => {
                    let count = self.inner.receive(&mut chunk)?;
                    if count == 0 {
                        return Ok(0);
                    }
                    if self.response.len().saturating_add(count) > MAX_PACKET + chunk.len() {
                        return Err(TransportError::Connection(
                            "HTTP response is too large".into(),
                        ));
                    }
                    self.response.extend_from_slice(&chunk[..count]);
                }
                Err(error) => return Err(TransportError::Connection(error.to_string())),
            }
        }
    }

    fn close(&mut self) -> Result<(), TransportError> {
        self.inner.close()
    }
}

impl Connection for TransportConnection {
    fn send(&mut self, packet: &[u8]) -> Result<(), TransportError> {
        match self {
            Self::Obfuscated(connection) => connection.send(packet),
            Self::Http(connection) => connection.send(packet),
        }
    }

    fn receive(&mut self, output: &mut [u8]) -> Result<usize, TransportError> {
        match self {
            Self::Obfuscated(connection) => connection.receive(output),
            Self::Http(connection) => connection.receive(output),
        }
    }

    fn close(&mut self) -> Result<(), TransportError> {
        match self {
            Self::Obfuscated(connection) => connection.close(),
            Self::Http(connection) => connection.close(),
        }
    }
}

impl TransportConnection {
    pub fn set_io_timeout_ms(&mut self, timeout: u64) -> Result<(), ProxyError> {
        match self {
            Self::Obfuscated(connection) => connection.set_io_timeout_ms(timeout),
            Self::Http(connection) => connection.set_io_timeout_ms(timeout),
        }
    }

    pub fn set_read_timeout(&mut self, timeout: Duration) -> Result<(), ProxyError> {
        match self {
            Self::Obfuscated(connection) => connection.set_read_timeout(timeout),
            Self::Http(connection) => connection.set_read_timeout(timeout),
        }
    }
}
impl TcpConnection {
    pub fn connect(
        target: &str,
        timeout: Duration,
        proxy: Option<&ProxyConfig>,
    ) -> Result<Self, ProxyError> {
        Self::connect_controlled(target, timeout, proxy, |_| Ok(()), || Ok(()))
    }

    fn connect_registered(
        target: &str,
        timeout: Duration,
        proxy: Option<&ProxyConfig>,
        register: &mut impl FnMut(&std::sync::Arc<TcpStream>) -> Result<(), ProxyError>,
        check: &mut impl FnMut() -> Result<(), ProxyError>,
    ) -> Result<Self, ProxyError> {
        check()?;
        if let Some(proxy) = proxy {
            proxy.validate()?;
        }
        let address = proxy
            .map(|proxy| format_host_port(&proxy.host, proxy.port))
            .unwrap_or_else(|| target.to_owned());
        let cfg = tcp::config();
        let allow_ipv6 = cfg.try_ipv6
            || proxy.is_some_and(|p| {
                p.host
                    .trim_matches(['[', ']'])
                    .parse::<std::net::Ipv6Addr>()
                    .is_ok()
            })
            || target_is_ipv6_literal(target);
        let candidates = resolve_connect_addrs(&address, allow_ipv6, cfg.prefer_ipv6, timeout, check)?;
        check()?;
        let stream = connect_candidates(&candidates, timeout, check)?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;
        stream.set_nodelay(true)?;
        #[cfg(windows)]
        let (socket, mut stream) = {
            // Windows can reject shutdown on the duplicate after a timed connect (WSAENOTCONN).
            let socket = std::sync::Arc::new(stream);
            let stream = socket.try_clone()?;
            (socket, stream)
        };
        #[cfg(not(windows))]
        let (socket, mut stream) = (std::sync::Arc::new(stream.try_clone()?), stream);
        register(&socket)?;
        check()?;
        let stream = match proxy {
            Some(proxy) => match proxy.kind {
                ProxyKind::Socks5 => {
                    let mut stream = stream;
                    socks5_connect(&mut stream, target, proxy)?;
                    ProxyStream::Plain(stream)
                }
                ProxyKind::Http => {
                    let mut stream = stream;
                    http_connect(&mut stream, target, proxy)?;
                    ProxyStream::Plain(stream)
                }
                ProxyKind::Https => {
                    let mut stream = crate::proxy::tls::connect(stream, proxy, timeout)?;
                    crate::proxy::tls::http_connect(&mut stream, target, proxy)?;
                    ProxyStream::Tls(stream)
                }
                ProxyKind::Mtproto => {
                    if let Some(domain) = proxy.fake_tls_domain.clone() {
                        let key = proxy
                            .secret
                            .ok_or(ProxyError::InvalidConfig("invalid proxy secret"))?;
                        crate::proxy::faketls::handshake(&mut stream, &domain, &key)?;
                        ProxyStream::FakeTls(crate::proxy::faketls::FakeTlsStream::new(stream))
                    } else {
                        ProxyStream::Plain(stream)
                    }
                }
            },
            None => ProxyStream::Plain(stream),
        };
        Ok(Self {
            stream,
            socket,
            timeout,
        })
    }
    fn io_socket(&self) -> &TcpStream {
        match &self.stream {
            ProxyStream::Plain(stream) => stream,
            ProxyStream::Tls(stream) => stream.get_ref(),
            ProxyStream::FakeTls(stream) => stream.tcp(),
        }
    }

    pub fn set_timeout(&mut self, timeout: Duration) -> Result<(), ProxyError> {
        self.socket.set_read_timeout(Some(timeout))?;
        self.socket.set_write_timeout(Some(timeout))?;
        self.io_socket().set_read_timeout(Some(timeout))?;
        self.io_socket().set_write_timeout(Some(timeout))?;
        self.timeout = timeout;
        Ok(())
    }

    pub fn set_read_timeout(&mut self, timeout: Duration) -> Result<(), ProxyError> {
        self.socket.set_read_timeout(Some(timeout))?;
        self.io_socket().set_read_timeout(Some(timeout))?;
        Ok(())
    }

    pub fn into_obfuscated(
        self,
        secret: Option<[u8; 16]>,
        dc_id: Option<i16>,
    ) -> Result<ObfuscatedTcp, ProxyError> {
        let obf = make_obfuscated_stream(secret, dc_id, |nonce| {
            mono_proto_crypto::fill_random(nonce)
                .map_err(|error| ProxyError::Transport(error.to_string()))
        })?;
        let mut result = ObfuscatedTcp {
            inner: self,
            obf,
            tx_buf: Vec::new(),
        };
        let header = *result.obf.header();
        result.inner.stream.write_all(&header)?;
        Ok(result)
    }
}

fn format_host_port(host: &str, port: u16) -> String {
    let bare = host.trim_matches(['[', ']']);
    if bare.parse::<std::net::Ipv6Addr>().is_ok() {
        format!("[{bare}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn target_is_ipv6_literal(target: &str) -> bool {
    target.starts_with('[') && target.parse::<std::net::SocketAddrV6>().is_ok()
}

pub(crate) fn sort_connect_addrs(
    addrs: Vec<std::net::SocketAddr>,
    allow_ipv6: bool,
    prefer_ipv6: bool,
) -> Result<Vec<std::net::SocketAddr>, ProxyError> {
    if addrs.is_empty() {
        return Err(ProxyError::Handshake(
            "proxy address did not resolve".into(),
        ));
    }
    let mut v4 = Vec::new();
    let mut v6 = Vec::new();
    for addr in addrs {
        if addr.is_ipv6() {
            v6.push(addr);
        } else {
            v4.push(addr);
        }
    }
    if !allow_ipv6 {
        if v4.is_empty() {
            return Err(ProxyError::Handshake(
                "no IPv4 address resolved (enable Try IPv6)".into(),
            ));
        }
        return Ok(v4);
    }
    // Interleave IPv6/IPv4 (RFC 8305 Happy Eyeballs) starting with preferred family.
    let mut out = Vec::with_capacity(v4.len() + v6.len());
    let (mut primary, mut secondary) = if prefer_ipv6 {
        (v6.into_iter(), v4.into_iter())
    } else {
        (v4.into_iter(), v6.into_iter())
    };
    loop {
        match (primary.next(), secondary.next()) {
            (Some(a), Some(b)) => {
                out.push(a);
                out.push(b);
            }
            (Some(a), None) => out.push(a),
            (None, Some(b)) => out.push(b),
            (None, None) => break,
        }
    }
    if out.is_empty() {
        return Err(ProxyError::Handshake(
            "no IPv4 address resolved (enable Try IPv6)".into(),
        ));
    }
    Ok(out)
}

const DNS_CACHE_TTL: Duration = Duration::from_secs(60);
const DNS_CACHE_MAX_ENTRIES: usize = 128;

struct DnsCacheEntry {
    addrs: Vec<std::net::SocketAddr>,
    expires_at: std::time::Instant,
}

static DNS_CACHE: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashMap<String, DnsCacheEntry>>,
> = std::sync::LazyLock::new(|| parking_lot::Mutex::new(std::collections::HashMap::new()));

fn lookup_dns_cached(address: &str) -> Option<Vec<std::net::SocketAddr>> {
    let now = std::time::Instant::now();
    let mut cache = DNS_CACHE.lock();
    if let Some(entry) = cache.get(address) {
        if entry.expires_at > now {
            return Some(entry.addrs.clone());
        }
        cache.remove(address);
    }
    None
}

fn store_dns_cached(address: &str, addrs: &[std::net::SocketAddr]) {
    if addrs.is_empty() {
        return;
    }
    let now = std::time::Instant::now();
    let mut cache = DNS_CACHE.lock();
    cache.retain(|_, entry| entry.expires_at > now);
    if cache.len() >= DNS_CACHE_MAX_ENTRIES
        && let Some(oldest_key) = cache
            .iter()
            .min_by_key(|(_, entry)| entry.expires_at)
            .map(|(k, _)| k.clone())
    {
        cache.remove(&oldest_key);
    }
    cache.insert(
        address.to_owned(),
        DnsCacheEntry {
            addrs: addrs.to_vec(),
            expires_at: now + DNS_CACHE_TTL,
        },
    );
}

fn resolve_connect_addrs(
    address: &str,
    allow_ipv6: bool,
    prefer_ipv6: bool,
    timeout: Duration,
    check: &mut impl FnMut() -> Result<(), ProxyError>,
) -> Result<Vec<std::net::SocketAddr>, ProxyError> {
    if let Ok(sock) = address.parse::<std::net::SocketAddr>() {
        return sort_connect_addrs(vec![sock], allow_ipv6, prefer_ipv6);
    }
    if let Some(cached) = lookup_dns_cached(address) {
        return sort_connect_addrs(cached, allow_ipv6, prefer_ipv6);
    }
    let owned = address.to_owned();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("mono-dns".into())
        .spawn(move || {
            let res = owned
                .to_socket_addrs()
                .map(|iter| iter.collect::<Vec<std::net::SocketAddr>>());
            let _ = tx.send(res);
        })
        .map_err(ProxyError::Io)?;
    let dns_deadline = std::time::Instant::now() + timeout.min(Duration::from_secs(10));
    loop {
        check()?;
        let now = std::time::Instant::now();
        if now >= dns_deadline {
            return Err(ProxyError::Handshake("proxy DNS resolution timed out".into()));
        }
        let slice = (dns_deadline - now).min(Duration::from_millis(50));
        match rx.recv_timeout(slice) {
            Ok(Ok(resolved)) => {
                store_dns_cached(address, &resolved);
                return sort_connect_addrs(resolved, allow_ipv6, prefer_ipv6);
            }
            Ok(Err(err)) => return Err(ProxyError::Io(err)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err(ProxyError::Handshake("proxy DNS worker exited".into()));
            }
        }
    }
}

fn connect_candidates(
    candidates: &[std::net::SocketAddr],
    timeout: Duration,
    check: &mut impl FnMut() -> Result<(), ProxyError>,
) -> Result<TcpStream, ProxyError> {
    if candidates.len() == 1 && candidates[0].ip().is_loopback() {
        check()?;
        return TcpStream::connect_timeout(&candidates[0], timeout).map_err(ProxyError::Io);
    }
    const HAPPY_EYEBALLS_STAGGER: Duration = Duration::from_millis(250);
    let deadline = std::time::Instant::now() + timeout;
    let (tx, rx) = std::sync::mpsc::channel::<Result<TcpStream, std::io::Error>>();
    let won = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut next_idx = 0_usize;
    let mut in_flight = 0_usize;
    let mut last_err = None;
    let mut next_launch_at = std::time::Instant::now();

    loop {
        check()?;
        let now = std::time::Instant::now();
        if now >= deadline && in_flight == 0 {
            break;
        }
        if next_idx < candidates.len() && now >= next_launch_at && now < deadline {
            let addr = candidates[next_idx];
            next_idx += 1;
            let remaining = deadline.saturating_duration_since(now);
            let tx = tx.clone();
            let won = std::sync::Arc::clone(&won);
            in_flight += 1;
            next_launch_at = now + HAPPY_EYEBALLS_STAGGER;
            std::thread::Builder::new()
                .name("mono-connect".into())
                .spawn(move || {
                    let result = TcpStream::connect_timeout(&addr, remaining);
                    if let Ok(stream) = &result
                        && won.swap(true, std::sync::atomic::Ordering::AcqRel)
                    {
                        let _ = stream.shutdown(std::net::Shutdown::Both);
                        return;
                    }
                    let _ = tx.send(result);
                })
                .map_err(ProxyError::Io)?;
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            break;
        }
        let mut wait_until = deadline;
        if next_idx < candidates.len() && next_launch_at < wait_until {
            wait_until = next_launch_at;
        }
        let slice = wait_until
            .saturating_duration_since(now)
            .min(Duration::from_millis(50));
        match rx.recv_timeout(slice) {
            Ok(Ok(stream)) => return Ok(stream),
            Ok(Err(err)) => {
                in_flight = in_flight.saturating_sub(1);
                last_err = Some(err);
                if next_idx < candidates.len() {
                    // Launch next candidate immediately without waiting out full 250ms stagger.
                    next_launch_at = std::time::Instant::now();
                } else if in_flight == 0 {
                    break;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    match last_err {
        Some(err) => Err(ProxyError::Io(err)),
        None => Err(ProxyError::Handshake("proxy connect timed out".into())),
    }
}

fn make_obfuscated_stream(
    secret: Option<[u8; 16]>,
    dc_id: Option<i16>,
    mut fill: impl FnMut(&mut [u8; 64]) -> Result<(), ProxyError>,
) -> Result<ObfuscatedStream, ProxyError> {
    for _ in 0..16 {
        let mut nonce = [0_u8; 64];
        fill(&mut nonce)?;
        match ObfuscatedStream::new_client(
            nonce,
            ObfuscatedProtocol::PaddedIntermediate,
            dc_id,
            secret.as_ref().map(|secret| secret.as_slice()),
        ) {
            Ok(stream) => return Ok(stream),
            Err(TransportError::InvalidObfuscationNonce) => continue,
            Err(error) => return Err(ProxyError::Transport(error.to_string())),
        }
    }
    Err(ProxyError::Transport(
        "could not generate transport obfuscation nonce".into(),
    ))
}

impl Connection for TcpConnection {
    fn send(&mut self, packet: &[u8]) -> Result<(), TransportError> {
        self.stream
            .write_all(packet)
            .map_err(|error| TransportError::Connection(error.to_string()))
    }
    fn receive(&mut self, output: &mut [u8]) -> Result<usize, TransportError> {
        self.stream
            .read(output)
            .map_err(|error| TransportError::Connection(error.to_string()))
    }
    fn close(&mut self) -> Result<(), TransportError> {
        self.socket
            .shutdown(std::net::Shutdown::Both)
            .map_err(|error| TransportError::Connection(error.to_string()))
    }
}

pub struct ObfuscatedTcp {
    inner: TcpConnection,
    obf: ObfuscatedStream,
    tx_buf: Vec<u8>,
}

impl ObfuscatedTcp {
    pub fn set_timeout(&mut self, timeout: Duration) -> Result<(), ProxyError> {
        self.inner.set_timeout(timeout)
    }
    pub fn set_read_timeout(&mut self, timeout: Duration) -> Result<(), ProxyError> {
        self.inner.set_read_timeout(timeout)
    }
    pub fn set_io_timeout_ms(&mut self, timeout: u64) -> Result<(), ProxyError> {
        self.set_timeout(Duration::from_millis(timeout.max(50)))
    }

    pub fn into_mux_parts(
        self,
    ) -> Result<(TcpStream, std::sync::Arc<TcpStream>, ObfuscatedStream), Self> {
        match self.inner.stream {
            ProxyStream::Plain(stream) => Ok((stream, self.inner.socket, self.obf)),
            other => Err(Self {
                inner: TcpConnection {
                    stream: other,
                    socket: self.inner.socket,
                    timeout: self.inner.timeout,
                },
                obf: self.obf,
                tx_buf: self.tx_buf,
            }),
        }
    }
}

impl Connection for ObfuscatedTcp {
    fn send(&mut self, packet: &[u8]) -> Result<(), TransportError> {
        self.tx_buf.clear();
        self.tx_buf.extend_from_slice(packet);
        self.obf.encrypt(&mut self.tx_buf);
        self.inner.send(&self.tx_buf)
    }
    fn receive(&mut self, output: &mut [u8]) -> Result<usize, TransportError> {
        let count = self.inner.receive(output)?;
        self.obf.decrypt(&mut output[..count]);
        Ok(count)
    }
    fn close(&mut self) -> Result<(), TransportError> {
        self.inner.close()
    }
}

#[cfg(test)]
#[path = "../tests/unit/mtproxy_wire_tests.rs"]
mod mtproxy_wire_tests;

#[cfg(test)]
#[path = "../tests/unit/proxy_config_tests.rs"]
mod proxy_config_tests;

#[cfg(all(test, windows))]
#[path = "../tests/unit/connect_cancel_tests.rs"]
mod connect_cancel_tests;
