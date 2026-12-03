//! The adapter's own Tokio runtime. Okkama's reactor is not shared with
//! extensions (docs/extensions.md, "Async and threads"), so every call and
//! every stream reader runs here, on two worker threads for the process.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicI64, Ordering};
use tokio::runtime::Runtime;

static RUNTIME: OnceLock<Runtime> = OnceLock::new();
static WORKERS: AtomicI64 = AtomicI64::new(0);

/// The process-wide runtime, started on first use.
pub fn runtime() -> &'static Runtime {
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("okkama-grpc")
            .enable_all()
            .build()
            .expect("okkama-grpc: cannot start the Tokio runtime")
    })
}

/// How many call and stream tasks are alive now, in the whole process. A
/// finished, cancelled or released call leaves none behind.
pub fn workers() -> i64 {
    WORKERS.load(Ordering::SeqCst)
}

/// Counts one live task from creation until it is dropped (finished or aborted).
#[derive(Debug)]
pub(crate) struct Worker(());

impl Worker {
    pub(crate) fn new() -> Self {
        WORKERS.fetch_add(1, Ordering::SeqCst);
        Self(())
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        WORKERS.fetch_sub(1, Ordering::SeqCst);
    }
}
