//! https://core.telegram.org/api/datacenter

use std::sync::atomic::{AtomicBool, Ordering};

use mono_proto_crypto::fill_random;

static USE_TEST_DC: AtomicBool = AtomicBool::new(false);

pub fn set_use_test_dc(test: bool) {
    USE_TEST_DC.store(test, Ordering::SeqCst);
}

pub fn use_test_dc() -> bool {
    USE_TEST_DC.load(Ordering::SeqCst)
}

/// Direct-DC endpoints. 443 first: 5222/80 often accept TCP then stay silent (DPI).
pub fn dc_endpoints(dc_id: i32) -> &'static [&'static str] {
    if use_test_dc() {
        return test_dc_endpoints(dc_id);
    }
    match dc_id {
        1 => &[
            "149.154.175.53:443",
            "149.154.175.53:5222",
            "149.154.175.53:80",
        ],
        2 => &[
            "149.154.167.51:443",
            "149.154.167.50:443",
            "149.154.167.51:5222",
            "149.154.167.50:5222",
            "149.154.167.51:80",
            "149.154.167.50:80",
        ],
        3 => &[
            "149.154.175.100:443",
            "149.154.175.100:5222",
            "149.154.175.100:80",
        ],
        4 => &[
            "149.154.167.91:443",
            "149.154.167.91:5222",
            "149.154.167.91:80",
        ],
        5 => &[
            "91.108.56.165:443",
            "91.108.56.165:5222",
            "91.108.56.165:80",
        ],
        _ => dc_endpoints(2),
    }
}

pub fn test_dc_endpoints(dc_id: i32) -> &'static [&'static str] {
    match dc_id {
        1 => &["149.154.175.10:443", "149.154.175.10:80"],
        2 => &["149.154.167.40:443", "149.154.167.40:80"],
        3 => &["149.154.175.117:443", "149.154.175.117:80"],
        _ => test_dc_endpoints(2),
    }
}

/// Built-in Telegram IPv6 datacenter addresses (matching tdesktop `kBuiltInDcsIPv6`).
pub fn dc_ipv6_endpoints(dc_id: i32) -> &'static [&'static str] {
    if use_test_dc() {
        return match dc_id {
            1 => &["[2001:0b28:f23d:f001:0000:0000:0000:000e]:443"],
            2 => &["[2001:067c:04e8:f002:0000:0000:0000:000e]:443"],
            3 => &["[2001:0b28:f23d:f003:0000:0000:0000:000e]:443"],
            _ => &["[2001:067c:04e8:f002:0000:0000:0000:000e]:443"],
        };
    }
    match dc_id {
        1 => &["[2001:0b28:f23d:f001:0000:0000:0000:000a]:443"],
        2 => &["[2001:067c:04e8:f002:0000:0000:0000:000a]:443"],
        3 => &["[2001:0b28:f23d:f003:0000:0000:0000:000a]:443"],
        4 => &["[2001:067c:04e8:f004:0000:0000:0000:000a]:443"],
        5 => &["[2001:0b28:f23f:f005:0000:0000:0000:000a]:443"],
        _ => dc_ipv6_endpoints(2),
    }
}

pub fn endpoint_host(addr: &str) -> &str {
    addr.rsplit_once(':').map(|(host, _)| host).unwrap_or(addr)
}

/// Ports on the first IP only, for stable endpoint retry ordering.
pub fn same_ip_endpoints(dc_id: i32) -> Vec<&'static str> {
    let all = dc_endpoints(dc_id);
    let Some(first) = all.first() else {
        return Vec::new();
    };
    let host = endpoint_host(first);
    all.iter()
        .copied()
        .filter(|addr| endpoint_host(addr) == host)
        .collect()
}

pub fn reconnect_backoff(attempt: usize) -> std::time::Duration {
    let mut random = [0_u8; 8];
    let _ = fill_random(&mut random);
    reconnect_delay(attempt, u64::from_le_bytes(random))
}

pub fn reconnect_delay(attempt: usize, random: u64) -> std::time::Duration {
    if attempt == 0 {
        return std::time::Duration::ZERO;
    }
    let shift = (attempt - 1).min(3) as u32;
    let ceiling = (100_u64 << shift).min(800);
    std::time::Duration::from_millis(ceiling / 2 + random % (ceiling / 2 + 1))
}

/// Rotate so a silent 5222 (TCP up, no MTProto) does not starve 80/443 retries.
pub fn rotated_endpoints(dc_id: i32, skip: usize) -> Vec<&'static str> {
    let all = dc_endpoints(dc_id);
    let n = all.len();
    if n == 0 {
        return Vec::new();
    }
    (0..n).map(|i| all[(i + skip) % n]).collect()
}

pub fn rotated_same_ip(dc_id: i32, skip: usize) -> Vec<&'static str> {
    let all = same_ip_endpoints(dc_id);
    let n = all.len();
    if n == 0 {
        return Vec::new();
    }
    (0..n).map(|i| all[(i + skip) % n]).collect()
}

pub fn extra_reconnect_same_host(pinned: &[&str], extra_addr: &str) -> bool {
    let home_host = pinned
        .first()
        .and_then(|addr| addr.rsplit_once(':').map(|(host, _)| host));
    let host = extra_addr.rsplit_once(':').map(|(h, _)| h);
    extra_addr.ends_with(":443") && host == home_host && !pinned.contains(&extra_addr)
}

#[cfg(any(test, feature = "test-support"))]
std::thread_local! {
    static TEST_ENDPOINTS: std::cell::RefCell<Option<(i32, Vec<String>)>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn has_dc_override(dc_id: i32) -> bool {
    TEST_ENDPOINTS.with(|cell| {
        cell.borrow()
            .as_ref()
            .is_some_and(|(id, _)| *id == dc_id)
    })
}

#[cfg(not(any(test, feature = "test-support")))]
pub(crate) fn has_dc_override(_dc_id: i32) -> bool {
    false
}

/// Scope thread-local synthetic DC endpoints for reconnect and catch-up tests.
#[cfg(any(test, feature = "test-support"))]
pub fn with_dc_endpoints_override<T>(
    dc_id: i32,
    endpoints: &[&str],
    body: impl FnOnce() -> T,
) -> T {
    struct Restore(Option<(i32, Vec<String>)>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TEST_ENDPOINTS.with(|cell| cell.replace(self.0.take()));
        }
    }
    let next = Some((
        dc_id,
        endpoints.iter().map(|addr| (*addr).to_owned()).collect(),
    ));
    let _restore = Restore(TEST_ENDPOINTS.with(|cell| cell.replace(next)));
    body()
}

pub(crate) fn resolved_same_ip_endpoints(dc_id: i32) -> Vec<std::borrow::Cow<'static, str>> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(override_addrs) = TEST_ENDPOINTS.with(|cell| {
        cell.borrow()
            .as_ref()
            .filter(|(id, _)| *id == dc_id)
            .map(|(_, addrs)| {
                addrs
                    .iter()
                    .cloned()
                    .map(std::borrow::Cow::Owned)
                    .collect::<Vec<_>>()
            })
    }) {
        return override_addrs;
    }
    let v4 = same_ip_endpoints(dc_id)
        .into_iter()
        .map(std::borrow::Cow::Borrowed);
    if !crate::tcp::try_ipv6() {
        return v4.collect();
    }
    let v6 = dc_ipv6_endpoints(dc_id)
        .iter()
        .copied()
        .map(std::borrow::Cow::Borrowed);
    if crate::tcp::prefer_ipv6() {
        v6.chain(v4).collect()
    } else {
        v4.chain(v6).collect()
    }
}

pub(crate) fn resolved_endpoints(dc_id: i32) -> Vec<std::borrow::Cow<'static, str>> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(override_addrs) = TEST_ENDPOINTS.with(|cell| {
        cell.borrow()
            .as_ref()
            .filter(|(id, _)| *id == dc_id)
            .map(|(_, addrs)| {
                addrs
                    .iter()
                    .cloned()
                    .map(std::borrow::Cow::Owned)
                    .collect::<Vec<_>>()
            })
    }) {
        return override_addrs;
    }
    let v4 = dc_endpoints(dc_id)
        .iter()
        .copied()
        .map(std::borrow::Cow::Borrowed);
    if !crate::tcp::try_ipv6() {
        return v4.collect();
    }
    let v6 = dc_ipv6_endpoints(dc_id)
        .iter()
        .copied()
        .map(std::borrow::Cow::Borrowed);
    if crate::tcp::prefer_ipv6() {
        v6.chain(v4).collect()
    } else {
        v4.chain(v6).collect()
    }
}

pub(crate) fn rotated_resolved_endpoints(
    dc_id: i32,
    skip: usize,
) -> Vec<std::borrow::Cow<'static, str>> {
    let all = resolved_endpoints(dc_id);
    let n = all.len();
    if n == 0 {
        return Vec::new();
    }
    (0..n).map(|i| all[(i + skip) % n].clone()).collect()
}

pub(crate) fn rotated_resolved_same_ip(
    dc_id: i32,
    skip: usize,
) -> Vec<std::borrow::Cow<'static, str>> {
    let all = resolved_same_ip_endpoints(dc_id);
    let n = all.len();
    if n == 0 {
        return Vec::new();
    }
    (0..n).map(|i| all[(i + skip) % n].clone()).collect()
}
