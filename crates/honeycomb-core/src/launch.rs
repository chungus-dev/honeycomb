use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::{Sandbox, SandboxError, SandboxPolicy};

/// A single launch attempt. Use `Launch::default()` for each new client.
#[derive(Default)]
pub struct Launch {
    // The flag arbitrates start vs. cancellation. No resources cross threads.
    decided: Arc<AtomicBool>,
}

/// A cancellation handle for a pending launch.
#[derive(Clone)]
pub struct CancelLaunch {
    decided: Arc<AtomicBool>,
}

impl Launch {
    /// Get a handle that another thread can use during preparation.
    #[must_use]
    pub fn cancel_handle(&self) -> CancelLaunch {
        CancelLaunch {
            decided: Arc::clone(&self.decided),
        }
    }

    /// Prepare the client, then commit unless a cancellation won the race.
    ///
    /// # Errors
    /// Returns [`SandboxError::Cancelled`] if cancelled, or the backend error.
    pub fn start<S: Sandbox>(
        self,
        sandbox: &S,
        policy: &SandboxPolicy<'_>,
    ) -> Result<S::Session, SandboxError> {
        self.start_with(|| sandbox.prepare(policy))
    }

    fn start_with<T, F>(
        self,
        prepare: impl FnOnce() -> Result<F, SandboxError>,
    ) -> Result<T, SandboxError>
    where
        F: FnOnce() -> Result<T, SandboxError>,
    {
        if self.decided.load(Ordering::Relaxed) {
            return Err(SandboxError::Cancelled);
        }

        let prepared = prepare();
        if self.decided.swap(true, Ordering::Relaxed) {
            return Err(SandboxError::Cancelled);
        }

        let start = prepared?;
        start()
    }
}

impl Drop for Launch {
    fn drop(&mut self) {
        self.decided.store(true, Ordering::Relaxed);
    }
}

impl CancelLaunch {
    /// Returns false once another cancellation or the final launch decision has won.
    #[must_use]
    pub fn cancel(&self) -> bool {
        !self.decided.swap(true, Ordering::Relaxed)
    }
}

#[cfg(test)]
#[path = "../tests/unit/launch.rs"]
mod tests;
