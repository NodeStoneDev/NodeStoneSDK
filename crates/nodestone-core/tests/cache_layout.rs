//! The SDK keeps all of its state under `<cache_dir>/.nodestone` and
//! `cache_size` reports only that state, not unrelated files in `cache_dir`.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use nodestone_core::config::{Config, Options, Provider};
use nodestone_core::Client;

const PROVIDER_KEY: &str = "RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk";

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(name: &str) -> Self {
        let base = std::env::var("CARGO_TARGET_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir());
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = base.join(format!(
            "nodestone-cache-layout-{name}-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir_all(&root).unwrap();
        TempRoot(root)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn open(cache_dir: &Path, download_dir: &Path) -> Client {
    Client::open(Config {
        providers: vec![Provider {
            namespace: "fixture".to_string(),
            urls: vec!["http://127.0.0.1:1/manifest.json".to_string()],
            keys: vec![PROVIDER_KEY.to_string()],
            allow_legacy_signatures: false,
        }],
        cache_dir: cache_dir.to_path_buf(),
        download_dir: download_dir.to_path_buf(),
        options: Options {
            enable_dht: Some(false),
            enable_lsd: Some(false),
            ..Options::default()
        },
    })
    .unwrap()
}

fn size_of(path: &Path) -> u64 {
    let Ok(metadata) = fs::metadata(path) else {
        return 0;
    };
    if metadata.is_file() {
        return metadata.len();
    }
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    entries
        .filter_map(|entry| entry.ok())
        .map(|entry| size_of(&entry.path()))
        .sum()
}

#[test]
fn state_is_created_under_dot_nodestone() {
    let temp = TempRoot::new("layout");
    let cache_dir = temp.0.join("cache");
    let download_dir = temp.0.join("download");
    let client = open(&cache_dir, &download_dir);

    let state = cache_dir.join(".nodestone");
    assert!(state.join("cache").join("nsci.db").is_file());
    assert!(state.join("torrents").is_dir());
    assert!(!cache_dir.join("cache").exists());
    assert!(!cache_dir.join("torrents").exists());

    drop(client);
}

#[test]
fn cache_size_counts_only_dot_nodestone_state() {
    let temp = TempRoot::new("size");
    let cache_dir = temp.0.join("cache");
    let download_dir = temp.0.join("download");
    let _client = open(&cache_dir, &download_dir);

    let state = cache_dir.join(".nodestone");
    let expected = size_of(&state);
    assert!(expected > 0);
    fs::write(cache_dir.join("unrelated.bin"), vec![0u8; 1024 * 1024]).unwrap();
    fs::write(cache_dir.join("loose.txt"), b"not sdk state").unwrap();

    let reported = _client.cache_size().unwrap();
    assert_eq!(reported, expected);
    assert!(reported < 1024 * 1024);
}
