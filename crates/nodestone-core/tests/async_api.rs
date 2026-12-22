//! Offline tests for the dependency-free future wrappers.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::thread;
use std::time::{Duration, Instant};

use nodestone_core::{spawn_blocking, Client, Config, ErrorCode, Options, Provider};

struct ThreadWaker(thread::Thread);

impl Wake for ThreadWaker {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

fn block_on<F: Future>(future: F) -> F::Output {
    let waker = Waker::from(Arc::new(ThreadWaker(thread::current())));
    let mut context = Context::from_waker(&waker);
    let mut future = Box::pin(future);
    loop {
        match Pin::new(&mut future).poll(&mut context) {
            Poll::Ready(value) => return value,
            Poll::Pending => thread::park(),
        }
    }
}

#[test]
fn spawn_blocking_runs_off_thread_and_resolves() {
    let caller = thread::current().id();
    let started = Instant::now();
    let task = spawn_blocking(move || {
        thread::sleep(Duration::from_millis(40));
        (thread::current().id(), 7)
    });
    let (worker, value) = block_on(task);
    assert_eq!(value, 7);
    assert_ne!(worker, caller);
    assert!(started.elapsed() >= Duration::from_millis(30));
}

#[test]
fn async_client_operation_returns_error_without_blocking_caller() {
    let root = std::env::temp_dir().join(format!(
        "nodestone-async-api-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let cache = root.join("cache");
    let downloads = root.join("downloads");
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::create_dir_all(&downloads).unwrap();
    let provider = Provider {
        namespace: "fixture".to_owned(),
        urls: vec!["http://127.0.0.1:1/manifest.json".to_owned()],
        keys: vec!["RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk".to_owned()],
        allow_legacy_signatures: false,
    };
    let client = Arc::new(
        Client::open(Config {
            providers: vec![provider],
            cache_dir: cache,
            download_dir: downloads,
            options: Options::default(),
        })
        .unwrap(),
    );

    let result = block_on(client.refresh_manifest_async());
    assert!(result.is_err());
    assert_eq!(result.unwrap_err().code, ErrorCode::SourceUnreachable);

    let result = block_on(client.get_file_async("sha256:deadbeef".to_owned(), None, None));
    assert!(result.is_err());
    client.shutdown();
    let _ = std::fs::remove_dir_all(root);
}
