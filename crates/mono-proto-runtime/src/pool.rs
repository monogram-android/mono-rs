//! Single shared CPU worker pool across all accounts.
//!
//! Avoids per-account or per-request OS thread pools and keeps small tasks
//! (< 0.25 MiB) on the caller thread so scheduling overhead never dominates.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

/// Minimum batch byte threshold before dispatching CPU work onto the shared pool.
pub const POOL_DISPATCH_MIN_BYTES: usize = 256 * 1024;

static BACKGROUND_MODE: AtomicBool = AtomicBool::new(false);
static THERMAL_CONSTRAINED: AtomicBool = AtomicBool::new(false);
static POOL: OnceLock<rayon::ThreadPool> = OnceLock::new();

/// Updates whether the app is in background mode (caps active pool concurrency to 1-2).
pub fn set_background_mode(background: bool) {
    BACKGROUND_MODE.store(background, Ordering::Release);
}

/// Updates whether the device is thermally throttled (caps active pool concurrency to 1-2).
pub fn set_thermal_constrained(constrained: bool) {
    THERMAL_CONSTRAINED.store(constrained, Ordering::Release);
}

/// Effective concurrency limit for foreground (3-4) vs background/thermal (1-2).
pub fn effective_workers() -> usize {
    let cores = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(4);
    if BACKGROUND_MODE.load(Ordering::Acquire) || THERMAL_CONSTRAINED.load(Ordering::Acquire) {
        cores.clamp(1, 2)
    } else {
        cores.clamp(2, 4)
    }
}

/// Returns the single process-wide Rayon thread pool.
pub fn shared_pool() -> &'static rayon::ThreadPool {
    POOL.get_or_init(|| {
        let threads = std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(4)
            .clamp(2, 4);
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|idx| format!("mono-cpu-{idx}"))
            .build()
            .expect("build shared cpu pool")
    })
}

/// Runs `work` on the shared CPU pool only if `bytes >= POOL_DISPATCH_MIN_BYTES`;
/// otherwise runs inline to avoid scheduling overhead on small payloads.
pub fn install_if_large<R: Send>(bytes: usize, work: impl FnOnce() -> R + Send) -> R {
    if bytes < POOL_DISPATCH_MIN_BYTES {
        crate::perf::count("cpu_pool.inline");
        return work();
    }
    crate::perf::count("cpu_pool.dispatched");
    shared_pool().install(work)
}

/// Executes two closures concurrently on the shared CPU pool.
pub fn join<A, B, RA, RB>(a: A, b: B) -> (RA, RB)
where
    A: FnOnce() -> RA + Send,
    B: FnOnce() -> RB + Send,
    RA: Send,
    RB: Send,
{
    crate::perf::count("cpu_pool.dispatched");
    shared_pool().join(a, b)
}

/// Spawns a fire-and-forget task onto the shared CPU pool.
pub fn spawn<F>(work: F)
where
    F: FnOnce() + Send + 'static,
{
    crate::perf::count("cpu_pool.dispatched");
    shared_pool().spawn(work);
}
