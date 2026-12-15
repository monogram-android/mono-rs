use super::*;
use crate::{construct::create_client, registry::destroy_client};
use mono_proto::latest::api::FileHashConstructor;
use sha2::{Digest, Sha256};
use std::cell::Cell;
use std::collections::{BTreeSet, VecDeque};
use std::path::PathBuf;

struct Fixture {
    root: PathBuf,
    dest: PathBuf,
    job: media::CdnRedirect,
    encrypted: Vec<u8>,
}

impl Fixture {
    fn new(label: &str) -> Self {
        let id = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("monogram-cdn-{label}-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let dest = root.join("file");
        std::fs::write(&dest, b"original").unwrap();
        let bytes = b"verified CDN bytes";
        let job = media::CdnRedirect {
            dc_id: 203,
            file_token: vec![1],
            encryption_key: vec![7; 32],
            encryption_iv: vec![9; 16],
            offset: 0,
            file_hashes: vec![FileHash::FileHash(FileHashConstructor {
                offset: 0,
                limit: bytes.len() as i32,
                hash: Sha256::digest(bytes).to_vec(),
            })],
        };
        let mut encrypted = bytes.to_vec();
        media::decrypt_cdn_part(&job.encryption_key, &job.encryption_iv, 0, &mut encrypted)
            .unwrap();
        Self {
            root,
            dest,
            job,
            encrypted,
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn fetch_in_order(
    mut reply: impl FnMut(i64) -> CdnPartResult,
) -> impl FnMut(Vec<i64>, &mut CdnPartConsumer<'_>) -> Result<(), MtprotoError> {
    move |offsets, consume| {
        let mut pending = VecDeque::from(offsets);
        while let Some(offset) = pending.pop_front() {
            if let Some(refill) = consume(offset, reply(offset))? {
                pending.push_back(refill);
            }
        }
        Ok(())
    }
}

#[test]
fn verified_cdn_transfer_stages_then_publishes_through_session_guard() {
    let fixture = Fixture::new("verified");
    let handle = create_client(
        1,
        "fixture".into(),
        fixture.root.join("session").display().to_string(),
    );
    let client = get_client(handle).unwrap();
    let session = client.data.lock().home_session_id;
    let staged = media::StagedDownload::new(&fixture.dest).unwrap();
    let result = mono_proto_media::download::with_download_byte_limit(1, || {
        cdn_or_origin(
            || {
                receive_cdn_parts(
                    &fixture.job,
                    &fixture.dest,
                    &staged,
                    fetch_in_order(|_| Ok(Ok(fixture.encrypted.clone()))),
                    |_| panic!("unexpected reupload"),
                )
            },
            || panic!("byte-limit rejection must not retry against the origin"),
        )
    });
    assert_eq!(
        result.unwrap_err().to_string(),
        mono_proto_media::download::DOWNLOAD_BYTE_LIMIT,
    );
    assert_eq!(std::fs::metadata(staged.path()).unwrap().len(), 0);
    receive_cdn_parts(
        &fixture.job,
        &fixture.dest,
        &staged,
        fetch_in_order(|_| Ok(Ok(fixture.encrypted.clone()))),
        |_| panic!("unexpected reupload"),
    )
    .unwrap();
    assert_eq!(std::fs::read(&fixture.dest).unwrap(), b"original");
    assert_eq!(std::fs::read(staged.path()).unwrap(), b"verified CDN bytes");
    publish_media(&client, session, staged, &fixture.dest).unwrap();
    assert_eq!(std::fs::read(&fixture.dest).unwrap(), b"verified CDN bytes");
    destroy_client(handle);
}

#[test]
fn corrupt_or_missing_cdn_hashes_never_write_and_fall_back_to_origin() {
    for missing in [false, true] {
        let mut fixture = Fixture::new(if missing { "missing" } else { "corrupt" });
        if missing {
            fixture.job.file_hashes.clear();
        } else {
            fixture.encrypted[0] ^= 1;
        }
        let fallback = Cell::new(0);
        let staged = media::StagedDownload::new(&fixture.dest).unwrap();
        let partial = staged.path().to_path_buf();
        cdn_or_origin(
            || {
                let result = receive_cdn_parts(
                    &fixture.job,
                    &fixture.dest,
                    &staged,
                    fetch_in_order(|_| Ok(Ok(fixture.encrypted.clone()))),
                    |_| panic!("unexpected reupload"),
                );
                assert!(result.is_err());
                assert!(std::fs::read(staged.path()).unwrap().is_empty());
                assert_eq!(std::fs::read(&fixture.dest).unwrap(), b"original");
                drop(staged);
                result
            },
            || {
                assert!(!media::cdn_supported());
                assert!(!partial.exists());
                fallback.set(fallback.get() + 1);
                std::fs::write(&fixture.dest, b"origin verified").unwrap();
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(fallback.get(), 1);
        assert!(media::cdn_supported());
        assert_eq!(std::fs::read(&fixture.dest).unwrap(), b"origin verified");
    }
}

#[test]
fn cdn_hashes_are_verified_across_a_full_part_and_short_tail() {
    let mut fixture = Fixture::new("multi-part");
    let full = vec![42; CDN_CHUNK as usize];
    let tail = b"tail";
    let next = i64::from(CDN_CHUNK);
    fixture.job.file_hashes = [(0, full.as_slice()), (next, tail.as_slice())]
        .into_iter()
        .map(|(offset, bytes)| {
            FileHash::FileHash(FileHashConstructor {
                offset,
                limit: bytes.len() as i32,
                hash: Sha256::digest(bytes).to_vec(),
            })
        })
        .collect();
    let staged = media::StagedDownload::new(&fixture.dest).unwrap();
    let mut offsets = Vec::new();
    receive_cdn_parts(
        &fixture.job,
        &fixture.dest,
        &staged,
        fetch_in_order(|offset| {
            if offset > next {
                return Err(MtprotoError::Message("speculative part after tail".into()));
            }
            offsets.push(offset);
            let mut bytes = if offset == 0 {
                full.clone()
            } else {
                tail.to_vec()
            };
            media::decrypt_cdn_part(
                &fixture.job.encryption_key,
                &fixture.job.encryption_iv,
                offset,
                &mut bytes,
            )?;
            Ok(Ok(bytes))
        }),
        |_| panic!("unexpected reupload"),
    )
    .unwrap();
    assert_eq!(offsets, vec![0, next]);
    assert_eq!(
        std::fs::read(staged.path()).unwrap(),
        [full.as_slice(), tail].concat()
    );
}

#[test]
fn repeated_reuploads_are_bounded_and_cleanup_staging() {
    let fixture = Fixture::new("reupload");
    let staged = media::StagedDownload::new(&fixture.dest).unwrap();
    let partial = staged.path().to_path_buf();
    let fetches = Cell::new(0);
    let reuploads = Cell::new(0);
    let result = receive_cdn_parts(
        &fixture.job,
        &fixture.dest,
        &staged,
        fetch_in_order(|offset| {
            if offset == 0 {
                fetches.set(fetches.get() + 1);
                Ok(Err(vec![2]))
            } else {
                Err(MtprotoError::Message(
                    "speculative part beyond reupload".into(),
                ))
            }
        }),
        |_| {
            reuploads.set(reuploads.get() + 1);
            Ok(())
        },
    );
    assert!(result.is_err());
    assert_eq!(fetches.get(), 4);
    assert_eq!(reuploads.get(), 3);
    assert!(std::fs::read(staged.path()).unwrap().is_empty());
    drop(staged);
    assert!(!partial.exists());
    assert_eq!(std::fs::read(&fixture.dest).unwrap(), b"original");
}

#[test]
fn cancellation_after_fetch_prevents_writing_or_publication() {
    let fixture = Fixture::new("cancel");
    let staged = media::StagedDownload::new(&fixture.dest).unwrap();
    let partial = staged.path().to_path_buf();
    let result = receive_cdn_parts(
        &fixture.job,
        &fixture.dest,
        &staged,
        fetch_in_order(|_| {
            std::fs::write(media::cancel_marker(&fixture.dest), b"").unwrap();
            Ok(Ok(fixture.encrypted.clone()))
        }),
        |_| panic!("unexpected reupload"),
    );
    assert!(result.is_err());
    assert!(std::fs::read(staged.path()).unwrap().is_empty());
    drop(staged);
    assert!(!partial.exists());
    assert_eq!(std::fs::read(&fixture.dest).unwrap(), b"original");
}

#[test]
fn session_replacement_during_fetch_prevents_publication() {
    let fixture = Fixture::new("session");
    let handle = create_client(
        1,
        "fixture".into(),
        fixture.root.join("session").display().to_string(),
    );
    let client = get_client(handle).unwrap();
    let session = client.data.lock().home_session_id;
    let staged = media::StagedDownload::new(&fixture.dest).unwrap();
    let partial = staged.path().to_path_buf();
    receive_cdn_parts(
        &fixture.job,
        &fixture.dest,
        &staged,
        fetch_in_order(|_| {
            client.data.lock().home_session_id = session.wrapping_add(1);
            Ok(Ok(fixture.encrypted.clone()))
        }),
        |_| panic!("unexpected reupload"),
    )
    .unwrap();
    assert!(publish_media(&client, session, staged, &fixture.dest).is_err());
    assert!(!partial.exists());
    assert_eq!(std::fs::read(&fixture.dest).unwrap(), b"original");
    destroy_client(handle);
}

#[test]
fn cdn_refills_on_out_of_order_completions_and_truncates_verified_speculation() {
    let mut fixture = Fixture::new("rolling");
    let chunk = i64::from(CDN_CHUNK);
    let mut parts: Vec<_> = (0..8).map(|byte| vec![byte; CDN_CHUNK as usize]).collect();
    parts[6].truncate(11);
    fixture.job.file_hashes = parts
        .iter()
        .enumerate()
        .map(|(index, bytes)| {
            FileHash::FileHash(FileHashConstructor {
                offset: index as i64 * chunk,
                limit: bytes.len() as i32,
                hash: Sha256::digest(bytes).to_vec(),
            })
        })
        .collect();
    let staged = media::StagedDownload::new(&fixture.dest).unwrap();
    receive_cdn_parts(
        &fixture.job,
        &fixture.dest,
        &staged,
        |offsets, consume| {
            assert_eq!(offsets, vec![0, chunk, 2 * chunk, 3 * chunk]);
            let mut pending = BTreeSet::from_iter(offsets);
            for (index, refill_index) in [
                (1, Some(4)),
                (4, Some(5)),
                (5, Some(6)),
                (3, Some(7)),
                (7, Some(8)),
                (6, None),
                (8, None),
                (2, None),
                (0, None),
            ] {
                let offset = index as i64 * chunk;
                assert!(pending.remove(&offset));
                let part = if let Some(mut bytes) = parts.get(index).cloned() {
                    media::decrypt_cdn_part(
                        &fixture.job.encryption_key,
                        &fixture.job.encryption_iv,
                        offset,
                        &mut bytes,
                    )?;
                    Ok(Ok(bytes))
                } else {
                    Err(MtprotoError::Message("speculative part after tail".into()))
                };
                let refill = consume(offset, part)?;
                assert_eq!(refill, refill_index.map(|index| index * chunk));
                pending.extend(refill);
                assert!(pending.len() <= CDN_PARTS);
            }
            assert!(pending.is_empty());
            Ok(())
        },
        |_| panic!("unexpected reupload"),
    )
    .unwrap();
    assert_eq!(std::fs::read(&fixture.dest).unwrap(), b"original");
    assert_eq!(std::fs::read(staged.path()).unwrap(), parts[..7].concat());
}

#[test]
fn cdn_reupload_drains_the_window_and_retries_from_the_blocked_offset() {
    let mut fixture = Fixture::new("resume-reupload");
    let chunk = i64::from(CDN_CHUNK);
    let full = vec![23; CDN_CHUNK as usize];
    let tail = b"tail";
    fixture.job.file_hashes = [(0, full.as_slice()), (chunk, tail.as_slice())]
        .into_iter()
        .map(|(offset, bytes)| {
            FileHash::FileHash(FileHashConstructor {
                offset,
                limit: bytes.len() as i32,
                hash: Sha256::digest(bytes).to_vec(),
            })
        })
        .collect();
    let encode = |offset, bytes: &[u8]| {
        let mut part = bytes.to_vec();
        media::decrypt_cdn_part(
            &fixture.job.encryption_key,
            &fixture.job.encryption_iv,
            offset,
            &mut part,
        )?;
        Ok(Ok(part))
    };
    let staged = media::StagedDownload::new(&fixture.dest).unwrap();
    let drained = Cell::new(false);
    let reuploaded = Cell::new(false);
    mono_proto_media::download::with_download_byte_limit(chunk + tail.len() as i64, || {
        receive_cdn_parts(
            &fixture.job,
            &fixture.dest,
            &staged,
            |offsets, consume| {
                if !reuploaded.get() {
                    assert_eq!(offsets, [0, chunk]);
                    assert_eq!(consume(chunk, Ok(Err(vec![2])))?, None);
                    assert_eq!(consume(0, encode(0, &full))?, None);
                    drained.set(true);
                } else {
                    assert_eq!(offsets, [chunk]);
                    assert_eq!(consume(chunk, encode(chunk, tail))?, None);
                }
                Ok(())
            },
            |token| {
                assert!(drained.get());
                assert!(!reuploaded.replace(true));
                assert_eq!(token, vec![2]);
                assert_eq!(
                    std::fs::metadata(staged.path()).unwrap().len(),
                    chunk as u64
                );
                Ok(())
            },
        )
    })
    .unwrap();
    assert!(reuploaded.get());
    assert_eq!(
        std::fs::read(staged.path()).unwrap(),
        [full.as_slice(), tail].concat()
    );
}
