use mono_proto_crypto::{AesCtr, sha256};
use mono_proto_runtime::{auth::bind::negotiate_bound_temp, tcp};
use mono_proto_socket::{ProxyConfig, ProxyKind, TransportConfig};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;

const SECRET: [u8; 16] = [7; 16];

fn cipher(header: &[u8; 64]) -> AesCtr {
    let mut material = header[8..40].to_vec();
    material.extend_from_slice(&SECRET);
    AesCtr::new(&sha256(&material), &header[40..56]).unwrap()
}

#[test]
fn temporary_auth_routes_to_requested_dc_and_reports_proxy_rejection() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy = ProxyConfig {
        kind: ProxyKind::Mtproto,
        host: "127.0.0.1".into(),
        port: listener.local_addr().unwrap().port(),
        username: None,
        password: None,
        secret: Some(SECRET),
        fake_tls_domain: None,
    };
    let control = Arc::new(tcp::ConnectionControl {
        config: TransportConfig {
            proxy: Some(proxy),
            ..Default::default()
        },
        ..Default::default()
    });
    let peer = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut header = [0; 64];
        socket.read_exact(&mut header).unwrap();
        let mut decoded = header;
        let mut incoming = cipher(&header);
        incoming.apply(&mut decoded);
        let mut length = [0; 4];
        socket.read_exact(&mut length).unwrap();
        incoming.apply(&mut length);
        let size = u32::from_le_bytes(length) as usize;
        assert!((40..=55).contains(&size));
        socket.read_exact(&mut vec![0; size]).unwrap();
        header.reverse();
        let mut rejection = [4_i32.to_le_bytes(), (-444_i32).to_le_bytes()].concat();
        cipher(&header).apply(&mut rejection);
        socket.write_all(&rejection).unwrap();
        i16::from_le_bytes([decoded[60], decoded[61]])
    });
    let result = tcp::with_connection_control(&control, || negotiate_bound_temp(&[1; 256], 4, 0));
    let error = result.err().expect("proxy rejected request").to_string();
    assert_eq!(peer.join().unwrap(), 4, "{error}");
    assert!(error.contains("MTProto transport error -444"), "{error}");
}
