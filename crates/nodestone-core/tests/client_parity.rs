use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use nodestone_core::config::{Config, Options, Provider, UploadLimits};
use nodestone_core::error::ErrorCode;
use nodestone_core::types::{FileRequest, SeedVersionOptions};
use nodestone_core::CancelHandle;
use nodestone_core::Client;

struct TempRoot {
    root: PathBuf,
}

impl TempRoot {
    fn new(name: &str) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "nodestone-parity-{name}-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir_all(root.join("cache")).unwrap();
        fs::create_dir_all(root.join("downloads")).unwrap();
        TempRoot { root }
    }

    fn cache(&self) -> PathBuf {
        self.root.join("cache")
    }

    fn downloads(&self) -> PathBuf {
        self.root.join("downloads")
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn open_client(temp: &TempRoot, options: Options) -> Client {
    let provider = Provider {
        namespace: "fixture".to_string(),
        urls: vec!["http://127.0.0.1:1/manifest.json".to_string()],
        keys: vec!["RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk".to_string()],
        allow_legacy_signatures: false,
    };
    Client::open(Config {
        providers: vec![provider],
        cache_dir: temp.cache(),
        download_dir: temp.downloads(),
        options,
    })
    .unwrap()
}

#[test]
fn empty_seed_path_is_rejected_with_invalid_argument() {
    let temp = TempRoot::new("empty-seed");
    let client = open_client(&temp, Options::default());
    let error = client.seed_torrent("   ", None).unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidArgument);
    assert!(error.message.contains("torrent_file must not be empty"));
}

#[test]
fn listen_ports_must_fit_in_u16() {
    let temp = TempRoot::new("listen-port-range");
    for (start, end) in [(70000, 0), (0, 70000), (70000, 70001)] {
        let options = Options {
            listen_port_start: start,
            listen_port_end: end,
            ..Options::default()
        };
        let error = match Client::open(Config {
            providers: vec![Provider {
                namespace: "fixture".to_string(),
                urls: vec!["http://127.0.0.1:1/manifest.json".to_string()],
                keys: vec!["RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk".to_string()],
                allow_legacy_signatures: false,
            }],
            cache_dir: temp.cache(),
            download_dir: temp.downloads(),
            options,
        }) {
            Ok(_) => panic!("listen port range must be rejected"),
            Err(error) => error,
        };
        assert_eq!(error.code, ErrorCode::InvalidArgument);
        assert!(error.message.contains("65535"));
    }
}

#[test]
fn open_rejects_malformed_providers() {
    let temp = TempRoot::new("providers");
    let valid = Provider {
        namespace: "fixture".to_string(),
        urls: vec!["http://127.0.0.1:1/manifest.json".to_string()],
        keys: vec!["RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk".to_string()],
        allow_legacy_signatures: false,
    };
    let invalid = [
        Provider {
            namespace: "   ".to_string(),
            ..valid.clone()
        },
        Provider {
            namespace: " fixture ".to_string(),
            ..valid.clone()
        },
        Provider {
            urls: Vec::new(),
            ..valid.clone()
        },
        Provider {
            urls: vec!["not a URL".to_string()],
            ..valid.clone()
        },
        Provider {
            urls: vec!["ftp://example.invalid/manifest.json".to_string()],
            ..valid.clone()
        },
        Provider {
            urls: vec![
                "http://127.0.0.1:1/manifest.json".to_string(),
                "http://127.0.0.1:1/manifest.json".to_string(),
            ],
            ..valid.clone()
        },
        Provider {
            keys: Vec::new(),
            ..valid.clone()
        },
        Provider {
            keys: vec!["not a key".to_string()],
            ..valid.clone()
        },
        Provider {
            keys: vec![valid.keys[0].clone(), valid.keys[0].clone()],
            ..valid.clone()
        },
    ];
    for (index, provider) in invalid.into_iter().enumerate() {
        let error = match Client::open(Config {
            providers: vec![provider],
            cache_dir: temp.cache(),
            download_dir: temp.downloads(),
            options: Options::default(),
        }) {
            Ok(_) => panic!("invalid provider #{index} was accepted"),
            Err(error) => error,
        };
        assert_eq!(error.code, ErrorCode::InvalidArgument, "provider #{index}");
    }

    let duplicate = match Client::open(Config {
        providers: vec![valid.clone(), valid],
        cache_dir: temp.cache(),
        download_dir: temp.downloads(),
        options: Options::default(),
    }) {
        Ok(_) => panic!("duplicate provider namespace was accepted"),
        Err(error) => error,
    };
    assert_eq!(duplicate.code, ErrorCode::InvalidArgument);
}

#[test]
fn options_defaults_and_user_agent_fallback() {
    let temp = TempRoot::new("defaults");
    let options = Options::default();
    assert_eq!(options.listen_port_start, 6881);
    assert_eq!(options.listen_port_end, 6891);
    assert_eq!(options.stall_timeout_seconds, 30);
    assert_eq!(options.effective_max_web_seed_connections(), 32);
    assert_eq!(options.effective_max_parallel_torrents(), Some(8));
    assert_eq!(options.manifest_ttl_seconds, 60);
    assert_eq!(options.connect_timeout_seconds, 10);
    assert_eq!(options.request_timeout_seconds, 60);
    assert_eq!(options.max_manifest_bytes, 32 * 1024 * 1024);
    assert_eq!(options.max_torrent_bytes, 32 * 1024 * 1024);
    assert_eq!(options.max_sources_to_try, 4);
    assert_eq!(
        options.effective_user_agent(),
        format!("NodestoneSDK/{}", nodestone_core::SDK_VERSION)
    );
    assert_eq!(
        Options {
            user_agent: Some("  ".to_string()),
            ..Options::default()
        }
        .effective_user_agent(),
        format!("NodestoneSDK/{}", nodestone_core::SDK_VERSION)
    );
    assert_eq!(
        Options {
            user_agent: Some("custom".to_string()),
            ..Options::default()
        }
        .effective_user_agent(),
        "custom"
    );
    assert_eq!(
        Options {
            stall_timeout_seconds: 0,
            ..Options::default()
        }
        .effective_stall_timeout_seconds(),
        0
    );
    assert_eq!(
        Options {
            max_parallel_torrents: 0,
            ..Options::default()
        }
        .effective_max_parallel_torrents(),
        None
    );
    assert_eq!(
        Options {
            max_web_seed_connections: -1,
            ..Options::default()
        }
        .effective_max_web_seed_connections(),
        32
    );

    let client = open_client(&temp, options);
    assert_eq!(client.diagnostics_snapshot().manifest_ttl_seconds, 60);
}

#[test]
fn set_options_rejects_immutable_fields_and_applies_mutable_ones() {
    let temp = TempRoot::new("set-options");
    let client = open_client(&temp, Options::default());

    let changed = Options {
        listen_port_start: 7000,
        listen_port_end: 7001,
        ..Options::default()
    };
    let error = client.set_options(changed).unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidArgument);
    assert!(error.message.contains("listen_port_start is fixed"));

    let error = client
        .set_options(Options {
            upload_limits: UploadLimits {
                rate_limit: -5,
                daily_limit: 0,
            },
            ..Options::default()
        })
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidArgument);

    client
        .set_options(Options {
            manifest_ttl_seconds: 120,
            max_parallel_torrents: 2,
            ..Options::default()
        })
        .unwrap();
    let snapshot = client.diagnostics_snapshot();
    assert_eq!(snapshot.manifest_ttl_seconds, 120);
}

#[test]
fn diagnostics_report_nat_default_and_mutable_option() {
    let temp = TempRoot::new("nat-options");
    let client = open_client(&temp, Options::default());
    let snapshot = client.diagnostics_snapshot();
    assert_eq!(snapshot.nat_traversal, "auto");
    assert!(matches!(
        snapshot.port_mapping_transport.as_str(),
        "none" | "natpmp" | "upnp"
    ));
    assert!(
        client.diagnostics().contains("nat traversal auto"),
        "diagnostics should print the NAT mode"
    );

    client
        .set_options(Options {
            nat_traversal: nodestone_core::NatTraversal::Off,
            ..Options::default()
        })
        .unwrap();
    let snapshot = client.diagnostics_snapshot();
    assert_eq!(snapshot.nat_traversal, "off");
    assert!(snapshot.nat_hint.is_empty(), "no hint when NAT is off");
}

#[test]
fn seed_version_cancellation_returns_cancelled_before_reading() {
    let temp = TempRoot::new("seed-cancel");
    let client = open_client(&temp, Options::default());
    let cancel = CancelHandle::new();
    cancel.cancel();
    let options = SeedVersionOptions {
        version_json: "does-not-matter.json".to_string(),
        ..SeedVersionOptions::default()
    };
    let error = client.seed_version(&options, Some(cancel)).unwrap_err();
    assert_eq!(error.code, ErrorCode::Cancelled);
}

#[test]
fn shutdown_is_idempotent_and_stops_callbacks() {
    let temp = TempRoot::new("shutdown");
    let client = open_client(&temp, Options::default());
    client.shutdown();
    client.shutdown();
    assert!(client.diagnostics().contains("shut down"));

    let mut frames = 0usize;
    let mut progress = |_progress| {
        frames += 1;
    };
    let error = client
        .download_files(
            &[FileRequest {
                nsfid_or_url: "sha256:deadbeef".to_string(),
                target_path: None,
            }],
            Some(&mut progress),
            None,
        )
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::NotInitialised);
    assert_eq!(frames, 0);
    assert_eq!(
        client.seed_torrent("", None).unwrap_err().code,
        ErrorCode::NotInitialised
    );
}
