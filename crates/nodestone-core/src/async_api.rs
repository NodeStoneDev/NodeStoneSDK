//! Small dependency-free future wrappers for blocking core operations.
//!
//! The synchronous [`Client`] methods remain the canonical API. The wrappers
//! here run one call on a dedicated background thread and expose the result as
//! a [`Future`], so callers on an async runtime do not block its executor
//! thread. Cancellation is passed through the existing [`CancelHandle`].

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::thread;

use crate::cancel::CancelHandle;
use crate::client::Client;
use crate::config::Config;
use crate::error::Result;
use crate::types::{
    BatchOutcome, FileRequest, Progress, SeedPlan, SeedState, SeedStatus, SeedVersionOptions,
    SeedVersionResult,
};

struct TaskState<T> {
    result: Option<T>,
    waker: Option<Waker>,
}

/// Future returned by [`spawn_blocking`] and the `*_async` client helpers.
pub struct AsyncTask<T> {
    state: Arc<Mutex<TaskState<T>>>,
}

impl<T> AsyncTask<T> {
    /// True once the worker has stored its result.
    pub fn is_ready(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .result
            .is_some()
    }
}

impl<T: Send + 'static> Future for AsyncTask<T> {
    type Output = T;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(result) = state.result.take() {
            return Poll::Ready(result);
        }
        state.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}

/// Runs a blocking closure on a background thread and resolves to its output.
pub fn spawn_blocking<T, F>(work: F) -> AsyncTask<T>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let state = Arc::new(Mutex::new(TaskState {
        result: None,
        waker: None,
    }));
    let worker_state = Arc::clone(&state);
    thread::Builder::new()
        .name("nodestone-async".to_owned())
        .spawn(move || {
            let result = work();
            let waker = {
                let mut state = worker_state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state.result = Some(result);
                state.waker.take()
            };
            if let Some(waker) = waker {
                waker.wake();
            }
        })
        .expect("spawn nodestone async worker");
    AsyncTask { state }
}

/// Opens a client on a background thread.
pub fn open_async(config: Config) -> AsyncTask<Result<Client>> {
    spawn_blocking(move || Client::open(config))
}

impl Client {
    /// Async wrapper for [`Client::refresh_manifest`].
    pub fn refresh_manifest_async(self: &Arc<Self>) -> AsyncTask<Result<i64>> {
        let client = Arc::clone(self);
        spawn_blocking(move || client.refresh_manifest())
    }

    /// Async wrapper for [`Client::refresh_manifest_with_cancel`].
    pub fn refresh_manifest_async_with_cancel(
        self: &Arc<Self>,
        cancel: CancelHandle,
    ) -> AsyncTask<Result<i64>> {
        let client = Arc::clone(self);
        spawn_blocking(move || client.refresh_manifest_with_cancel(&cancel))
    }

    /// Async wrapper for [`Client::get_file_with_target_and_cancel`].
    pub fn get_file_async(
        self: &Arc<Self>,
        nsfid_or_url: String,
        target: Option<String>,
        cancel: Option<CancelHandle>,
    ) -> AsyncTask<Result<String>> {
        let client = Arc::clone(self);
        spawn_blocking(move || match target {
            Some(target) => client.get_file_with_target_and_cancel(
                &nsfid_or_url,
                &target,
                &cancel.unwrap_or_default(),
            ),
            None => client.get_file_with_cancel(&nsfid_or_url, &cancel.unwrap_or_default()),
        })
    }

    /// Async wrapper for [`Client::get_files_with_cancel`].
    pub fn get_files_async(
        self: &Arc<Self>,
        inputs: Vec<String>,
        cancel: Option<CancelHandle>,
    ) -> AsyncTask<Result<BatchOutcome>> {
        let client = Arc::clone(self);
        spawn_blocking(move || client.get_files_with_cancel(&inputs, &cancel.unwrap_or_default()))
    }

    /// Async wrapper for [`Client::download_files`] without a progress callback.
    pub fn download_files_async(
        self: &Arc<Self>,
        requests: Vec<FileRequest>,
        cancel: Option<CancelHandle>,
    ) -> AsyncTask<Result<BatchOutcome>> {
        let client = Arc::clone(self);
        spawn_blocking(move || client.download_files(&requests, None, cancel))
    }

    /// Async wrapper for [`Client::fetch_files`] without a progress callback.
    pub fn fetch_files_async(
        self: &Arc<Self>,
        urls: Vec<String>,
        cancel: Option<CancelHandle>,
    ) -> AsyncTask<Result<BatchOutcome>> {
        let client = Arc::clone(self);
        spawn_blocking(move || client.fetch_files(&urls, None, cancel))
    }

    /// Async wrapper for [`Client::seed_torrent`].
    pub fn seed_torrent_async(
        self: &Arc<Self>,
        torrent_file: String,
        content_path: Option<String>,
    ) -> AsyncTask<Result<String>> {
        let client = Arc::clone(self);
        spawn_blocking(move || client.seed_torrent(&torrent_file, content_path.as_deref()))
    }

    /// Async wrapper for [`Client::seed_downloaded`].
    pub fn seed_downloaded_async(
        self: &Arc<Self>,
        torrenthash: String,
    ) -> AsyncTask<Result<String>> {
        let client = Arc::clone(self);
        spawn_blocking(move || client.seed_downloaded(&torrenthash))
    }

    /// Async wrapper for [`Client::plan_seed`].
    pub fn plan_seed_async(self: &Arc<Self>, torrenthash: String) -> AsyncTask<Result<SeedPlan>> {
        let client = Arc::clone(self);
        spawn_blocking(move || client.plan_seed(&torrenthash))
    }

    /// Async wrapper for [`Client::seed_status`].
    pub fn seed_status_async(self: &Arc<Self>) -> AsyncTask<Result<Vec<SeedStatus>>> {
        let client = Arc::clone(self);
        spawn_blocking(move || client.seed_status())
    }

    /// Async wrapper for [`Client::seed_state`].
    pub fn seed_state_async(self: &Arc<Self>, torrenthash: String) -> AsyncTask<Result<SeedState>> {
        let client = Arc::clone(self);
        spawn_blocking(move || client.seed_state(&torrenthash))
    }

    /// Async wrapper for [`Client::pause_seed`].
    pub fn pause_seed_async(self: &Arc<Self>, torrenthash: String) -> AsyncTask<Result<()>> {
        let client = Arc::clone(self);
        spawn_blocking(move || client.pause_seed(&torrenthash))
    }

    /// Async wrapper for [`Client::resume_seed`].
    pub fn resume_seed_async(self: &Arc<Self>, torrenthash: String) -> AsyncTask<Result<()>> {
        let client = Arc::clone(self);
        spawn_blocking(move || client.resume_seed(&torrenthash))
    }

    /// Async wrapper for [`Client::stop_seed`].
    pub fn stop_seed_async(self: &Arc<Self>, torrenthash: String) -> AsyncTask<Result<()>> {
        let client = Arc::clone(self);
        spawn_blocking(move || client.stop_seed(&torrenthash))
    }

    /// Async wrapper for [`Client::seed_version`].
    pub fn seed_version_async(
        self: &Arc<Self>,
        options: SeedVersionOptions,
        cancel: Option<CancelHandle>,
    ) -> AsyncTask<Result<SeedVersionResult>> {
        let client = Arc::clone(self);
        spawn_blocking(move || client.seed_version(&options, cancel))
    }

    /// Async wrapper for [`Client::service_seed_for`] for one duration step.
    pub fn service_seed_async(
        self: &Arc<Self>,
        torrenthash: String,
        run_for_ms: i32,
    ) -> AsyncTask<Result<SeedStatus>> {
        let client = Arc::clone(self);
        spawn_blocking(move || client.service_seed_for(&torrenthash, run_for_ms, None, None))
    }

    /// Async wrapper for [`Client::download_files`] with a progress callback.
    pub fn download_files_async_with_progress(
        self: &Arc<Self>,
        requests: Vec<FileRequest>,
        progress: Arc<dyn Fn(Progress) + Send + Sync>,
        cancel: Option<CancelHandle>,
    ) -> AsyncTask<Result<BatchOutcome>> {
        let client = Arc::clone(self);
        spawn_blocking(move || {
            let mut emit = |frame: Progress| progress(frame);
            client.download_files(&requests, Some(&mut emit), cancel)
        })
    }
}
