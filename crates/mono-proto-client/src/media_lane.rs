pub fn split_even_odd_request_indices(offsets: &[i64], chunk: i32) -> (Vec<usize>, Vec<usize>) {
    let step = i64::from(chunk.max(1));
    let mut even = Vec::new();
    let mut odd = Vec::new();
    for (index, offset) in offsets.iter().enumerate() {
        if (*offset / step) % 2 == 0 {
            even.push(index);
        } else {
            odd.push(index);
        }
    }
    (even, odd)
}

fn invoke_lane_batch(
    client: &Client,
    snapshot: &mut mono_proto_session::Snapshot,
    slot: &mut Option<mono_proto_runtime::rpc::LiveTransport>,
    api_id: i32,
    requests: Vec<mono_proto::latest::api::UploadGetFileRequest>,
    on_chunk: &mut dyn FnMut(
        usize,
        Result<mono_proto::latest::api::UploadFile, MtprotoError>,
    ) -> Option<mono_proto::latest::api::UploadGetFileRequest>,
) -> Result<Vec<Result<mono_proto::latest::api::UploadFile, MtprotoError>>, MtprotoError> {
    with_client_transport(client, slot, || {
        mono_proto_runtime::api_invoke::invoke_get_file_batch_streaming(
            snapshot, api_id, requests, on_chunk,
        )
    })
}

pub fn invoke_parallel_media_batches<Req: Send, Res: Send + Clone>(
    batches: [Vec<(usize, Req)>; 2],
    invoke_a: impl FnOnce(
        Vec<Req>,
        &mut dyn FnMut(usize, Result<Res, MtprotoError>) -> Option<Req>,
    ) -> Result<Vec<Result<Res, MtprotoError>>, MtprotoError>
    + Send,
    invoke_b: impl FnOnce(
        Vec<Req>,
        &mut dyn FnMut(usize, Result<Res, MtprotoError>) -> Option<Req>,
    ) -> Result<Vec<Result<Res, MtprotoError>>, MtprotoError>
    + Send,
    on_chunk: &mut dyn FnMut(usize, Result<Res, MtprotoError>) -> Option<Req>,
) -> Result<Vec<Result<Res, MtprotoError>>, MtprotoError> {
    invoke_parallel_media_batches_with(batches, invoke_a, invoke_b, on_chunk, Clone::clone)
}

fn invoke_parallel_media_batches_with<Req: Send, Res: Send>(
    batches: [Vec<(usize, Req)>; 2],
    invoke_a: impl FnOnce(
        Vec<Req>,
        &mut dyn FnMut(usize, Result<Res, MtprotoError>) -> Option<Req>,
    ) -> Result<Vec<Result<Res, MtprotoError>>, MtprotoError>
    + Send,
    invoke_b: impl FnOnce(
        Vec<Req>,
        &mut dyn FnMut(usize, Result<Res, MtprotoError>) -> Option<Req>,
    ) -> Result<Vec<Result<Res, MtprotoError>>, MtprotoError>
    + Send,
    on_chunk: &mut dyn FnMut(usize, Result<Res, MtprotoError>) -> Option<Req>,
    mut retain_shell: impl FnMut(&Res) -> Res,
) -> Result<Vec<Result<Res, MtprotoError>>, MtprotoError> {
    use std::sync::mpsc::{Receiver, Sender, SyncSender, sync_channel};

    fn run_lane<Req, Res>(
        lane: usize,
        batch: Vec<(usize, Req)>,
        completed: Sender<(usize, usize, Result<Res, MtprotoError>)>,
        refill: Receiver<Option<(usize, Req)>>,
        invoke: impl FnOnce(
            Vec<Req>,
            &mut dyn FnMut(usize, Result<Res, MtprotoError>) -> Option<Req>,
        ) -> Result<Vec<Result<Res, MtprotoError>>, MtprotoError>,
    ) -> Result<(), MtprotoError> {
        let (mut indices, requests): (Vec<_>, Vec<_>) = batch.into_iter().unzip();
        invoke(requests, &mut |index, result| {
            let global_index = *indices.get(index)?;
            completed.send((lane, global_index, result)).ok()?;
            let (next_index, request) = refill.recv().ok()??;
            indices.push(next_index);
            Some(request)
        })
        .map(|_| ())
    }

    let initial_len = batches.iter().map(Vec::len).sum();
    let mut results: Vec<Option<Result<Res, MtprotoError>>> =
        (0..initial_len).map(|_| None).collect();
    let failed = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        let [a, b] = batches;
        let failed_ref = &failed;
        let (completed, chunks) = std::sync::mpsc::channel();
        let completed_b = completed.clone();
        let (reply_a, refill_a): (SyncSender<_>, Receiver<_>) = sync_channel(1);
        let (reply_b, refill_b): (SyncSender<_>, Receiver<_>) = sync_channel(1);
        let even = std::thread::Builder::new()
            .name("mono-media-even".into())
            .spawn_scoped(scope, move || {
                let result = run_lane(0, a, completed, refill_a, invoke_a);
                if result.is_err() {
                    failed_ref.store(true, Ordering::Release);
                }
                result
            })
            .map_err(|e| MtprotoError::Message(e.to_string()))?;
        let odd = std::thread::Builder::new()
            .name("mono-media-odd".into())
            .spawn_scoped(scope, move || {
                let result = run_lane(1, b, completed_b, refill_b, invoke_b);
                if result.is_err() {
                    failed_ref.store(true, Ordering::Release);
                }
                result
            })
            .map_err(|e| MtprotoError::Message(e.to_string()))?;
        for (lane, index, result) in chunks {
            let shell = match &result {
                Ok(value) => Ok(retain_shell(value)),
                Err(err) => {
                    failed.store(true, Ordering::Release);
                    Err(err.clone())
                }
            };
            let refill = on_chunk(index, result)
                .filter(|_| !failed.load(Ordering::Acquire))
                .map(|request| {
                    let next_index = results.len();
                    results.push(None);
                    (next_index, request)
                });
            results[index] = Some(shell);
            let target = if lane == 0 { &reply_a } else { &reply_b };
            let _ = target.send(refill);
        }
        even.join()
            .map_err(|_| MtprotoError::Message("even media lane".into()))??;
        odd.join()
            .map_err(|_| MtprotoError::Message("odd media lane".into()))??;
        Ok(results
            .into_iter()
            .map(|result| {
                result.unwrap_or_else(|| Err(MtprotoError::Message("missing media part".into())))
            })
            .collect())
    })
}

fn invoke_media_batch_even_odd(
    client: &Client,
    snap_a: &mut mono_proto_session::Snapshot,
    slot_a: &mut Option<mono_proto_runtime::rpc::LiveTransport>,
    snap_b: Option<&mut mono_proto_session::Snapshot>,
    slot_b: Option<&mut Option<mono_proto_runtime::rpc::LiveTransport>>,
    api_id: i32,
    requests: Vec<mono_proto::latest::api::UploadGetFileRequest>,
    on_chunk: &mut dyn FnMut(
        usize,
        Result<mono_proto::latest::api::UploadFile, MtprotoError>,
    ) -> Option<mono_proto::latest::api::UploadGetFileRequest>,
) -> Result<Vec<Result<mono_proto::latest::api::UploadFile, MtprotoError>>, MtprotoError> {
    let Some(first) = requests.first() else {
        return Ok(Vec::new());
    };
    let offsets: Vec<i64> = requests.iter().map(|r| r.offset).collect();
    let (even_idx, odd_idx) = split_even_odd_request_indices(&offsets, first.limit);
    let even_reqs: Vec<_> = even_idx.iter().map(|i| requests[*i].clone()).collect();
    let odd_reqs: Vec<_> = odd_idx.iter().map(|i| requests[*i].clone()).collect();
    if snap_b.is_none() || slot_b.is_none() || odd_reqs.is_empty() || even_reqs.is_empty() {
        return invoke_lane_batch(client, snap_a, slot_a, api_id, requests, on_chunk);
    }
    let snap_b = snap_b.unwrap();
    let slot_b = slot_b.unwrap();
    let timeout = mono_proto_runtime::rpc::rpc_timeout_secs();
    let class = mono_proto_runtime::scheduler::current_class();
    let request_id = mono_proto_runtime::request_control::current_id();
    let measurement = mono_proto_runtime::download_metrics::current();
    let run = |snapshot: &mut mono_proto_session::Snapshot,
               slot: &mut Option<mono_proto_runtime::rpc::LiveTransport>,
               requests,
               on_chunk: &mut dyn FnMut(_, _) -> _| {
        let _measurement = mono_proto_runtime::download_metrics::bind(measurement.clone());
        let _policy = mono_proto_runtime::transfer_policy::bind(client.policy.clone());
        mono_proto_runtime::request_control::with_shared_binding(request_id, || {
            mono_proto_runtime::scheduler::with_class(class, || {
                mono_proto_runtime::rpc::with_rpc_timeout_secs(timeout, || {
                    invoke_lane_batch(client, snapshot, slot, api_id, requests, on_chunk)
                })
            })
        })
    };
    let result = invoke_parallel_media_batches_with(
        [
            even_idx.into_iter().zip(even_reqs).collect(),
            odd_idx.into_iter().zip(odd_reqs).collect(),
        ],
        |requests, on_chunk| run(snap_a, slot_a, requests, on_chunk),
        |requests, on_chunk| run(snap_b, slot_b, requests, on_chunk),
        on_chunk,
        |file| match file {
            mono_proto::latest::api::UploadFile::UploadFile(ctor) => {
                mono_proto::latest::api::UploadFile::UploadFile(
                    mono_proto::latest::api::UploadFileConstructor {
                        type_: ctor.type_.clone(),
                        mtime: ctor.mtime,
                        bytes: Vec::new(),
                    },
                )
            }
            mono_proto::latest::api::UploadFile::UploadFileCdnRedirect(ctor) => {
                mono_proto::latest::api::UploadFile::UploadFileCdnRedirect(ctor.clone())
            }
        },
    );
    if let Some(transport) = slot_a.as_ref() {
        let _ = transport.conn.detach_request();
    }
    if let Some(transport) = slot_b.as_ref() {
        let _ = transport.conn.detach_request();
    }
    mono_proto_runtime::request_control::detach_sockets();
    result
}

fn prepare_download_lane(
    handle: u64,
    client: &Client,
    io: &mut LaneLease<'_>,
    home: &Snapshot,
    target_dc: i32,
) -> Result<(), MtprotoError> {
    if !session_lease_valid(&client.data.lock(), home.session_id) {
        return Err(expired_session_lease());
    }
    if download_temp_ready(io, client, target_dc, home.auth_key.as_deref()) {
        return Ok(());
    }
    match prepare_media_lane_snapshot(&mut io.snapshot, home, target_dc) {
        MediaLanePrep::NeedExport => {
            io.snapshot = with_client_mut(handle, |state| {
                if !home_lease_ok(state, home.session_id) {
                    return Err(expired_session_lease());
                }
                copy_authorization_to_dc(state, target_dc)
            })?;
            io.transport = None;
        }
        MediaLanePrep::Replaced => io.transport = None,
        MediaLanePrep::Reuse => {}
    }
    crate::bind_temp::ensure_dc_temp_with(
        client,
        io,
        target_dc,
        Some(home.session_id),
        &mono_proto_runtime::rpc::SystemClock,
        crate::bind_temp::negotiate_bound_temp,
    )?;
    Ok(())
}

pub fn download_media_range_on_lane_dc(
    handle: u64,
    client: &Client,
    home: &mono_proto_session::Snapshot,
    api_id: i32,
    media: &media::MediaRef,
    dest: &Path,
    offset: Option<i64>,
    target_dc: i32,
) -> Result<String, MtprotoError> {
    let _measurement = mono_proto_runtime::download_metrics::scope();
    loop {
        let _span = mono_proto_media::perf::span("media_file");
        let mut io = lock_media_lane(client)?;
        prepare_download_lane(handle, client, &mut io, home, target_dc)?;
        if target_dc == home.dc_id && io.snapshot.auth_key.as_ref() == home.auth_key.as_ref() {
            drop(io);
            return download_media_range_on_home_session(
                handle,
                client,
                home.session_id,
                api_id,
                media,
                dest,
                offset,
            );
        }
        let staged = stage_for(dest, offset)?;
        let mut io2 = if should_open_second_media_lane(&client.policy, target_dc, offset) {
            try_lock_second_media_lane(client)
        } else {
            None
        };
        let second_ready = match io2.as_mut() {
            Some(second)
                if download_temp_ready(second, client, target_dc, home.auth_key.as_deref()) =>
            {
                true
            }
            _ => false,
        };
        if !second_ready {
            io2 = None;
        }
        let mut preparation = if io2.is_none()
            && should_open_second_media_lane(&client.policy, target_dc, offset)
        {
            get_client(handle).ok().map(|worker_client| {
                let class = scheduler::current_class();
                let expected_session = home.session_id;
                MediaLanePreparation::start(move || {
                    let _policy =
                        mono_proto_runtime::transfer_policy::bind(worker_client.policy.clone());
                    scheduler::with_class(class, || {
                        let _span = mono_proto_media::perf::span("media_second_lane_prepare");
                        let Some(mut second) = try_lock_second_media_lane(&worker_client) else {
                            return false;
                        };
                        crate::bind_temp::ensure_dc_temp_with(
                            &worker_client,
                            &mut second,
                            target_dc,
                            Some(expected_session),
                            &mono_proto_runtime::rpc::SystemClock,
                            crate::bind_temp::negotiate_bound_temp,
                        )
                        .is_ok()
                    })
                })
            })
        } else {
            None
        };
        let mut media_snap = io.snapshot.clone();
        let mut slot = io.transport.take();
        let mut media_snap2 = io2.as_ref().map(|lane| lane.snapshot.clone());
        let mut slot2 = io2.as_mut().map(|lane| lane.transport.take());
        mono_proto_runtime::rpc::clear_new_session_metadata();
        // Timeout is per window, not the whole file. Streaming idle-extends while parts arrive.
        let path = {
            let lane_dc = media_snap.dc_id;
            media::download_media_range_batched_streaming_capped(
                lane_dc,
                media,
                staged.path(),
                dest,
                offset,
                media::download_in_flight(),
                None,
                |_init_first, requests, on_chunk| {
                    media::check_transfer_flood(lane_dc, media::TransferClass::Download)?;
                    if preparation
                        .as_ref()
                        .is_some_and(MediaLanePreparation::finished)
                    {
                        preparation = None;
                        if should_open_second_media_lane(&client.policy, lane_dc, offset) {
                            io2 = try_lock_second_media_lane(client).filter(|lane| {
                                download_temp_ready(lane, client, lane_dc, home.auth_key.as_deref())
                            });
                            media_snap2 = io2.as_ref().map(|lane| lane.snapshot.clone());
                            slot2 = io2.as_mut().map(|lane| lane.transport.take());
                        }
                    }
                    let mut stream_chunk = |index,
                                            result: Result<
                        mono_proto::latest::api::UploadFile,
                        MtprotoError,
                    >| {
                        let refill = on_chunk(index, result);
                        if preparation
                            .as_ref()
                            .is_some_and(MediaLanePreparation::finished)
                        {
                            None
                        } else {
                            refill
                        }
                    };
                    mono_proto_runtime::rpc::with_rpc_timeout_secs(45, || {
                        invoke_media_batch_even_odd(
                            client,
                            &mut media_snap,
                            &mut slot,
                            media_snap2.as_mut(),
                            slot2.as_mut(),
                            api_id,
                            requests,
                            &mut stream_chunk,
                        )
                    })
                },
            )
        };
        drop(preparation);
        io.snapshot = media_snap.clone();
        let mut temporary = path
            .as_ref()
            .err()
            .is_some_and(|error| expire_temporary_lane(client, &mut io, error));
        // FILE_REFERENCE / transport errors must not park this TCP for the next file.
        io.transport = if path.is_ok() { slot } else { None };
        if let Some(second) = io2.as_mut() {
            if let Some(snap2) = media_snap2 {
                second.snapshot = snap2;
            }
            second.transport = if path.is_ok() { slot2.flatten() } else { None };
            if let Err(error) = &path {
                temporary |= expire_temporary_lane(client, second, error);
            }
        }
        drop(io);
        drop(io2);
        if !temporary
            && path
                .as_ref()
                .err()
                .is_some_and(|error| mark_lane_session_dead(client, home.session_id, error))
        {
            let _ = persist_updates_data(client, home.session_id);
        }
        if path.as_ref().err().is_some_and(media::optional_paused) {
            staged.keep();
            while media::should_pause_optional(Some(media::DownloadProfile::Background)) {
                if media::download_cancelled(dest)
                    || mono_proto_runtime::request_control::check().is_err()
                {
                    return Err(MtprotoError::Message("cancelled".into()));
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            continue;
        }
        if let Ok(client) = get_client(handle) {
            schedule_file_cleanup(&client);
        }
        let new_session = mono_proto_runtime::rpc::take_new_session_metadata();
        if media_snap.dc_id == home.dc_id && media_snap.auth_key == home.auth_key {
            let mut d = client.data.lock();
            if !session_lease_valid(&d, home.session_id) {
                return Err(expired_session_lease());
            }
            d.home_salt = media_snap.server_salt;
            d.home_time_offset = media_snap.time_offset_micros;
            if new_session.is_some() {
                d.new_session = new_session.clone();
            }
        }
        if new_session.is_some() {
            persist_updates_data(client, home.session_id)?;
        }
        if let Err(ref err) = path {
            let foreign_key = !temporary
                && target_dc != home.dc_id
                && !(media_snap.dc_id == home.dc_id && media_snap.auth_key == home.auth_key)
                && is_foreign_auth_key_failure(err);
            if foreign_key && !DC_AUTH_RETRY.with(std::cell::Cell::get) {
                let _retry = DcAuthRetry::enter();
                let _ = with_client_mut(handle, |state| {
                    if home_lease_ok(state, home.session_id) {
                        state.dc_auth_keys.remove(&target_dc);
                    }
                    Ok(())
                });
                client.data.lock().dc_temp_auth.remove(&target_dc);
                for lane in client.media.iter() {
                    if let Some(mut lane_io) = lane.io.try_lock()
                        && lane_io.snapshot.dc_id == target_dc
                    {
                        lane_io.temp_expires_at = 0;
                        lane_io.perm_key = None;
                        lane_io.transport = None;
                    }
                }
                staged.keep();
                return download_media_range_on_lane_dc(
                    handle, client, home, api_id, media, dest, offset, target_dc,
                );
            }
        }
        return finish_staged(
            staged,
            if temporary {
                Err(temporary_key_retry_error())
            } else {
                path
            },
            client,
            home.session_id,
            dest,
        );
    }
}

thread_local! {
    static DC_AUTH_RETRY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct DcAuthRetry(bool);

impl DcAuthRetry {
    fn enter() -> Self {
        Self(DC_AUTH_RETRY.with(|flag| flag.replace(true)))
    }
}

impl Drop for DcAuthRetry {
    fn drop(&mut self) {
        DC_AUTH_RETRY.with(|flag| flag.set(self.0));
    }
}

fn should_open_second_media_lane(
    policy: &mono_proto_runtime::transfer_policy::TransferPolicy,
    dc_id: i32,
    offset: Option<i64>,
) -> bool {
    // A range owns one compact playback part. Smaller fallback chunks can share its lease.
    offset.is_none()
        && media::download_in_flight() > 1
        && policy.account_media_lanes() > 1
        && !crate::media_support::download_flood_active(dc_id)
}

const CDN_CHUNK: i32 = media::FAST_CHUNK;
const CDN_PARTS: usize = 4;

type CdnPartResult = Result<Result<Vec<u8>, Vec<u8>>, MtprotoError>;
type CdnPartConsumer<'a> = dyn FnMut(i64, CdnPartResult) -> Result<Option<i64>, MtprotoError> + 'a;

fn follow_cdn_redirect(
    handle: u64,
    api_id: i32,
    dest: &Path,
    job: &media::CdnRedirect,
) -> Result<String, MtprotoError> {
    if job.offset != 0 {
        return Err(MtprotoError::Message(
            "CDN resume requires origin download".into(),
        ));
    }
    let client = get_client(handle)?;
    let session_id = client.data.lock().home_session_id;
    let pem = with_client_mut(handle, |state| {
        let cfg: CdnConfig =
            api_invoke::invoke_api(&mut state.snapshot, api_id, media::get_cdn_config_request())?;
        let CdnConfig::CdnConfig(cfg) = cfg;
        let pem = vector_boxed_items(cfg.public_keys.as_ref()).find_map(|key| match key {
            CdnPublicKey::CdnPublicKey(body) if body.dc_id == job.dc_id => {
                Some(body.public_key.clone())
            }
            _ => None,
        });
        pem.ok_or_else(|| MtprotoError::Message("cdn public key".into()))
    })?;
    let endpoint = mono_proto_runtime::dns_txt::cdn_endpoints_for(job.dc_id)
        .into_iter()
        .next()
        .ok_or_else(|| MtprotoError::Message("cdn endpoint".into()))?;
    let mut snap = Snapshot::new(job.dc_id, &mut OsRandom)
        .map_err(|e| MtprotoError::Message(e.to_string()))?;
    let mut conn = tcp::connect_obfuscated_timeout_obf(
        &endpoint.addr,
        5,
        Some(job.dc_id as i16),
        endpoint.secret.as_ref().map(|secret| secret.as_slice()),
    )
    .map_err(|e| MtprotoError::Message(e.to_string()))?;
    let mut framing = PaddedIntermediate::default();
    create_auth_key_with_pem(&mut conn, &mut framing, &mut snap, &pem)?;
    let mut slot = Some(mono_proto_runtime::rpc::LiveTransport {
        ping_sent: None,
        updates_caught_up_at: None,
        updates: Vec::new(),
        updates_bytes: 0,
        dc_id: job.dc_id,
        endpoint: endpoint.addr.clone(),
        conn,
        framing,
        input: Default::default(),
        recv_buf: vec![0_u8; 64 * 1024],
        last_io: std::time::Instant::now(),
    });
    let staged = media::StagedDownload::new(dest)?;
    mono_proto_runtime::rpc::with_live_transport(&mut slot, || {
        mono_proto_runtime::rpc::with_rpc_timeout_secs(45, || {
            receive_cdn_parts(
                job,
                dest,
                &staged,
                |offsets, consume| {
                    let request = |offset| {
                        media::get_cdn_file_request(job.file_token.clone(), offset, CDN_CHUNK)
                    };
                    api_invoke::invoke_api_batch_without_updates_consuming::<_, UploadCdnFile>(
                        &mut snap,
                        api_id,
                        offsets.into_iter().map(request).collect(),
                        &mut |completed, result| {
                            consume(completed.offset, result.and_then(media::cdn_file_bytes))
                                .map(|next| next.map(request))
                        },
                    )
                },
                |request_token| {
                    with_client_mut(handle, |state| {
                        api_invoke::invoke_api::<_, Vector<Box<FileHash>>>(
                            &mut state.snapshot,
                            api_id,
                            media::reupload_cdn_file_request(job.file_token.clone(), request_token),
                        )
                    })
                    .map(|_| ())
                },
            )
        })
    })?;
    publish_media(&client, session_id, staged, dest)?;
    Ok(dest.display().to_string())
}

fn cdn_or_origin<T>(
    cdn: impl FnOnce() -> Result<T, MtprotoError>,
    origin: impl FnOnce() -> Result<T, MtprotoError>,
) -> Result<T, MtprotoError> {
    match cdn() {
        Ok(result) => Ok(result),
        Err(error)
            if matches!(&error, MtprotoError::Message(text)
                if text == mono_proto_media::download::DOWNLOAD_BYTE_LIMIT) =>
        {
            Err(error)
        }
        Err(_) => media::with_cdn_supported(false, origin),
    }
}

struct CdnWriteCredits {
    available: parking_lot::Mutex<usize>,
    wake: parking_lot::Condvar,
}

impl CdnWriteCredits {
    fn new(limit: usize) -> Self {
        Self {
            available: parking_lot::Mutex::new(limit),
            wake: parking_lot::Condvar::new(),
        }
    }

    fn acquire(&self) {
        let mut guard = self.available.lock();
        while *guard == 0 {
            self.wake.wait(&mut guard);
        }
        *guard -= 1;
    }

    fn release(&self) {
        let mut guard = self.available.lock();
        *guard += 1;
        self.wake.notify_one();
    }
}

fn receive_cdn_parts(
    job: &media::CdnRedirect,
    dest: &Path,
    staged: &media::StagedDownload,
    mut fetch: impl FnMut(Vec<i64>, &mut CdnPartConsumer<'_>) -> Result<(), MtprotoError>,
    mut reupload: impl FnMut(Vec<u8>) -> Result<(), MtprotoError>,
) -> Result<(), MtprotoError> {
    use std::collections::BTreeSet;
    use std::io::{Seek, SeekFrom, Write};
    let mut out =
        std::fs::File::create(staged.path()).map_err(|e| MtprotoError::Message(e.to_string()))?;
    let path = dest.to_string_lossy();
    let mut start = job.offset;
    let mut reported = start;
    let mut reuploads = 0;
    let chunk = i64::from(CDN_CHUNK);
    loop {
        check_cdn_cancelled(dest)?;
        mono_proto_media::download::check_download_byte_limit(start)?;
        let mut next = start;
        let mut pending = BTreeSet::new();
        let offsets = (0..CDN_PARTS)
            .map_while(|_| {
                mono_proto_media::download::check_download_byte_limit(next).ok()?;
                let offset = next;
                next = next.checked_add(chunk)?;
                pending.insert(offset);
                Some(offset)
            })
            .collect();
        let mut boundary: Option<(i64, Result<CdnBoundary, MtprotoError>)> = None;
        let credits = CdnWriteCredits::new(CDN_PARTS * 2);
        let pipeline_error: parking_lot::Mutex<Option<MtprotoError>> =
            parking_lot::Mutex::new(None);
        let (write_tx, write_rx) = std::sync::mpsc::channel::<(i64, Vec<u8>)>();
        let out_ref = &mut out;
        let credits_ref = &credits;
        let err_ref = &pipeline_error;
        let fetch_res: Result<(), MtprotoError> = std::thread::scope(|io_scope| {
            let writer = std::thread::Builder::new()
                .name("mono-cdn-writer".into())
                .spawn_scoped(io_scope, move || {
                    for (offset, part) in write_rx {
                        if err_ref.lock().is_none() {
                            let write_res = (|| -> Result<(), MtprotoError> {
                                check_cdn_cancelled(dest)?;
                                out_ref
                                    .seek(SeekFrom::Start(offset as u64))
                                    .map_err(|e| MtprotoError::Message(e.to_string()))?;
                                out_ref
                                    .write_all(&part)
                                    .map_err(|e| MtprotoError::Message(e.to_string()))?;
                                Ok(())
                            })();
                            if let Err(err) = write_res {
                                let mut slot = err_ref.lock();
                                if slot.is_none() {
                                    *slot = Some(err);
                                }
                            }
                        }
                        credits_ref.release();
                    }
                })
                .map_err(|e| MtprotoError::Message(e.to_string()))?;

            let res = mono_proto_runtime::pool::shared_pool().in_place_scope(|cpu_scope| {
                let res = fetch(offsets, &mut |offset, result| {
                    check_cdn_cancelled(dest)?;
                    if let Some(err) = err_ref.lock().clone() {
                        return Err(err);
                    }
                    if !pending.remove(&offset) {
                        return Err(MtprotoError::Message("unexpected CDN part offset".into()));
                    }
                    // A later offset can fail or need reupload past an EOF that is still in flight.
                    if boundary.as_ref().is_some_and(|(first, _)| offset > *first) {
                        return Ok(None);
                    }
                    match result {
                        Ok(Ok(part)) => {
                            if part.len() > CDN_CHUNK as usize {
                                boundary = Some((
                                    offset,
                                    Err(MtprotoError::Message("CDN hash verification failed".into())),
                                ));
                            } else {
                                let end = offset
                                    .checked_add(part.len() as i64)
                                    .ok_or_else(|| MtprotoError::Message("CDN offset overflow".into()))?;
                                mono_proto_media::download::check_download_byte_limit(end)?;
                                if part.len() < CDN_CHUNK as usize {
                                    boundary = Some((offset, Ok(CdnBoundary::End(end))));
                                }
                                credits_ref.acquire();
                                let tx = write_tx.clone();
                                cpu_scope.spawn(move |_| {
                                    if err_ref.lock().is_some() {
                                        credits_ref.release();
                                        return;
                                    }
                                    match verify_and_decrypt_cdn_part(job, dest, offset, part) {
                                        Ok(plain) => {
                                            if tx.send((offset, plain)).is_err() {
                                                credits_ref.release();
                                            }
                                        }
                                        Err(err) => {
                                            let mut slot = err_ref.lock();
                                            if slot.is_none() {
                                                *slot = Some(err);
                                            }
                                            credits_ref.release();
                                        }
                                    }
                                });
                            }
                        }
                        Ok(Err(token)) => {
                            boundary = Some((offset, Ok(CdnBoundary::Reupload(token))));
                        }
                        Err(err) => {
                            boundary = Some((offset, Err(err)));
                        }
                    }
                    let mut contiguous = pending.first().copied().unwrap_or(next);
                    if let Some((offset, result)) = &boundary {
                        if contiguous >= *offset
                            && let Err(error) = result
                        {
                            return Err(error.clone());
                        }
                        contiguous = contiguous.min(*offset);
                    }
                    if contiguous > reported {
                        reported = contiguous;
                        media::notify_progress(&path, reported, 0);
                    }
                    if boundary.is_some()
                        || mono_proto_media::download::check_download_byte_limit(next).is_err()
                    {
                        return Ok(None);
                    }
                    let refill = next;
                    next = next
                        .checked_add(chunk)
                        .ok_or_else(|| MtprotoError::Message("CDN offset overflow".into()))?;
                    pending.insert(refill);
                    Ok(Some(refill))
                });
                res
            });
            drop(write_tx);
            if writer.join().is_err() {
                return Err(MtprotoError::Message("cdn writer thread panicked".into()));
            }
            res
        });
        fetch_res?;
        if let Some(err) = pipeline_error.into_inner() {
            return Err(err);
        }
        check_cdn_cancelled(dest)?;
        if !pending.is_empty() {
            return Err(MtprotoError::Message("missing CDN batch result".into()));
        }
        let (offset, stop) =
            boundary.ok_or_else(|| MtprotoError::Message("missing CDN end of file".into()))?;
        match stop? {
            CdnBoundary::End(end) => {
                out.set_len(end as u64)
                    .map_err(|e| MtprotoError::Message(e.to_string()))?;
                return out
                    .flush()
                    .map_err(|e| MtprotoError::Message(e.to_string()));
            }
            CdnBoundary::Reupload(token) => {
                if start != offset {
                    reuploads = 0;
                }
                if reuploads >= 3 {
                    return Err(MtprotoError::Message("CDN reupload limit exceeded".into()));
                }
                // Discard staged bytes beyond the gap before retrying on the now idle CDN lane.
                out.set_len(offset as u64)
                    .map_err(|e| MtprotoError::Message(e.to_string()))?;
                reupload(token)?;
                start = offset;
                reuploads += 1;
            }
        }
    }
}

fn verify_and_decrypt_cdn_part(
    job: &media::CdnRedirect,
    dest: &Path,
    offset: i64,
    mut part: Vec<u8>,
) -> Result<Vec<u8>, MtprotoError> {
    media::decrypt_cdn_part(&job.encryption_key, &job.encryption_iv, offset, &mut part)?;
    if part.len() > CDN_CHUNK as usize || !media::verify_cdn_part(&job.file_hashes, offset, &part) {
        return Err(MtprotoError::Message("CDN hash verification failed".into()));
    }
    check_cdn_cancelled(dest)?;
    Ok(part)
}

enum CdnBoundary {
    End(i64),
    Reupload(Vec<u8>),
}

fn check_cdn_cancelled(dest: &Path) -> Result<(), MtprotoError> {
    if media::download_cancelled(dest) || mono_proto_runtime::request_control::check().is_err() {
        return Err(MtprotoError::Message("cancelled".into()));
    }
    Ok(())
}

#[cfg(test)]
#[path = "../tests/unit/media_lane_tests.rs"]
mod media_lane_tests;
