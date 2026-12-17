use std::borrow::Cow;
use crate::{HashMap, HashMapExt};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

const FAILURE_TTL: Duration = Duration::from_secs(120);
const WORKING_TTL: Duration = Duration::from_secs(600);

#[derive(Default)]
struct DcRouteState {
    last_working: Option<(String, Instant)>,
    failed: HashMap<String, Instant>,
}

static HINTS: LazyLock<Mutex<HashMap<i32, DcRouteState>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(crate) fn record_success(dc_id: i32, addr: &str) {
    let now = Instant::now();
    let mut hints = HINTS.lock().unwrap_or_else(|e| e.into_inner());
    let state = hints.entry(dc_id).or_default();
    state.failed.remove(addr);
    state.last_working = Some((addr.to_owned(), now));
}

pub(crate) fn record_failure(dc_id: i32, addr: &str) {
    let now = Instant::now();
    let mut hints = HINTS.lock().unwrap_or_else(|e| e.into_inner());
    let state = hints.entry(dc_id).or_default();
    if state
        .last_working
        .as_ref()
        .is_some_and(|(working, _)| working == addr)
    {
        state.last_working = None;
    }
    state.failed.insert(addr.to_owned(), now);
    state.failed.retain(|_, at| now.saturating_duration_since(*at) < FAILURE_TTL);
}

pub(crate) fn order_endpoints(
    dc_id: i32,
    candidates: Vec<Cow<'static, str>>,
) -> Vec<Cow<'static, str>> {
    if candidates.len() <= 1 {
        return candidates;
    }
    let now = Instant::now();
    let hints = HINTS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(state) = hints.get(&dc_id) else {
        return candidates;
    };
    let working = state
        .last_working
        .as_ref()
        .filter(|(_, at)| now.saturating_duration_since(*at) < WORKING_TTL)
        .map(|(addr, _)| addr.as_str());

    let mut preferred = Vec::with_capacity(candidates.len());
    let mut neutral = Vec::new();
    let mut failed = Vec::new();
    for addr in candidates {
        if working == Some(addr.as_ref()) {
            preferred.push(addr);
        } else if state
            .failed
            .get(addr.as_ref())
            .is_some_and(|at| now.saturating_duration_since(*at) < FAILURE_TTL)
        {
            failed.push(addr);
        } else {
            neutral.push(addr);
        }
    }
    preferred.extend(neutral);
    preferred.extend(failed);
    preferred
}
