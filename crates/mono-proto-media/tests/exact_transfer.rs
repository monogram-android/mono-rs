use mono_proto_media::exact_transfer::{
    sha256_bytes, sha256_file, transfer_exact, transfer_exact_with_validator,
};
use std::{cell::Cell, fs, io};

#[test]
fn prepublication_failures_clean_up() {
    use io::ErrorKind::*;
    for expected in [InvalidData, Interrupted, AlreadyExists] {
        let dir = tempfile::tempdir().unwrap();
        let dst = dir.path().join("photo");
        let chunks = Cell::new(0);
        let stop = Cell::new(false);
        let result = transfer_exact_with_validator(
            &dst,
            2,
            2,
            1,
            |_, _| {
                chunks.set(chunks.get() + 1);
                Ok(vec![1])
            },
            || stop.get(),
            || {
                assert_eq!(chunks.get(), 2);
                assert!(!dst.exists());
                match expected {
                    InvalidData => return Err(InvalidData.into()),
                    Interrupted => stop.set(true),
                    _ => fs::write(&dst, b"winner")?,
                }
                Ok(())
            },
        );
        assert_eq!(result.unwrap_err().kind(), expected);
        let raced = expected == AlreadyExists;
        assert_eq!(
            fs::read_dir(dir.path()).unwrap().count(),
            usize::from(raced)
        );
        if raced {
            assert_eq!(fs::read(dst).unwrap(), b"winner");
        }
    }
}

#[test]
fn scripted_transfers() {
    for case in [
        "oversized",
        "short",
        "failed",
        "cancelled",
        "exact",
        "existing",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let dst = dir.path().join("photo");
        let stop = Cell::new(false);
        let mut calls = Vec::new();
        let result = transfer_exact(
            &dst,
            3,
            3,
            2,
            |offset, count| {
                calls.push((offset, count));
                assert!(!dst.exists());
                if offset == 0 {
                    return Ok(b"ab".to_vec());
                }
                match case {
                    "oversized" => return Ok(vec![0; 2]),
                    "short" => return Ok(vec![]),
                    "failed" => return Err(io::Error::other("reader failed")),
                    "cancelled" => stop.set(true),
                    "existing" => fs::write(&dst, b"original")?,
                    _ => (),
                }
                Ok(vec![b'c'])
            },
            || stop.get(),
        );
        assert_eq!(calls, [(0, 2), (2, 1)]);
        assert_eq!(result.is_ok(), case == "exact", "{case}: {result:?}");
        let published = matches!(case, "exact" | "existing");
        assert_eq!(
            fs::read_dir(dir.path()).unwrap().count(),
            usize::from(published)
        );
        if published {
            assert_eq!(
                fs::read(dst).unwrap(),
                if case == "exact" {
                    &b"abc"[..]
                } else {
                    b"original"
                }
            );
        }
    }
}

#[test]
fn disk_full_cleans_staging_and_retry_verifies_digest() {
    let dir = tempfile::tempdir().unwrap();
    let dst = dir.path().join("photo");
    let payload: Vec<u8> = (0..1024u32).map(|i| ((i * 31 + 7) & 0xff) as u8).collect();
    let expected_digest = sha256_bytes(&payload);

    let failed = transfer_exact(
        &dst,
        payload.len() as u64,
        payload.len() as u64,
        256,
        |offset, count| {
            if offset >= 512 {
                return Err(io::Error::new(io::ErrorKind::StorageFull, "disk full"));
            }
            let start = offset as usize;
            Ok(payload[start..start + count].to_vec())
        },
        || false,
    )
    .unwrap_err();
    assert_eq!(failed.kind(), io::ErrorKind::StorageFull);
    assert!(!dst.exists());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);

    transfer_exact(
        &dst,
        payload.len() as u64,
        payload.len() as u64,
        256,
        |offset, count| {
            let start = offset as usize;
            Ok(payload[start..start + count].to_vec())
        },
        || false,
    )
    .unwrap();
    assert_eq!(fs::read(&dst).unwrap(), payload);
    assert_eq!(sha256_file(&dst).unwrap(), expected_digest);
}
