//! Explicit, thread-safe cancellation.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// A cancellation handle. Clones refer to the same state; cancelling any clone
/// cancels the operation.
#[derive(Clone, Debug, Default)]
pub struct CancelHandle {
    flag: Arc<AtomicBool>,
    parents: Vec<CancelHandle>,
}

impl CancelHandle {
    pub fn new() -> Self {
        Self::default()
    }

    /// Requests cancellation. Safe from any thread and from inside callbacks.
    pub fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst) || self.parents.iter().any(CancelHandle::is_cancelled)
    }

    /// Returns a handle that is cancelled when either this handle or `other`
    /// is cancelled. Used to link one operation to a client shutdown signal.
    pub fn combined_with(&self, other: &CancelHandle) -> Self {
        Self {
            flag: Arc::new(AtomicBool::new(false)),
            parents: vec![self.clone(), other.clone()],
        }
    }
}

impl From<Arc<AtomicBool>> for CancelHandle {
    fn from(flag: Arc<AtomicBool>) -> Self {
        CancelHandle {
            flag,
            parents: Vec::new(),
        }
    }
}
