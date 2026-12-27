use nodestone_core::config::{MetadataVerification, Options};

#[test]
fn defaults_match_the_documented_0_4_values() {
    let options = Options::default();
    assert_eq!(options.manifest_ttl_seconds, 60);
    assert_eq!(options.connect_timeout_seconds, 10);
    assert_eq!(options.request_timeout_seconds, 60);
    assert_eq!(options.listen_port_start, 6881);
    assert_eq!(options.listen_port_end, 6891);
    assert_eq!(options.max_manifest_bytes, 32 * 1024 * 1024);
    assert_eq!(options.max_torrent_bytes, 32 * 1024 * 1024);
    assert_eq!(options.max_sources_to_try, 4);
    assert_eq!(options.web_seed_stall_timeout_seconds, 15);
    assert_eq!(options.web_seed_stall_rate_bytes, 1);
    assert_eq!(options.web_seed_dwell_seconds, 8);
    assert_eq!(options.web_seed_stall_limit, 24);
    assert_eq!(options.metadata_verification, MetadataVerification::Auto);
    assert_eq!(options.metadata_timeout_seconds, 15);
    assert_eq!(options.metadata_base_url, "");
    assert_eq!(options.stall_timeout_seconds, 30);
    assert_eq!(options.max_web_seed_connections, 64);
    assert_eq!(options.max_parallel_torrents, 8);
    assert_eq!(options.download_rate_limit, 0);
    assert!(options.enable_peers);
    assert!(options.enable_web_seeds);
}

#[test]
fn zero_values_disable_or_remove_the_limit() {
    let options = Options {
        stall_timeout_seconds: 0,
        max_web_seed_connections: 0,
        max_parallel_torrents: 0,
        ..Options::default()
    };
    // 0 disables the stall check; 0 web seeds selects the 64 default; 0
    // parallel torrents means no limit.
    assert_eq!(options.effective_stall_timeout_seconds(), 0);
    assert_eq!(options.effective_max_web_seed_connections(), 64);
    assert_eq!(options.effective_max_parallel_torrents(), None);
    assert_eq!(options.fail_fast, None);
    assert!(!options.fail_fast_enabled());
    assert!(options.dht_enabled());
    assert!(!options.lsd_enabled());
}

#[test]
fn negative_values_preserve_disable_and_unlimited_mapping() {
    let options = Options {
        stall_timeout_seconds: -1,
        max_web_seed_connections: -1,
        max_parallel_torrents: -1,
        fail_fast: Some(false),
        ..Options::default()
    };
    assert_eq!(options.effective_stall_timeout_seconds(), -1);
    assert_eq!(options.effective_max_web_seed_connections(), 64);
    assert_eq!(options.effective_max_parallel_torrents(), None);
    assert!(!options.fail_fast_enabled());
}

#[test]
fn explicit_values_override_sentinels() {
    let options = Options {
        stall_timeout_seconds: 7,
        max_web_seed_connections: 11,
        max_parallel_torrents: 2,
        ..Options::default()
    };
    assert_eq!(options.effective_stall_timeout_seconds(), 7);
    assert_eq!(options.effective_max_web_seed_connections(), 11);
    assert_eq!(options.effective_max_parallel_torrents(), Some(2));
}
