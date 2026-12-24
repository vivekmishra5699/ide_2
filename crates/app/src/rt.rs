//! One shared tokio runtime for every background subsystem (language
//! servers, debug adapter, Copilot, browser automation).
//!
//! Each bridge used to build its own multi-threaded runtime, which cost two
//! worker threads plus a blocking pool *per subsystem* even when idle. A
//! single lazily-built runtime keeps the thread count (and the stacks and
//! allocator arenas that come with each thread) flat no matter how many
//! language servers are running.

use std::sync::OnceLock;

use tokio::runtime::Runtime;

pub fn rt() -> &'static Runtime {
    static RT: OnceLock<Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(8)
            .thread_keep_alive(std::time::Duration::from_secs(5))
            .thread_name("ide2-io")
            .enable_all()
            .build()
            .expect("build shared tokio runtime")
    })
}
