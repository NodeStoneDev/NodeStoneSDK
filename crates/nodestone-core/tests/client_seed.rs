use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use nodestone_core::config::{Config, NetworkCost, Options, Provider, UploadPolicy};
use nodestone_core::error::ErrorCode;
use nodestone_core::types::{ProgressScope, SeedState};
use nodestone_core::{CancelHandle, Client};

const TORRENT: &[u8] = include_bytes!("fixtures/seeding-fixture.torrent");
const TORRENT_HASH: &str = "a3a3a729dee92dbe99ad6ea7817c4efbb64c77ea9dae13870bd80e94593edee0";
const ALPHA_BODY: &[u8] = b"nodestone seeding fixture: alpha\n";
const BETA_BODY: &[u8] = b"nodestone seeding fixture: beta\n";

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
            "nodestone-seed-{name}-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        TempRoot(root)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn write_seed_content(root: &Path) {
    let alpha = root
        .join("libraries.minecraft.net")
        .join("fixture")
        .join("alpha.txt");
    std::fs::create_dir_all(alpha.parent().unwrap()).unwrap();
    std::fs::write(&alpha, ALPHA_BODY).unwrap();
    let beta = root
        .join("piston-meta.mojang.com")
        .join("fixture")
        .join("beta.txt");
    std::fs::create_dir_all(beta.parent().unwrap()).unwrap();
    std::fs::write(&beta, BETA_BODY).unwrap();
}

fn config(root: &Path) -> Config {
    Config {
        providers: vec![Provider {
            namespace: "fixture".to_string(),
            urls: vec!["http://127.0.0.1:1/manifest.json".to_string()],
            keys: vec!["RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk".to_string()],
            allow_legacy_signatures: false,
        }],
        cache_dir: root.join("cache"),
        download_dir: root.join("download"),
        options: Options {
            enable_dht: Some(false),
            enable_lsd: Some(false),
            ..Options::default()
        },
    }
}

fn wait_for(mut condition: impl FnMut() -> bool, timeout: Duration) -> bool {
    let start = std::time::Instant::now();
    loop {
        if condition() {
            return true;
        }
        if start.elapsed() >= timeout {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn seeds_a_verified_local_torrent_and_services_it() {
    let temp = TempRoot::new("basic");
    let seed_root = temp.path().join("seed-layout");
    write_seed_content(&seed_root);
    let torrent_path = temp.path().join("fixture.torrent");
    std::fs::write(&torrent_path, TORRENT).unwrap();

    let client = Client::open(config(temp.path())).unwrap();
    let hash = client
        .seed_torrent(
            torrent_path.to_str().unwrap(),
            Some(seed_root.to_str().unwrap()),
        )
        .unwrap();
    assert_eq!(hash, TORRENT_HASH);
    assert!(wait_for(
        || client
            .seed_status()
            .map(|statuses| statuses.iter().any(|s| s.state == SeedState::Finished))
            .unwrap_or(false),
        Duration::from_secs(15),
    ));
    let statuses = client.seed_status().unwrap();
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].torrenthash, TORRENT_HASH);
    assert_eq!(statuses[0].name, "nodestone-seed-fixture");
    assert_eq!(statuses[0].total_size, 65);
    assert_eq!(
        client.seed_state(TORRENT_HASH).unwrap(),
        SeedState::Finished
    );

    let frames = Arc::new(std::sync::Mutex::new(Vec::new()));
    let captured = Arc::clone(&frames);
    client
        .service_seed(
            TORRENT_HASH,
            Some(&mut move |progress| captured.lock().unwrap().push(progress)),
            Some(CancelHandle::new()),
        )
        .unwrap();
    let frames = frames.lock().unwrap();
    assert!(!frames.is_empty());
    assert_eq!(frames.last().unwrap().scope, ProgressScope::Seed);
    assert!(frames.last().unwrap().terminal);

    client.pause_seed(TORRENT_HASH).unwrap();
    client.resume_seed(TORRENT_HASH).unwrap();
    client.stop_seed(TORRENT_HASH).unwrap();
    assert!(client.seed_status().unwrap().is_empty());
}

#[test]
fn metered_gate_refuses_seeding_until_policy_allows_it() {
    let temp = TempRoot::new("gate");
    let seed_root = temp.path().join("seed-layout");
    write_seed_content(&seed_root);
    let torrent_path = temp.path().join("fixture.torrent");
    std::fs::write(&torrent_path, TORRENT).unwrap();

    let client = Client::open(config(temp.path())).unwrap();
    assert_eq!(client.network_cost(), NetworkCost::Unknown);
    client.set_network_cost(NetworkCost::Metered).unwrap();
    let error = client
        .seed_torrent(
            torrent_path.to_str().unwrap(),
            Some(seed_root.to_str().unwrap()),
        )
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::UploadDisabled);
    client
        .set_upload_policy(UploadPolicy {
            seed_on_metered: true,
            ..client.upload_policy()
        })
        .unwrap();
    assert_eq!(
        client
            .seed_torrent(
                torrent_path.to_str().unwrap(),
                Some(seed_root.to_str().unwrap())
            )
            .unwrap(),
        TORRENT_HASH
    );
}

#[test]
fn upload_budget_reports_unlimited_and_rejects_negative_limits() {
    let temp = TempRoot::new("budget");
    let client = Client::open(config(temp.path())).unwrap();
    assert_eq!(client.uploaded_today(), 0);
    assert_eq!(client.remaining_daily_upload(), -1);
    assert_eq!(client.upload_policy(), UploadPolicy::default());
    let error = client
        .set_upload_limits(nodestone_core::config::UploadLimits {
            rate_limit: -1,
            daily_limit: 0,
        })
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidArgument);
}

#[test]
fn fastresume_survives_restart_and_invalid_fingerprints_fall_back_to_recheck() {
    let temp = TempRoot::new("fastresume");
    let seed_root = temp.path().join("seed-layout");
    write_seed_content(&seed_root);
    let torrent_path = temp.path().join("fixture.torrent");
    std::fs::write(&torrent_path, TORRENT).unwrap();
    let fastresume = temp
        .path()
        .join("cache")
        .join(".nodestone")
        .join("session")
        .join("fastresume");
    let resume_path = fastresume.join(format!("{TORRENT_HASH}.resume"));
    let fingerprint_path = fastresume.join(format!("{TORRENT_HASH}.fingerprint.json"));

    {
        let client = Client::open(config(temp.path())).unwrap();
        client
            .seed_torrent(
                torrent_path.to_str().unwrap(),
                Some(seed_root.to_str().unwrap()),
            )
            .unwrap();
        assert!(wait_for(
            || client.seed_state(TORRENT_HASH).unwrap() == SeedState::Finished,
            Duration::from_secs(15),
        ));
    }
    assert!(resume_path.is_file());
    assert!(std::fs::metadata(&resume_path).unwrap().len() > 0);
    assert!(fingerprint_path.is_file());
    let fingerprint_before = std::fs::read(&fingerprint_path).unwrap();

    {
        let client = Client::open(config(temp.path())).unwrap();
        client
            .seed_torrent(
                torrent_path.to_str().unwrap(),
                Some(seed_root.to_str().unwrap()),
            )
            .unwrap();
        assert!(wait_for(
            || client.seed_state(TORRENT_HASH).unwrap() == SeedState::Finished,
            Duration::from_secs(15),
        ));
    }
    assert_eq!(
        std::fs::read(&fingerprint_path).unwrap(),
        fingerprint_before
    );

    std::fs::write(&fingerprint_path, b"corrupt").unwrap();
    {
        let client = Client::open(config(temp.path())).unwrap();
        client
            .seed_torrent(
                torrent_path.to_str().unwrap(),
                Some(seed_root.to_str().unwrap()),
            )
            .unwrap();
        assert!(wait_for(
            || client.seed_state(TORRENT_HASH).unwrap() == SeedState::Finished,
            Duration::from_secs(15),
        ));
    }
    let repaired: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&fingerprint_path).unwrap()).unwrap();
    assert_eq!(repaired["torrenthash"], TORRENT_HASH);
}

#[test]
fn stop_seed_discards_fastresume_artifacts() {
    let temp = TempRoot::new("fastresume-remove");
    let seed_root = temp.path().join("seed-layout");
    write_seed_content(&seed_root);
    let torrent_path = temp.path().join("fixture.torrent");
    std::fs::write(&torrent_path, TORRENT).unwrap();
    let fastresume = temp
        .path()
        .join("cache")
        .join(".nodestone")
        .join("session")
        .join("fastresume");
    let resume_path = fastresume.join(format!("{TORRENT_HASH}.resume"));
    let fingerprint_path = fastresume.join(format!("{TORRENT_HASH}.fingerprint.json"));

    {
        let client = Client::open(config(temp.path())).unwrap();
        client
            .seed_torrent(
                torrent_path.to_str().unwrap(),
                Some(seed_root.to_str().unwrap()),
            )
            .unwrap();
        assert!(wait_for(
            || client.seed_state(TORRENT_HASH).unwrap() == SeedState::Finished,
            Duration::from_secs(15),
        ));
    }
    assert!(resume_path.is_file());
    assert!(fingerprint_path.is_file());
    let client = Client::open(config(temp.path())).unwrap();
    client
        .seed_torrent(
            torrent_path.to_str().unwrap(),
            Some(seed_root.to_str().unwrap()),
        )
        .unwrap();
    assert!(wait_for(
        || client.seed_state(TORRENT_HASH).unwrap() == SeedState::Finished,
        Duration::from_secs(15),
    ));
    assert!(resume_path.is_file());
    assert!(fingerprint_path.is_file());
    client.stop_seed(TORRENT_HASH).unwrap();
    assert!(!resume_path.exists());
    assert!(!fingerprint_path.exists());
}
