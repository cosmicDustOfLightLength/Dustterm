//! The threads on which everything except the window runs.

use std::time::Duration;

use tokio::runtime::{Builder, Handle, Runtime};

pub struct ApplicationRuntime {
    runtime: Runtime,
}

impl ApplicationRuntime {
    pub fn new() -> Result<Self, std::io::Error> {
        let runtime = Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("dustterm-runtime")
            .enable_all()
            .build()?;
        Ok(Self { runtime })
    }

    pub fn handle(&self) -> Handle {
        self.runtime.handle().clone()
    }

    pub fn block_on<F: std::future::Future>(&self, future: F) -> F::Output {
        self.runtime.block_on(future)
    }

    pub fn shutdown(self) {
        self.runtime.shutdown_timeout(Duration::from_secs(5));
    }
}
