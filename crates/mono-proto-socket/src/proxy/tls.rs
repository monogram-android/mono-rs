use crate::{ProxyConfig, ProxyError};
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, StreamOwned};
use rustls_platform_verifier::BuilderVerifierExt;
use std::net::TcpStream;
use std::sync::Arc;

pub(crate) type TlsStream = StreamOwned<ClientConnection, TcpStream>;

pub(crate) fn connect(
    stream: TcpStream,
    proxy: &ProxyConfig,
    timeout: std::time::Duration,
) -> Result<TlsStream, ProxyError> {
    #[allow(deprecated)] // `ring` is the configured rustls provider in Cargo.toml.
    let provider = rustls::crypto::ring::default_provider();
    let config = ClientConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .and_then(|builder| builder.with_platform_verifier())
            .map_err(|error| ProxyError::Tls(format!("TLS verifier setup failed: {error}")))?
            .with_no_client_auth();
    connect_with_config(stream, proxy, timeout, config)
}

pub(crate) fn connect_with_config(
    stream: TcpStream,
    proxy: &ProxyConfig,
    timeout: std::time::Duration,
    config: ClientConfig,
) -> Result<TlsStream, ProxyError> {
    let server_name = ServerName::try_from(proxy.host.clone())
        .map_err(|_| ProxyError::Tls("HTTPS proxy host is not a valid TLS name".into()))?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    let connection = ClientConnection::new(Arc::new(config), server_name)
        .map_err(|error| ProxyError::Tls(format!("TLS client setup failed: {error}")))?;
    Ok(StreamOwned::new(connection, stream))
}

pub(crate) fn http_connect(
    stream: &mut TlsStream,
    target: &str,
    proxy: &ProxyConfig,
) -> Result<(), ProxyError> {
    crate::http_connect(stream, target, proxy)
}

/// Bounded HTTPS GET over a pre-resolved socket address using rustls + platform verifier.
pub fn https_get(
    connect_addr: std::net::SocketAddr,
    sni_host: &str,
    path_and_query: &str,
    accept_header: &str,
    timeout: std::time::Duration,
) -> Result<Vec<u8>, ProxyError> {
    use std::io::{Read, Write};
    #[allow(deprecated)] // `ring` is the configured rustls provider in Cargo.toml.
    let provider = rustls::crypto::ring::default_provider();
    let config = ClientConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .and_then(|builder| builder.with_platform_verifier())
            .map_err(|error| ProxyError::Tls(format!("TLS verifier setup failed: {error}")))?
            .with_no_client_auth();
    let server_name = ServerName::try_from(sni_host.to_owned())
        .map_err(|_| ProxyError::Tls("invalid HTTPS SNI host".into()))?;
    let stream = TcpStream::connect_timeout(&connect_addr, timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    let connection = ClientConnection::new(Arc::new(config), server_name)
        .map_err(|error| ProxyError::Tls(format!("TLS client setup failed: {error}")))?;
    let mut tls = StreamOwned::new(connection, stream);
    let request = format!(
        "GET {path_and_query} HTTP/1.1\r\nHost: {sni_host}\r\nAccept: {accept_header}\r\nConnection: close\r\n\r\n"
    );
    tls.write_all(request.as_bytes())?;
    tls.flush()?;
    let mut raw = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        match tls.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if raw.len() + n > 64 * 1024 {
                    return Err(ProxyError::Handshake("HTTPS response too large".into()));
                }
                raw.extend_from_slice(&chunk[..n]);
            }
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionAborted
                ) && !raw.is_empty() =>
            {
                break;
            }
            Err(err) => return Err(ProxyError::Io(err)),
        }
    }
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| ProxyError::Handshake("malformed HTTPS response".into()))?;
    let header = std::str::from_utf8(&raw[..split])
        .map_err(|_| ProxyError::Handshake("non-UTF8 HTTPS header".into()))?;
    let status = header
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);
    if !(200..300).contains(&status) {
        return Err(ProxyError::Handshake(format!("HTTPS status {status}")));
    }
    Ok(raw[split + 4..].to_vec())
}
