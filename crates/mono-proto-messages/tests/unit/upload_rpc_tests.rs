use super::*;

fn stock_policy() -> crate::transfer_policy::PolicyGuard {
    let policy = std::sync::Arc::new(crate::transfer_policy::TransferPolicy::stock());
    crate::transfer_policy::bind(policy)
}

fn temp_file(name: &str, size: usize) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "mono-proto-upload-{}-{}-{name}",
        std::process::id(),
        random_id(),
    ));
    std::fs::write(&path, vec![7_u8; size]).expect("fixture file");
    path
}

fn item(path: &std::path::Path, kind: &str) -> UploadItemDto {
    UploadItemDto {
        path: path.to_string_lossy().into_owned(),
        kind: kind.into(),
        mime_type: String::new(),
        file_name: "fixture.bin".into(),
        caption: String::new(),
        entities_json: None,
        duration: 0,
        width: 0,
        height: 0,
        random_id: 0,
        spoiler: false,
        ttl_seconds: None,
    }
}

#[test]
fn staging_hands_out_every_part_once() {
    let _policy = stock_policy();
    let path = temp_file("parts", FILE_PART_FAST * 2 + 3);
    let fixture = item(&path, "document");
    let mut staging = open_staging(&fixture).expect("staging");

    let first = staging.next_batch(2).expect("first").expect("read");
    assert_eq!(first.offset, 0);
    assert_eq!(first.parts_total, 3);
    assert_ne!(first.file_id, 0);
    assert_eq!(first.bytes.len(), 2);
    assert!(first.bytes.iter().all(|part| part.len() == FILE_PART_FAST));
    assert_eq!(staging.in_flight(), MAX_PARTS_IN_FLIGHT);
    assert!(!staging.is_complete());

    let second = staging.next_batch(2).expect("second").expect("read");
    assert_eq!(second.offset, 2);
    assert_eq!(second.bytes.len(), 1);
    assert_eq!(second.bytes[0].len(), 3);
    assert!(staging.is_complete());
    assert!(staging.next_batch(2).is_none());
    let _ = std::fs::remove_file(&path);
}

#[test]
fn refill_reads_exactly_one_part_after_acceptance_and_owner_check() {
    use mono_proto::latest::api::{BoolFalseConstructor, BoolTrueConstructor};

    let _policy = stock_policy();
    let path = temp_file("refill", FILE_PART_FAST * 2 + 3);
    let mut staging = open_staging(&item(&path, "document")).unwrap();
    assert_eq!(staging.next_batch(2).unwrap().unwrap().bytes.len(), 2);
    let accepted = || Ok(Bool::BoolTrue(BoolTrueConstructor {}));
    assert!(
        refill_upload_part(
            &mut staging,
            || panic!("rejected part"),
            || true,
            Ok(Bool::BoolFalse(BoolFalseConstructor {}))
        )
        .is_err()
    );
    assert!(
        refill_upload_part(
            &mut staging,
            || Err(MtprotoError::Message("stale owner".into())),
            || true,
            accepted()
        )
        .is_err()
    );
    let (index, bytes) = refill_upload_part(&mut staging, || Ok(()), || true, accepted())
        .unwrap()
        .unwrap();
    assert_eq!((index, bytes), (2, vec![7; 3]));
    assert!(
        refill_upload_part(&mut staging, || Ok(()), || true, accepted())
            .unwrap()
            .is_none()
    );
    drop(staging);
    let _ = std::fs::remove_file(&path);
}

struct TestUploadProgress<'a> {
    due: &'a std::cell::Cell<bool>,
    reports: Vec<(i32, i32)>,
}

impl UploadProgress for TestUploadProgress<'_> {
    fn refresh_due(&self) -> bool {
        self.due.get()
    }

    fn report(&mut self, _: &mut Snapshot, offset: i32, parts_total: i32) {
        assert!(self.due.replace(false));
        self.reports.push((offset, parts_total));
    }
}

#[test]
fn activity_refresh_drains_before_reporting_and_resumes_bounded_refill() {
    use mono_proto::latest::api::BoolTrueConstructor;
    use std::{cell::Cell, collections::VecDeque};

    let _policy = stock_policy();
    let path = temp_file("activity", FILE_PART_FAST * 6 + 3);
    let mut staging = open_staging(&item(&path, "document")).unwrap();
    staging.limit_in_flight(2);
    let mut snapshot = Snapshot::new(2, &mut mono_proto_session::OsRandom).unwrap();
    let due = Cell::new(true);
    let mut progress = TestUploadProgress {
        due: &due,
        reports: Vec::new(),
    };
    let mut accepted = Vec::new();
    let mut windows = Vec::new();
    save_streaming_windows(
        &mut snapshot,
        &mut staging,
        || Ok(()),
        Some(&mut progress),
        |_, staging, initial, mut check, refill| {
            let first = initial.offset;
            windows.push(first);
            let mut pending: VecDeque<_> = (first..)
                .zip(initial.bytes)
                .map(|(index, _)| index)
                .collect();
            // Complete the second part first to prove refill is independent of response order.
            let mut response = pending.pop_back();
            while let Some(index) = response {
                accepted.push(index);
                if index == 0 {
                    due.set(true);
                }
                if let Some((next, _)) = refill_upload_part(
                    staging,
                    &mut check,
                    refill,
                    Ok(Bool::BoolTrue(BoolTrueConstructor {})),
                )? {
                    pending.push_back(next);
                }
                assert!(pending.len() <= 2);
                response = pending.pop_front();
            }
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(windows, [0, 3]);
    assert_eq!(accepted, [1, 0, 2, 4, 3, 5, 6]);
    assert_eq!(progress.reports, [(0, 7), (3, 7)]);
    assert!(staging.is_complete());
    drop(staging);
    let _ = std::fs::remove_file(path);
}

#[test]
fn activity_refresh_does_not_mask_a_rejection_while_draining() {
    use mono_proto::latest::api::{BoolFalseConstructor, BoolTrueConstructor};
    use std::cell::Cell;

    let _policy = stock_policy();
    let path = temp_file("activity-rejected", FILE_PART_FAST * 3);
    let mut staging = open_staging(&item(&path, "document")).unwrap();
    staging.limit_in_flight(2);
    let mut snapshot = Snapshot::new(2, &mut mono_proto_session::OsRandom).unwrap();
    let due = Cell::new(true);
    let mut progress = TestUploadProgress {
        due: &due,
        reports: Vec::new(),
    };
    let result = save_streaming_windows(
        &mut snapshot,
        &mut staging,
        || Ok(()),
        Some(&mut progress),
        |_, staging, initial, mut check, refill| {
            assert_eq!(initial.offset, 0);
            due.set(true);
            assert!(
                refill_upload_part(
                    staging,
                    &mut check,
                    refill,
                    Ok(Bool::BoolTrue(BoolTrueConstructor {})),
                )?
                .is_none()
            );
            refill_upload_part(
                staging,
                check,
                refill,
                Ok(Bool::BoolFalse(BoolFalseConstructor {})),
            )
            .map(|_| ())
        },
    );
    assert_eq!(result.unwrap_err().to_string(), "upload part rejected");
    assert_eq!(progress.reports, [(0, 3)]);
    assert_eq!(staging.next, 2);
    drop(staging);
    let _ = std::fs::remove_file(path);
}

#[test]
fn cancellation_during_activity_report_prevents_upload_requests() {
    struct CancellingReport(u64);

    impl UploadProgress for CancellingReport {
        fn refresh_due(&self) -> bool {
            true
        }

        fn report(&mut self, _: &mut Snapshot, offset: i32, _: i32) {
            assert_eq!(offset, 0);
            crate::request_control::cancel(self.0);
        }
    }

    let _policy = stock_policy();
    let path = temp_file("activity-cancelled", FILE_PART_FAST);
    let mut staging = open_staging(&item(&path, "document")).unwrap();
    let mut snapshot = Snapshot::new(2, &mut mono_proto_session::OsRandom).unwrap();
    let id = crate::request_control::create();
    let result = crate::request_control::with_shared_binding(id, || {
        save_streaming_windows(
            &mut snapshot,
            &mut staging,
            || {
                crate::request_control::check()
                    .map_err(|_| MtprotoError::Message("request cancelled".into()))
            },
            Some(&mut CancellingReport(id)),
            |_, _, _, _, _| panic!("cancelled upload must not send"),
        )
    });
    crate::request_control::release(id);
    assert_eq!(result.unwrap_err().to_string(), "request cancelled");
    drop(staging);
    let _ = std::fs::remove_file(path);
}

#[test]
fn staging_rejects_oversized_photos_and_empty_files() {
    let photo = temp_file("big-photo", PHOTO_MAX as usize + 1);
    let Err(err) = open_staging(&item(&photo, "photo")) else {
        panic!("oversized photo must be rejected");
    };
    match err {
        MtprotoError::Message(m) => assert_eq!(m, "photo too large"),
        other => panic!("{other:?}"),
    }
    let empty = temp_file("empty", 0);
    let Err(err) = open_staging(&item(&empty, "document")) else {
        panic!("empty file must be rejected");
    };
    match err {
        MtprotoError::Message(m) => assert_eq!(m, "empty file"),
        other => panic!("{other:?}"),
    }
    let _ = std::fs::remove_file(&photo);
    let _ = std::fs::remove_file(&empty);
}

#[test]
fn a_missing_stored_part_is_retryable() {
    assert!(is_missing_file_part(&MtprotoError::Message(
        "RPC 400: FILE_PART_3_MISSING".into()
    )));
    assert!(is_missing_file_part(&MtprotoError::Message(
        "RPC 400: FILE_PARTS_INVALID".into()
    )));
    assert!(!is_missing_file_part(&MtprotoError::Message(
        "RPC 420: FLOOD_WAIT_3".into()
    )));
}

#[test]
fn part_size_matches_file_api() {
    let _policy = stock_policy();
    assert_eq!(part_count(1), 1);
    assert_eq!(part_count(FILE_PART_SMALL as u64), 1);
    assert_eq!(part_count(FILE_PART_FAST as u64), 1);
    assert_eq!(part_count(FILE_PART_FAST as u64 + 1), 2);
    assert!(!is_big_file(PHOTO_MAX));
    assert!(is_big_file(PHOTO_MAX + 1));
    assert!(!is_big_file(BIG_FILE_THRESHOLD));
    assert!(is_big_file(BIG_FILE_THRESHOLD + 1));
}

#[test]
fn normal_upload_uses_512kib_and_eight_in_flight() {
    let _policy = stock_policy();
    let limits = upload_limits(FILE_PART_FAST as u64 + 1, None);
    assert_eq!(limits.part_size, FILE_PART_FAST);
    assert_eq!(limits.in_flight, 8);

    let path = temp_file("normal", FILE_PART_FAST + 3);
    let mut staging = open_staging(&item(&path, "document")).expect("staging");
    assert_eq!(staging.in_flight(), 8);
    assert!(
        !staging
            .next_batch(staging.in_flight())
            .expect("batch")
            .expect("read")
            .big
    );
    let _ = std::fs::remove_file(&path);
}

#[test]
fn one_part_or_slow_link_uses_32kib_and_one_in_flight() {
    let _policy = stock_policy();
    let small = upload_limits(FILE_PART_SMALL as u64, None);
    assert_eq!(small.part_size, FILE_PART_SMALL);
    assert_eq!(small.in_flight, 1);

    let path = temp_file("small", FILE_PART_SMALL);
    let staging = open_staging(&item(&path, "document")).expect("staging");
    assert_eq!(staging.in_flight(), 1);
    let _ = std::fs::remove_file(&path);

    let slow = upload_limits(8 * 1024 * 1024, Some(SLOW_UPLOAD_RTT));
    assert_eq!(slow.part_size, FILE_PART_SMALL);
    assert_eq!(slow.in_flight, 1);
    let below = upload_limits(
        8 * 1024 * 1024,
        Some(SLOW_UPLOAD_RTT - std::time::Duration::from_millis(1)),
    );
    assert_eq!(below.part_size, FILE_PART_FAST);
    assert_eq!(below.in_flight, 8);
}

#[test]
fn album_rejects_mixed_and_too_long() {
    validate_album(&["photo", "video"]).expect("media album");
    validate_album(&["document", "document"]).expect("file album");
    let mixed = validate_album(&["photo", "document"]).expect_err("mixed");
    match mixed {
        MtprotoError::Message(m) => assert_eq!(m, "MEDIA_GROUPED_INVALID"),
        other => panic!("{other:?}"),
    }
    let kinds = vec!["photo"; 11];
    let too_long = validate_album(&kinds).expect_err("cap");
    match too_long {
        MtprotoError::Message(m) => assert_eq!(m, "MULTI_MEDIA_TOO_LONG"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn slow_network_preserves_large_file_support_and_premium_part_limit() {
    let policy = std::sync::Arc::new(crate::transfer_policy::TransferPolicy::stock());
    let _guard = crate::transfer_policy::bind(policy.clone());
    let path = temp_file("premium-parts", 1);
    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_len(4_001 * FILE_PART_FAST as u64).unwrap();
    assert!(open_staging_with_rtt(&item(&path, "document"), Some(SLOW_UPLOAD_RTT)).is_err());
    policy
        .premium
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let staging = open_staging_with_rtt(&item(&path, "document"), Some(SLOW_UPLOAD_RTT)).unwrap();
    assert_eq!(staging.parts_total, 4_001);
    assert_eq!(staging.part_size, FILE_PART_FAST);
    assert_eq!(staging.in_flight(), 1);
    drop(staging);
    drop(file);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn album_entry_preserves_caption_entities_and_literal_fallback() {
    let mut fixture = item(std::path::Path::new("fixture.jpg"), "photo");
    fixture.caption = "🙂 title".into();
    fixture.random_id = 7;
    let input = InputFile::InputFile(InputFileConstructor {
        id: 42,
        parts: 1,
        name: "fixture.jpg".into(),
        md5_checksum: String::new(),
    });
    fixture.entities_json = Some(r#"[{"kind":"italic","offset":3,"length":5}]"#.into());
    let InputSingleMedia::InputSingleMedia(styled) = album_entry(
        &fixture,
        input_media(&fixture, input.clone()).unwrap(),
        &HashMap::default(),
    )
    .unwrap();
    assert_eq!(styled.message, fixture.caption);
    assert_eq!(styled.random_id, 7);
    assert_eq!(styled.flags, InputSingleMediaConstructor::ENTITIES_FLAG);
    let Vector::Vector(entities) = *styled.entities.unwrap();
    assert_eq!(entities.field_0, 1);
    let mono_proto::latest::api::MessageEntity::MessageEntityItalic(entity) = &*entities.field_1[0]
    else {
        panic!("italic");
    };
    assert_eq!((entity.offset, entity.length), (3, 5));
    fixture.caption = "mediatek,gpio_usage_mapping".into();
    fixture.entities_json = None;
    let InputSingleMedia::InputSingleMedia(literal) = album_entry(
        &fixture,
        input_media(&fixture, input.clone()).unwrap(),
        &HashMap::default(),
    )
    .unwrap();
    assert_eq!(literal.message, fixture.caption);
    assert_eq!(literal.flags, 0);
    assert!(literal.entities.is_none());
    fixture.entities_json = Some("invalid".into());
    assert!(
        album_entry(
            &fixture,
            input_media(&fixture, input.clone()).unwrap(),
            &HashMap::default()
        )
        .is_err()
    );
    fixture.caption.clear();
    fixture.entities_json = None;
    let peers = [(
        7,
        CachedPeer {
            kind: crate::peers::PeerKind::User,
            id: 7,
            access_hash: 99,
            min_hash: false,
        },
    )]
    .into_iter()
    .collect();
    let input = InputFile::InputFile(InputFileConstructor {
        id: 42,
        parts: 1,
        name: "fixture.bin".into(),
        md5_checksum: String::new(),
    });
    for kind in ["photo", "video", "document"] {
        fixture.kind = kind.into();
        let request = replacement_media_request(
            &peers,
            7,
            37,
            kind,
            &fixture,
            input.clone(),
            true,
            Some(60),
            true,
        )
        .unwrap();
        assert_eq!(
            request.flags,
            MessagesEditMessageRequest::MEDIA_FLAG | MessagesEditMessageRequest::INVERT_MEDIA_FLAG
        );
        assert!(request.invert_media.is_some());
        assert_eq!(request.id, 37);
        assert!(
            request.message.is_none()
                && request.entities.is_none()
                && request.schedule_date.is_none()
        );
        match *request.media.unwrap() {
            InputMedia::InputMediaUploadedPhoto(media) => {
                assert!(media.spoiler.is_some());
                assert_eq!(media.ttl_seconds, Some(60));
                assert_ne!(
                    media.flags & InputMediaUploadedPhotoConstructor::SPOILER_FLAG,
                    0
                );
                assert_ne!(
                    media.flags & InputMediaUploadedPhotoConstructor::TTL_SECONDS_FLAG,
                    0
                );
            }
            InputMedia::InputMediaUploadedDocument(media) => {
                assert!(media.spoiler.is_some());
                assert_eq!(media.ttl_seconds, Some(60));
                assert_eq!(media.force_file.is_some(), kind == "document");
                assert_ne!(
                    media.flags & InputMediaUploadedDocumentConstructor::SPOILER_FLAG,
                    0
                );
                assert_ne!(
                    media.flags & InputMediaUploadedDocumentConstructor::TTL_SECONDS_FLAG,
                    0
                );
            }
            _ => panic!("replacement media"),
        }
        assert!(
            replacement_media_request(
                &peers,
                7,
                37,
                "audio",
                &fixture,
                input.clone(),
                false,
                None,
                false
            )
            .is_err()
        );
        assert!(
            replacement_media_request(
                &peers,
                7,
                0,
                kind,
                &fixture,
                input.clone(),
                false,
                None,
                false
            )
            .is_err()
        );
        assert!(
            replacement_media_request(
                &peers,
                7,
                37,
                kind,
                &fixture,
                input.clone(),
                false,
                Some(0),
                false
            )
            .is_err()
        );
    }
    fixture.kind = "photo".into();
    assert!(
        replacement_media_request(
            &peers,
            7,
            37,
            "video",
            &fixture,
            input.clone(),
            false,
            None,
            false
        )
        .is_err()
    );
    fixture.caption = "must not silently consume a caption edit".into();
    assert!(
        replacement_media_request(&peers, 7, 37, "photo", &fixture, input, false, None, false)
            .is_err()
    );
}

fn synthetic_pcm_wav(sample_rate: u32, duration_ms: u32) -> Vec<u8> {
    let total_frames = (sample_rate * duration_ms) / 1000;
    let data_bytes = total_frames * 2;
    let riff_size = 36 + data_bytes;
    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&riff_size.to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    for i in 0..total_frames {
        let amp = if i < total_frames / 2 { 4_000 } else { 24_000 };
        let sample: i16 = if (i / 8) % 2 == 0 { amp } else { -amp };
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    wav
}

#[test]
fn voice_upload_builds_audio_attribute_with_mime_and_optional_waveform() {
    use mono_proto::codec::TlEncode;

    let input = InputFile::InputFile(InputFileConstructor {
        id: 101,
        parts: 1,
        name: "voice.ogg".into(),
        md5_checksum: String::new(),
    });

    // OGG voice note without local WAV file: audio/ogg and no waveform flag.
    let mut ogg_item = item(std::path::Path::new("voice.ogg"), "voice");
    ogg_item.file_name = "voice.ogg".into();
    ogg_item.duration = 7;
    let InputMedia::InputMediaUploadedDocument(ogg_doc) =
        input_media(&ogg_item, input.clone()).unwrap()
    else {
        panic!("expected uploaded document for voice");
    };
    assert_eq!(ogg_doc.mime_type, "audio/ogg");
    assert_eq!(ogg_doc.flags, 0);
    assert!(ogg_doc.force_file.is_none());
    let Vector::Vector(attrs) = *ogg_doc.attributes;
    let audio = attrs
        .field_1
        .iter()
        .find_map(|attr| match attr.as_ref() {
            DocumentAttribute::DocumentAttributeAudio(a) => Some(a),
            _ => None,
        })
        .expect("DocumentAttributeAudio");
    assert!(audio.voice.is_some());
    assert_eq!(audio.duration, 7);
    assert!(audio.waveform.is_none());
    assert_eq!(audio.flags, DocumentAttributeAudioConstructor::VOICE_FLAG);
    let mut encoded = mono_proto::codec::Encoder::new();
    audio
        .encode(&mut encoded)
        .expect("TL encode ogg audio attribute");

    let packed = pack_5bit_waveform(&[0., 0.25, 0.5, 1.]);
    let InputMedia::InputMediaUploadedDocument(recorded) =
        uploaded_document(&ogg_item, input.clone(), false, Some(&packed))
    else {
        panic!("expected recorded voice document");
    };
    let Vector::Vector(attributes) = *recorded.attributes;
    let recorded_audio = attributes
        .field_1
        .iter()
        .find_map(|attribute| match attribute.as_ref() {
            DocumentAttribute::DocumentAttributeAudio(audio) => Some(audio),
            _ => None,
        })
        .unwrap();
    assert_eq!(recorded.mime_type, "audio/ogg");
    assert_eq!(recorded_audio.duration, 7);
    assert_eq!(recorded_audio.waveform.as_deref(), Some(packed.as_slice()));
    assert_eq!(
        recorded_audio.flags,
        DocumentAttributeAudioConstructor::VOICE_FLAG
            | DocumentAttributeAudioConstructor::WAVEFORM_FLAG
    );
    recorded_audio
        .encode(&mut mono_proto::codec::Encoder::new())
        .unwrap();

    // Local WAV voice note: audio/wav, WAV-derived duration fallback, and 5-bit waveform.
    let wav_path = temp_file("voice.wav", 0);
    std::fs::write(&wav_path, synthetic_pcm_wav(16_000, 2_000)).unwrap();
    let mut wav_item = item(&wav_path, "voice");
    wav_item.file_name = "voice.wav".into();
    wav_item.duration = 0;
    let InputMedia::InputMediaUploadedDocument(wav_doc) =
        input_media(&wav_item, input.clone()).unwrap()
    else {
        panic!("expected uploaded document for wav voice");
    };
    assert_eq!(wav_doc.mime_type, "audio/wav");
    let Vector::Vector(wav_attrs) = *wav_doc.attributes;
    let wav_audio = wav_attrs
        .field_1
        .iter()
        .find_map(|attr| match attr.as_ref() {
            DocumentAttribute::DocumentAttributeAudio(a) => Some(a),
            _ => None,
        })
        .expect("DocumentAttributeAudio");
    assert!(wav_audio.voice.is_some());
    assert_eq!(wav_audio.duration, 2);
    assert_eq!(
        wav_audio.flags,
        DocumentAttributeAudioConstructor::VOICE_FLAG
            | DocumentAttributeAudioConstructor::WAVEFORM_FLAG
    );
    let waveform = wav_audio.waveform.as_ref().expect("5-bit waveform");
    assert_eq!(waveform.len(), (VOICE_WAVEFORM_SAMPLES * 5).div_ceil(8));
    let first_sample = waveform[0] & 0x1F;
    let last_bit = (VOICE_WAVEFORM_SAMPLES - 1) * 5;
    let lo = u16::from(waveform[last_bit / 8]);
    let hi = waveform
        .get(last_bit / 8 + 1)
        .copied()
        .map(u16::from)
        .unwrap_or(0);
    let last_sample = ((lo | (hi << 8)) >> (last_bit % 8)) & 0x1F;
    assert!(last_sample > u16::from(first_sample));
    let mut wav_encoded = mono_proto::codec::Encoder::new();
    wav_audio
        .encode(&mut wav_encoded)
        .expect("TL encode wav audio attribute");

    // Explicit mime_type overrides extension inference, and voice is rejected in albums.
    wav_item.mime_type = "audio/ogg".into();
    wav_item.duration = 9;
    let InputMedia::InputMediaUploadedDocument(override_doc) =
        input_media(&wav_item, input).unwrap()
    else {
        panic!("expected uploaded document");
    };
    assert_eq!(override_doc.mime_type, "audio/ogg");
    assert!(validate_album(&["voice", "voice"]).is_err());

    let _ = std::fs::remove_file(&wav_path);
}

fn input_file() -> InputFile {
    InputFile::InputFile(InputFileConstructor {
        id: 42,
        parts: 1,
        name: "fixture.bin".into(),
        md5_checksum: String::new(),
    })
}

#[test]
fn input_media_applies_spoiler_and_ttl() {
    for kind in ["photo", "video", "document"] {
        let mut fixture = item(std::path::Path::new("fixture.bin"), kind);
        fixture.spoiler = true;
        fixture.ttl_seconds = Some(3600);
        match input_media(&fixture, input_file()).unwrap() {
            InputMedia::InputMediaUploadedPhoto(media) => {
                assert_eq!(kind, "photo");
                assert!(media.spoiler.is_some());
                assert_eq!(media.ttl_seconds, Some(3600));
                assert_eq!(
                    media.flags,
                    InputMediaUploadedPhotoConstructor::SPOILER_FLAG
                        | InputMediaUploadedPhotoConstructor::TTL_SECONDS_FLAG
                );
            }
            InputMedia::InputMediaUploadedDocument(media) => {
                assert!(matches!(kind, "video" | "document"));
                assert!(media.spoiler.is_some());
                assert_eq!(media.ttl_seconds, Some(3600));
                let mut expected = InputMediaUploadedDocumentConstructor::SPOILER_FLAG
                    | InputMediaUploadedDocumentConstructor::TTL_SECONDS_FLAG;
                if kind == "document" {
                    expected |= InputMediaUploadedDocumentConstructor::FORCE_FILE_FLAG;
                    assert!(media.force_file.is_some());
                }
                assert_eq!(media.flags, expected);
            }
            _ => panic!("uploaded media"),
        }

        fixture.spoiler = false;
        fixture.ttl_seconds = None;
        match input_media(&fixture, input_file()).unwrap() {
            InputMedia::InputMediaUploadedPhoto(media) => {
                assert!(media.spoiler.is_none());
                assert_eq!(media.ttl_seconds, None);
                assert_eq!(media.flags, 0);
            }
            InputMedia::InputMediaUploadedDocument(media) => {
                assert!(media.spoiler.is_none());
                assert_eq!(media.ttl_seconds, None);
                assert_eq!(
                    media.flags,
                    if kind == "document" {
                        InputMediaUploadedDocumentConstructor::FORCE_FILE_FLAG
                    } else {
                        0
                    }
                );
            }
            _ => panic!("uploaded media"),
        }
    }
}

#[test]
fn input_media_rejects_voice_spoiler_ttl_and_out_of_range_ttl() {
    let mut voice = item(std::path::Path::new("voice.ogg"), "voice");
    voice.spoiler = true;
    assert!(input_media(&voice, input_file()).is_err());
    assert!(open_staging(&voice).is_err());
    voice.spoiler = false;
    voice.ttl_seconds = Some(60);
    assert!(input_media(&voice, input_file()).is_err());
    assert!(open_staging(&voice).is_err());

    let mut photo = item(std::path::Path::new("fixture.jpg"), "photo");
    for ttl in [0, -5, 86_401] {
        photo.ttl_seconds = Some(ttl);
        assert!(input_media(&photo, input_file()).is_err(), "ttl {ttl}");
        assert!(open_staging(&photo).is_err(), "ttl {ttl}");
    }
    for ttl in [1, 86_400] {
        photo.ttl_seconds = Some(ttl);
        assert!(input_media(&photo, input_file()).is_ok(), "ttl {ttl}");
    }
}

#[test]
fn committed_album_media_preserves_spoiler_and_ttl() {
    use mono_proto::latest::api::{
        DocumentConstructor, MessageMediaDocumentConstructor, MessageMediaPhotoConstructor,
        PhotoConstructor,
    };

    let photo_media = MessageMedia::MessageMediaPhoto(MessageMediaPhotoConstructor {
        flags: 0,
        spoiler: None,
        live_photo: None,
        photo: Some(Box::new(Photo::Photo(PhotoConstructor {
            flags: 0,
            has_stickers: None,
            id: 11,
            access_hash: 22,
            file_reference: vec![1, 2, 3],
            date: 0,
            sizes: Box::new(Vector::Vector(VectorConstructor {
                field_0: 0,
                field_1: Vec::new(),
            })),
            video_sizes: None,
            dc_id: 2,
        }))),
        ttl_seconds: None,
        video: None,
    });
    let InputMedia::InputMediaPhoto(committed) =
        committed_album_media(&photo_media, true, Some(60)).unwrap()
    else {
        panic!("committed photo");
    };
    assert!(committed.spoiler.is_some());
    assert_eq!(committed.ttl_seconds, Some(60));
    assert_eq!(
        committed.flags,
        InputMediaPhotoConstructor::SPOILER_FLAG | InputMediaPhotoConstructor::TTL_SECONDS_FLAG
    );
    let InputPhoto::InputPhoto(id) = *committed.id else {
        panic!("input photo id");
    };
    assert_eq!((id.id, id.access_hash), (11, 22));
    assert_eq!(id.file_reference, vec![1, 2, 3]);

    let document_media = MessageMedia::MessageMediaDocument(MessageMediaDocumentConstructor {
        flags: 0,
        nopremium: None,
        spoiler: None,
        video: None,
        round: None,
        voice: None,
        document: Some(Box::new(Document::Document(DocumentConstructor {
            flags: 0,
            id: 33,
            access_hash: 44,
            file_reference: vec![4, 5],
            date: 0,
            mime_type: "video/mp4".into(),
            size: 100,
            thumbs: None,
            video_thumbs: None,
            dc_id: 2,
            attributes: Box::new(Vector::Vector(VectorConstructor {
                field_0: 0,
                field_1: Vec::new(),
            })),
        }))),
        alt_documents: None,
        video_cover: None,
        video_timestamp: None,
        ttl_seconds: None,
    });
    let InputMedia::InputMediaDocument(committed) =
        committed_album_media(&document_media, true, Some(60)).unwrap()
    else {
        panic!("committed document");
    };
    assert!(committed.spoiler.is_some());
    assert_eq!(committed.ttl_seconds, Some(60));
    assert_eq!(
        committed.flags,
        InputMediaDocumentConstructor::SPOILER_FLAG
            | InputMediaDocumentConstructor::TTL_SECONDS_FLAG
    );
    let InputDocument::InputDocument(id) = *committed.id else {
        panic!("input document id");
    };
    assert_eq!((id.id, id.access_hash), (33, 44));
    assert_eq!(id.file_reference, vec![4, 5]);

    let InputMedia::InputMediaPhoto(plain) =
        committed_album_media(&photo_media, false, None).unwrap()
    else {
        panic!("plain committed photo");
    };
    assert!(plain.spoiler.is_none());
    assert_eq!(plain.ttl_seconds, None);
    assert_eq!(plain.flags, 0);
    assert!(committed_album_media(&photo_media, false, Some(86_401)).is_err());
}
