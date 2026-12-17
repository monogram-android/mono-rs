//! Run: cargo test --release -p mono-proto-crypto --test ige_bench -- --ignored --nocapture --test-threads=1

use mono_proto_crypto::{
    Direction, MessageToEncrypt, aes_ige_decrypt_in_place, aes_ige_encrypt_in_place, auth_key_id,
    decrypt_message_with_key_id, encrypt_message_with_key_id,
};
use std::time::Instant;

fn report(name: &str, total_bytes: usize, elapsed: std::time::Duration) {
    let secs = elapsed.as_secs_f64();
    let mib_s = if secs > 0.0 {
        (total_bytes as f64 / (1024.0 * 1024.0)) / secs
    } else {
        0.0
    };
    println!("{name}: {mib_s:.1} MiB/s ({:.2} ms for {} MiB)", secs * 1000.0, total_bytes / (1024 * 1024));
}

#[test]
#[ignore = "in-tree AES-IGE throughput benchmark; run explicitly in release"]
fn bench_in_tree_aes_ige_and_envelope() {
    let key = [0x42_u8; 32];
    let iv = [0x24_u8; 32];
    let chunk_size = 512 * 1024;
    let total_bytes = 64 * 1024 * 1024;
    let chunks = total_bytes / chunk_size;
    let mut buf = vec![0xA5_u8; chunk_size];

    let t0 = Instant::now();
    for _ in 0..chunks {
        aes_ige_encrypt_in_place(&mut buf, &key, &iv).unwrap();
    }
    report("aes_ige_encrypt_in_place_512k", total_bytes, t0.elapsed());

    let t1 = Instant::now();
    for _ in 0..chunks {
        aes_ige_decrypt_in_place(&mut buf, &key, &iv).unwrap();
    }
    report("aes_ige_decrypt_in_place_512k", total_bytes, t1.elapsed());

    let auth_key = [0x77_u8; 256];
    let key_id = auth_key_id(&auth_key);
    let body = vec![0x5A_u8; chunk_size];
    let padding = [0x11_u8; 16];

    let t2 = Instant::now();
    let mut last_packet = Vec::new();
    for seq in 0..chunks {
        let msg = MessageToEncrypt {
            server_salt: 1,
            session_id: 2,
            message_id: ((seq as i64) + 1) * 4,
            sequence: seq as i32,
            body: &body,
            padding: &padding,
        };
        last_packet = encrypt_message_with_key_id(&auth_key, key_id, msg, Direction::ClientToServer).unwrap();
    }
    report("encrypt_message_with_key_id_512k", total_bytes, t2.elapsed());

    let t3 = Instant::now();
    for _ in 0..chunks {
        let dec = decrypt_message_with_key_id(
            &auth_key,
            key_id,
            &last_packet,
            Direction::ClientToServer,
            2,
            16 * 1024 * 1024,
            false,
        )
        .unwrap();
        assert_eq!(dec.body.len(), chunk_size);
    }
    report("decrypt_message_with_key_id_512k", total_bytes, t3.elapsed());
}
