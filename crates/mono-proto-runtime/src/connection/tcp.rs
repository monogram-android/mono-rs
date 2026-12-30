use std::cell::RefCell;
use std::net::TcpStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use mono_proto_socket::tcp as transport_tcp;
use mono_proto_transport::{Connection, Error as TransportError};

pub fn set_proxy(config: Option<mono_proto_socket::ProxyConfig>) -> Result<(), TransportError> {
    transport_tcp::set_proxy(config)
}

fn proxy() -> Option<mono_proto_socket::ProxyConfig> {
    transport_tcp::config().proxy
}

pub fn set_transport_mode(mode: mono_proto_socket::TransportMode) {
    transport_tcp::set_transport_mode(mode);
}
pub fn set_ipv6_policy(try_ipv6: bool, prefer_ipv6: bool) {
    transport_tcp::set_ipv6_policy(try_ipv6, prefer_ipv6);
}
pub fn try_ipv6() -> bool {
    transport_tcp::config().try_ipv6
}
pub fn prefer_ipv6() -> bool {
    transport_tcp::config().prefer_ipv6
}
fn transport_mode() -> mono_proto_socket::TransportMode {
    transport_tcp::config().mode
}
pub struct TcpConnection {
    inner: mono_proto_socket::TcpConnection,
    stream: Arc<TcpStream>,
    read_timeout: Duration,
}

fn closed_error() -> TransportError {
    TransportError::Connection("client closed".into())
}
pub type ConnectionControl = mono_proto_socket::tcp::ConnectionControl;

thread_local! {
    static CONTROL: RefCell<Option<Arc<ConnectionControl>>> = const { RefCell::new(None) };
}

pub fn with_connection_control<T>(control: &Arc<ConnectionControl>, body: impl FnOnce() -> T) -> T {
    struct Restore(Option<Arc<ConnectionControl>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            crate::request_control::detach_sockets();
            CONTROL.with(|cell| cell.replace(self.0.take()));
        }
    }
    let _restore = Restore(CONTROL.with(|cell| cell.replace(Some(control.clone()))));
    transport_tcp::with_connection_control(control, body)
}
pub fn wait_reconnect(delay: Duration) -> Result<(), TransportError> {
    let deadline = std::time::Instant::now() + delay;
    loop {
        crate::request_control::check()?;
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        transport_tcp::wait_reconnect(remaining.min(Duration::from_millis(50)))?;
        if remaining.is_zero() {
            return Ok(());
        }
    }
}

pub fn is_waitable_io(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("timed out")
        || lower.contains("would block")
        || lower.contains("try again")
        || lower.contains("interrupted")
        || lower.contains("os error 4)")
        || lower.contains("os error 10004)")
        || lower.contains("eagain")
        || lower.contains("os error 11")
        || lower.contains("os error 35")
        || lower.contains("os error 60")
        || lower.contains("os error 10060")
        || lower.contains("wsaetimedout")
        || lower.contains("resource temporarily unavailable")
}

fn check_open() -> Result<(), TransportError> {
    wait_reconnect(Duration::ZERO)
}

pub fn while_client_open<T>(operation: impl FnOnce() -> T) -> Result<T, TransportError> {
    transport_tcp::while_client_open(operation)
}

fn open_registered_connection(
    addr: &str,
    connect_secs: u64,
) -> Result<(mono_proto_socket::TcpConnection, Arc<TcpStream>), TransportError> {
    check_open()?;
    let mut socket = None;
    let inner = mono_proto_socket::TcpConnection::connect_controlled(
        addr,
        Duration::from_secs(connect_secs.max(1)),
        proxy().as_ref(),
        |stream| {
            let stream = stream.clone();
            if let Some(control) = CONTROL.with(|cell| cell.borrow().clone()) {
                control.register(&stream).map_err(|_| {
                    mono_proto_socket::ProxyError::Handshake("connection cancelled".into())
                })?;
            }
            crate::request_control::register(&stream).map_err(|_| {
                mono_proto_socket::ProxyError::Handshake("request cancelled".into())
            })?;
            socket = Some(stream);
            Ok(())
        },
        || {
            check_open().map_err(|_| {
                mono_proto_socket::ProxyError::Handshake("connection cancelled".into())
            })
        },
    )
    .map_err(|error| TransportError::Connection(error.to_string()))?;
    let socket = socket.ok_or_else(closed_error)?;
    check_open()?;
    Ok((inner, socket))
}

impl TcpConnection {
    pub fn set_io_timeout(&mut self, secs: u64) {
        self.set_io_timeout_ms(secs.saturating_mul(1000).max(1));
    }

    pub fn set_io_timeout_ms(&mut self, ms: u64) {
        let timeout = Duration::from_millis(ms.max(50));
        self.read_timeout = timeout;
        let _ = self.stream.set_read_timeout(Some(timeout));
        let _ = self.stream.set_write_timeout(Some(timeout));
    }

    pub fn connect_timeout_secs(addr: &str, connect_secs: u64) -> Result<Self, TransportError> {
        let (inner, stream) = open_registered_connection(addr, connect_secs)?;
        Ok(Self {
            inner,
            stream,
            read_timeout: Duration::from_secs(8),
        })
    }
}

impl Connection for TcpConnection {
    fn send(&mut self, packet: &[u8]) -> Result<(), TransportError> {
        check_open()?;
        crate::request_control::register(&self.stream)?;
        self.inner
            .send(packet)
            .map_err(|e| TransportError::Connection(e.to_string()))
    }

    fn receive(&mut self, output: &mut [u8]) -> Result<usize, TransportError> {
        crate::request_control::register(&self.stream)?;
        let deadline = std::time::Instant::now() + self.read_timeout;
        loop {
            check_open()?;
            match self.inner.receive(output) {
                Ok(result) => return Ok(result),
                Err(error)
                    if std::time::Instant::now() < deadline
                        && is_waitable_io(&error.to_string()) =>
                {
                    continue;
                }
                Err(error) => return Err(TransportError::Connection(error.to_string())),
            }
        }
    }

    fn close(&mut self) -> Result<(), TransportError> {
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
        Ok(())
    }
}

enum NativeTransportConnection {
    Obfuscated(mono_proto_socket::ObfuscatedConnection),
    Http(mono_proto_socket::TransportConnection),
}

pub struct ObfuscatedTcp {
    inner: NativeTransportConnection,
    stream: Arc<TcpStream>,
    connection_id: u64,
    read_timeout: Duration,
    last_timeout_ms: Option<u64>,
    last_read_timeout: Option<Duration>,
    registered_request_id: AtomicU64,
}

impl ObfuscatedTcp {
    pub(crate) fn connection_id(&self) -> u64 {
        self.connection_id
    }

    /// Release this socket from a finished request before returning it to its lane.
    pub fn detach_request(&self) -> Result<(), TransportError> {
        self.registered_request_id.store(u64::MAX, Ordering::Release);
        crate::request_control::detach_socket(&self.stream)
    }

    fn ensure_registered(&self) -> Result<(), TransportError> {
        let current = crate::request_control::current_id();
        if current == 0 {
            return Ok(());
        }
        if self.registered_request_id.load(Ordering::Acquire) != current {
            crate::request_control::register(&self.stream)?;
            self.registered_request_id.store(current, Ordering::Release);
        }
        Ok(())
    }

    /// Shares the parked streaming socket for readiness observation only.
    pub fn update_readiness_socket(&self) -> Option<Arc<TcpStream>> {
        matches!(self.inner, NativeTransportConnection::Obfuscated(_)).then(|| self.stream.clone())
    }

    pub(crate) fn try_into_mux_parts(
        self,
    ) -> Result<(TcpStream, Arc<TcpStream>, mono_proto_transport::ObfuscatedStream, u64), Self>
    {
        match self.inner {
            NativeTransportConnection::Obfuscated(obf_conn) => match obf_conn.into_mux_parts() {
                Ok((plain, _guard, obf)) => Ok((plain, self.stream, obf, self.connection_id)),
                Err(obf_conn) => Err(Self {
                    inner: NativeTransportConnection::Obfuscated(obf_conn),
                    stream: self.stream,
                    connection_id: self.connection_id,
                    read_timeout: self.read_timeout,
                    last_timeout_ms: self.last_timeout_ms,
                    last_read_timeout: self.last_read_timeout,
                    registered_request_id: self.registered_request_id,
                }),
            },
            NativeTransportConnection::Http(http) => Err(Self {
                inner: NativeTransportConnection::Http(http),
                stream: self.stream,
                connection_id: self.connection_id,
                read_timeout: self.read_timeout,
                last_timeout_ms: self.last_timeout_ms,
                last_read_timeout: self.last_read_timeout,
                registered_request_id: self.registered_request_id,
            }),
        }
    }

    pub fn set_io_timeout(&mut self, secs: u64) {
        self.set_io_timeout_ms(secs.saturating_mul(1000));
    }

    pub fn set_io_timeout_ms(&mut self, ms: u64) {
        let clamped = ms.max(50);
        if self.last_timeout_ms == Some(clamped) {
            return;
        }
        self.last_timeout_ms = Some(clamped);
        self.read_timeout = Duration::from_millis(clamped);
        let read = self.read_timeout;
        // Shutdown of a cloned socket can leave a Windows reader blocked.
        #[cfg(windows)]
        let read = read.min(Duration::from_millis(250));
        let _ = match &mut self.inner {
            NativeTransportConnection::Obfuscated(connection) => {
                connection.set_io_timeout_ms(clamped)
            }
            NativeTransportConnection::Http(connection) => connection.set_io_timeout_ms(clamped),
        };
        if self.last_read_timeout != Some(read) {
            self.last_read_timeout = Some(read);
            // `set_io_timeout_ms` already applied `Duration::from_millis(clamped)` to both
            // read and write timeouts, so only re-apply when Windows clamped `read` further.
            if read != self.read_timeout {
                let _ = match &mut self.inner {
                    NativeTransportConnection::Obfuscated(connection) => {
                        connection.set_read_timeout(read)
                    }
                    NativeTransportConnection::Http(connection) => connection.set_read_timeout(read),
                };
                let _ = self.stream.set_read_timeout(Some(read));
            }
        }
    }
}

impl Connection for ObfuscatedTcp {
    fn send(&mut self, packet: &[u8]) -> Result<(), TransportError> {
        if let Some(ms) = crate::rpc_timeout::reuse_remaining_ms()
            .map_err(|error| TransportError::Connection(error.to_string()))?
        {
            self.set_io_timeout_ms(ms);
        }
        check_open()?;
        self.ensure_registered()?;
        match &mut self.inner {
            NativeTransportConnection::Obfuscated(connection) => connection.send(packet),
            NativeTransportConnection::Http(connection) => connection.send(packet),
        }
        .map_err(|error| TransportError::Connection(error.to_string()))
    }

    fn receive(&mut self, output: &mut [u8]) -> Result<usize, TransportError> {
        self.ensure_registered()?;
        let deadline = std::time::Instant::now() + self.read_timeout;
        loop {
            check_open()?;
            match match &mut self.inner {
                NativeTransportConnection::Obfuscated(connection) => connection.receive(output),
                NativeTransportConnection::Http(connection) => connection.receive(output),
            } {
                Ok(result) => return Ok(result),
                Err(error)
                    if std::time::Instant::now() < deadline
                        && crate::rpc_timeout::reuse_deadline().is_none()
                        && is_waitable_io(&error.to_string()) =>
                {
                    continue;
                }
                Err(error) => return Err(TransportError::Connection(error.to_string())),
            }
        }
    }

    fn close(&mut self) -> Result<(), TransportError> {
        match &mut self.inner {
            NativeTransportConnection::Obfuscated(connection) => connection.close(),
            NativeTransportConnection::Http(connection) => connection.close(),
        }
        .map_err(|error| TransportError::Connection(error.to_string()))
    }
}

pub fn connect_obfuscated(addr: &str) -> Result<ObfuscatedTcp, TransportError> {
    connect_obfuscated_timeout(addr, 5)
}

pub fn connect_obfuscated_timeout(
    addr: &str,
    connect_secs: u64,
) -> Result<ObfuscatedTcp, TransportError> {
    connect_obfuscated_timeout_obf(addr, connect_secs, None, None)
}

fn normalize_dc_secret(secret: Option<&[u8]>) -> Result<Option<[u8; 16]>, TransportError> {
    match secret {
        Some(bytes) if bytes.len() == 16 => {
            let mut normalized = [0_u8; 16];
            normalized.copy_from_slice(bytes);
            Ok(Some(normalized))
        }
        Some(_) => Err(TransportError::Connection(
            "invalid MTProto secret length".into(),
        )),
        None => Ok(None),
    }
}

pub fn connect_obfuscated_timeout_obf(
    addr: &str,
    connect_secs: u64,
    dc_id: Option<i16>,
    secret: Option<&[u8]>,
) -> Result<ObfuscatedTcp, TransportError> {
    let secret = if let Some(config) = proxy() {
        if config.kind == mono_proto_socket::ProxyKind::Mtproto {
            Some(
                config
                    .secret
                    .ok_or_else(|| TransportError::Connection("invalid proxy secret".into()))?,
            )
        } else {
            normalize_dc_secret(secret)?
        }
    } else {
        normalize_dc_secret(secret)?
    };
    let (connection, stream) = open_registered_connection(addr, connect_secs)?;
    let mode = transport_mode();
    let inner = match mode {
        mono_proto_socket::TransportMode::PaddedIntermediate => {
            NativeTransportConnection::Obfuscated(
                connection
                    .into_obfuscated(secret, dc_id)
                    .map_err(|error| TransportError::Connection(error.to_string()))?,
            )
        }
        mono_proto_socket::TransportMode::Http => {
            if proxy().is_some_and(|config| config.kind == mono_proto_socket::ProxyKind::Mtproto) {
                return Err(TransportError::Connection(
                    "Telegram HTTP transport cannot run through an MTProto proxy".into(),
                ));
            }
            NativeTransportConnection::Http(
                connection
                    .into_transport(addr, mono_proto_socket::TransportMode::Http, dc_id, secret)
                    .map_err(|error| TransportError::Connection(error.to_string()))?,
            )
        }
    };
    static NEXT_CONNECTION_ID: AtomicU64 = AtomicU64::new(1);
    let mut connection = ObfuscatedTcp {
        inner,
        stream,
        connection_id: NEXT_CONNECTION_ID.fetch_add(1, Ordering::Relaxed),
        read_timeout: Duration::from_secs(connect_secs.max(1)),
        last_timeout_ms: None,
        last_read_timeout: None,
        registered_request_id: AtomicU64::new(crate::request_control::current_id()),
    };
    connection.set_io_timeout(connect_secs.max(1));
    Ok(connection)
}

fn probe_packet() -> Result<Vec<u8>, TransportError> {
    let mut raw = [0_u8; 16];
    mono_proto_crypto::fill_random(&mut raw)
        .map_err(|error| TransportError::Connection(error.to_string()))?;
    let request = mono_proto::transport::ReqPqMultiRequest {
        nonce: bnum::types::I128::from_le_bytes(raw),
    };
    let mut encoder = mono_proto::codec::Encoder::new();
    mono_proto::codec::Boxed::encode_boxed(&request, &mut encoder)
        .map_err(|error| TransportError::Connection(error.to_string()))?;
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0);
    let plain = mono_proto_engine::encode_plain_message(&mono_proto_engine::PlainMessage {
        message_id: secs << 32,
        body: encoder.into_bytes(),
    })
    .map_err(|error| TransportError::Connection(error.to_string()))?;
    let mut framing = mono_proto_transport::PaddedIntermediate::default();
    mono_proto_transport::Framing::encode(&mut framing, &plain)
        .map_err(|error| TransportError::Connection(error.to_string()))
}

/// Time a throwaway connection through `proxy` to a public DC.
/// Does not read or change the process-wide proxy used by the signed-in session.
/// The clock matches Telegram Desktop: it starts after the proxy/fake-TLS handshake
/// and stops when the datacenter answers `req_pq_multi`.
pub fn probe_proxy(proxy: mono_proto_socket::ProxyConfig) -> Result<i64, TransportError> {
    let addr = crate::dc::dc_endpoints(2)
        .first()
        .copied()
        .ok_or_else(|| TransportError::Connection("no DC endpoints".into()))?;
    let timeout = Duration::from_secs(10);
    let connection = mono_proto_socket::TcpConnection::connect(addr, timeout, Some(&proxy))
        .map_err(|error| TransportError::Connection(format!("connect: {error}")))?;
    let started = std::time::Instant::now();
    let secret = if proxy.kind == mono_proto_socket::ProxyKind::Mtproto {
        proxy.secret
    } else {
        None
    };
    let mut obfuscated = connection
        .into_obfuscated(secret, Some(2))
        .map_err(|error| TransportError::Connection(format!("obfuscate: {error}")))?;
    let _ = obfuscated.set_timeout(timeout);
    let packet = probe_packet()?;
    obfuscated
        .send(&packet)
        .map_err(|error| TransportError::Connection(format!("send: {error}")))?;
    let mut reply = [0_u8; 64];
    let mut filled = 0;
    let deadline = std::time::Instant::now() + timeout;
    while filled == 0 {
        if std::time::Instant::now() >= deadline {
            return Err(TransportError::Connection(format!(
                "handshake timed out after {}ms with {filled} bytes",
                started.elapsed().as_millis()
            )));
        }
        match obfuscated.receive(&mut reply[filled..]) {
            Ok(0) => {
                return Err(TransportError::Connection(
                    "proxy closed during handshake".into(),
                ));
            }
            Ok(count) => filled += count,
            Err(error) => {
                let message = error.to_string();
                let retry = message.contains("Try again")
                    || message.contains("timed out")
                    || message.contains("WouldBlock")
                    || message.contains("os error 11");
                if retry && std::time::Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(20));
                    continue;
                }
                return Err(TransportError::Connection(format!(
                    "read after {}ms: {message}",
                    started.elapsed().as_millis()
                )));
            }
        }
    }
    let _ = obfuscated.close();
    Ok(started.elapsed().as_millis().max(1) as i64)
}

pub fn connect_auth_dc(dc_id: i32) -> Result<ObfuscatedTcp, TransportError> {
    let route =
        if proxy().is_some_and(|config| config.kind == mono_proto_socket::ProxyKind::Mtproto) {
            if !(1..10_000).contains(&dc_id) {
                return Err(TransportError::Connection("invalid MTProxy DC".into()));
            }
            Some(
                i16::try_from(crate::auth_key::inner_data_dc(dc_id))
                    .map_err(|_| TransportError::Connection("invalid MTProxy DC".into()))?,
            )
        } else {
            None
        };
    connect_endpoints(crate::dc::dc_endpoints(dc_id), route)
}

pub fn connect_obfuscated_dc(addrs: &[&str]) -> Result<ObfuscatedTcp, TransportError> {
    connect_endpoints(addrs, None)
}

fn connect_endpoints(addrs: &[&str], route: Option<i16>) -> Result<ObfuscatedTcp, TransportError> {
    let mut last_err = None;
    for addr in addrs {
        match connect_obfuscated_timeout_obf(addr, 5, route, None) {
            Ok(conn) => return Ok(conn),
            Err(err) => last_err = Some(err),
        }
    }
    Err(last_err.unwrap_or_else(|| TransportError::Connection("no DC endpoints".into())))
}
#[cfg(test)]
#[path = "../../tests/unit/tcp_tests.rs"]
mod tests;
