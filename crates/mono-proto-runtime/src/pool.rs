//! Single shared CPU worker pool across all accounts.

use std::sync::OnceLock;

static POOL: OnceLock<rayon::ThreadPool> = OnceLock::new();

/// Returns the single process-wide Rayon thread pool (2-4 workers).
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
