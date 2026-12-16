use std::sync::{LazyLock, Mutex};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TxtEndpoint {
    pub dc_id: i32,
    pub addr: String,
    pub secret: Option<[u8; 16]>,
}

pub static TXT_ENDPOINTS: LazyLock<Mutex<Vec<TxtEndpoint>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));
pub static MEDIA_ENDPOINTS: LazyLock<Mutex<Vec<TxtEndpoint>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));
pub static CDN_ENDPOINTS: LazyLock<Mutex<Vec<TxtEndpoint>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

fn filter_and_order(mut list: Vec<TxtEndpoint>) -> Vec<TxtEndpoint> {
    if !crate::tcp::try_ipv6() {
        list.retain(|e| !e.addr.starts_with('['));
        return list;
    }
    if crate::tcp::prefer_ipv6() {
        let (v6, v4): (Vec<_>, Vec<_>) = list.into_iter().partition(|e| e.addr.starts_with('['));
        [v6, v4].concat()
    } else {
        let (v4, v6): (Vec<_>, Vec<_>) = list.into_iter().partition(|e| !e.addr.starts_with('['));
        [v4, v6].concat()
    }
}

pub fn endpoints_for(dc_id: i32) -> Vec<TxtEndpoint> {
    let list = TXT_ENDPOINTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|e| e.dc_id == dc_id)
        .cloned()
        .collect();
    filter_and_order(list)
}

pub fn cdn_endpoints_for(dc_id: i32) -> Vec<TxtEndpoint> {
    let list = CDN_ENDPOINTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|e| e.dc_id == dc_id)
        .cloned()
        .collect();
    filter_and_order(list)
}

pub fn media_endpoints_for(dc_id: i32) -> Vec<TxtEndpoint> {
    let mut list: Vec<TxtEndpoint> = MEDIA_ENDPOINTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|e| e.dc_id == dc_id)
        .cloned()
        .collect();
    if list.is_empty() {
        return endpoints_for(dc_id);
    }
    list.extend(endpoints_for(dc_id));
    filter_and_order(list)
}

/// Obfuscation secret from sidecar / `help.getConfig` for this exact DC address.
/// First hop uses this; other IPs stay unused with the home auth key (`AUTH_KEY_DUPLICATED`).
pub fn secret_for(dc_id: i32, addr: &str) -> Option<[u8; 16]> {
    TXT_ENDPOINTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|e| e.dc_id == dc_id && e.addr == addr)
        .and_then(|e| e.secret)
}

/// Fresh temp-key handshake target when live `help.getConfig` fails.
/// Prefer a different address so we do not retry the dead home socket.
pub fn pick_backup_endpoint(
    home_dc: i32,
    home_addr: &str,
    endpoints: &[TxtEndpoint],
) -> Option<TxtEndpoint> {
    endpoints
        .iter()
        .find(|e| e.dc_id == home_dc && e.addr != home_addr)
        .or_else(|| endpoints.iter().find(|e| e.addr != home_addr))
        .or_else(|| endpoints.iter().find(|e| e.secret.is_some()))
        .cloned()
}

/// Ordered distinct backup endpoints (same DC first, then other DCs).
pub fn pick_backup_endpoints(
    home_dc: i32,
    home_addr: &str,
    endpoints: &[TxtEndpoint],
    limit: usize,
) -> Vec<TxtEndpoint> {
    fn push_unique(out: &mut Vec<TxtEndpoint>, cand: &TxtEndpoint, limit: usize) {
        if out.len() < limit && !out.iter().any(|existing| existing.addr == cand.addr) {
            out.push(cand.clone());
        }
    }
    let mut out = Vec::new();
    for e in endpoints.iter().filter(|e| e.dc_id == home_dc && e.addr != home_addr) {
        push_unique(&mut out, e, limit);
    }
    for e in endpoints.iter().filter(|e| e.addr != home_addr) {
        push_unique(&mut out, e, limit);
    }
    if out.is_empty() {
        for e in endpoints {
            push_unique(&mut out, e, limit);
        }
    }
    out
}
