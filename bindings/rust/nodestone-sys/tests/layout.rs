//! Pins the FFI struct layouts to the ones `native-v0.4.0` was compiled with.
//!
//! These are not "does the struct compile" tests. A wrong layout here is a
//! memory-safety bug, not a type error: `nodestone_options_init()` memsets
//! `sizeof(NodestoneOptions)` bytes of whatever pointer it is handed, and every
//! result struct is written by the SDK through a pointer sized from the C++
//! definition. So the check has to be explicit, and it has to fail loudly when
//! the pin moves and nobody updated the mirror.
//!
//! The expected numbers come from measuring `include/nodestone/c_api.h` at
//! `native-v0.4.0` with the same compiler that builds the SDK
//! (`sizeof` and field offsets), and they are recorded in the SDK's
//! `docs/c-api.md`.

use std::mem::size_of;

use nodestone_sys::*;

/// Byte offset of `$field` inside a `$ty`, measured on an instance rather than
/// with `offset_of!`, which needs Rust 1.77 and this crate supports 1.74.
macro_rules! offset_of_field {
    ($ty:ty, $field:ident) => {{
        // SAFETY: every field of these structs is an integer, a float or a raw
        // pointer, so the all-zero bit pattern is a valid value -- and the value
        // is a plain `Copy` struct with no destructor, so it needs no cleanup.
        let value: $ty = unsafe { std::mem::zeroed() };
        let base = &value as *const $ty as usize;
        let field = &value.$field as *const _ as usize;
        field - base
    }};
}

#[test]
fn upload_limits_is_two_aligned_i64s() {
    assert_eq!(size_of::<NodestoneUploadLimits>(), 16);
    assert_eq!(offset_of_field!(NodestoneUploadLimits, rate_limit), 0);
    assert_eq!(offset_of_field!(NodestoneUploadLimits, daily_limit), 8);
}

#[test]
fn upload_policy_matches_the_c_definition() {
    // struct_size (8) + three ints; the trailing int pads to 8-byte alignment.
    assert_eq!(size_of::<NodestoneUploadPolicy>(), 24);
    assert_eq!(offset_of_field!(NodestoneUploadPolicy, struct_size), 0);
    assert_eq!(offset_of_field!(NodestoneUploadPolicy, seed_on_metered), 8);
    assert_eq!(
        offset_of_field!(NodestoneUploadPolicy, upload_while_downloading),
        12
    );
    assert_eq!(
        offset_of_field!(NodestoneUploadPolicy, detect_network_cost),
        16
    );
}

#[test]
fn provider_matches_the_c_definition() {
    // 5 fields of 8 bytes + the trailing `allow_legacy_signatures` int, padded
    // to the struct's 8-byte alignment: 48, up from 40 in 0.2.x.
    assert_eq!(size_of::<NodestoneProvider>(), 48);
    assert_eq!(offset_of_field!(NodestoneProvider, namespace_id), 0);
    assert_eq!(offset_of_field!(NodestoneProvider, urls), 8);
    assert_eq!(offset_of_field!(NodestoneProvider, url_count), 16);
    assert_eq!(offset_of_field!(NodestoneProvider, minisign_keys), 24);
    assert_eq!(offset_of_field!(NodestoneProvider, key_count), 32);
    assert_eq!(
        offset_of_field!(NodestoneProvider, allow_legacy_signatures),
        40
    );
}

#[test]
fn provider_info_matches_the_c_definition() {
    assert_eq!(size_of::<NodestoneProviderInfo>(), 48);
    assert_eq!(
        offset_of_field!(NodestoneProviderInfo, allow_legacy_signatures),
        40
    );
}

#[test]
fn options_matches_the_c_definition() {
    // 112 in every released 0.2.x bundle -> 144 in 0.3.0 -> 200 in 0.4.0. The
    // offsets below are the ones the SDK's own docs quote, so a failure here
    // means either this mirror or that documentation is wrong, and the SDK
    // header is the judge.
    assert_eq!(size_of::<NodestoneOptions>(), 200);
    assert_eq!(offset_of_field!(NodestoneOptions, manifest_ttl_seconds), 0);
    assert_eq!(offset_of_field!(NodestoneOptions, max_manifest_bytes), 16);
    assert_eq!(offset_of_field!(NodestoneOptions, session_state_path), 40);
    assert_eq!(offset_of_field!(NodestoneOptions, source_filter), 84);
    assert_eq!(offset_of_field!(NodestoneOptions, user_agent), 96);
    assert_eq!(offset_of_field!(NodestoneOptions, client_id), 104);
    assert_eq!(
        offset_of_field!(NodestoneOptions, stall_timeout_seconds),
        112
    );
    assert_eq!(
        offset_of_field!(NodestoneOptions, max_parallel_torrents),
        116
    );
    assert_eq!(offset_of_field!(NodestoneOptions, upload_rate_limit), 120);
    assert_eq!(offset_of_field!(NodestoneOptions, upload_limits), 128);
    // 0.4.0 tail, appended in exact C order after upload_limits (ends at 144).
    assert_eq!(
        offset_of_field!(NodestoneOptions, metadata_verification),
        144
    );
    assert_eq!(offset_of_field!(NodestoneOptions, metadata_base_url), 152);
    assert_eq!(
        offset_of_field!(NodestoneOptions, metadata_timeout_seconds),
        160
    );
    assert_eq!(
        offset_of_field!(NodestoneOptions, version_metadata_ids),
        168
    );
    assert_eq!(
        offset_of_field!(NodestoneOptions, version_metadata_id_count),
        176
    );
    assert_eq!(
        offset_of_field!(NodestoneOptions, web_seed_stall_timeout_seconds),
        184
    );
    assert_eq!(
        offset_of_field!(NodestoneOptions, web_seed_stall_rate_bytes),
        188
    );
    assert_eq!(
        offset_of_field!(NodestoneOptions, web_seed_dwell_seconds),
        192
    );
    assert_eq!(
        offset_of_field!(NodestoneOptions, web_seed_stall_limit),
        196
    );
}

#[test]
fn batch_result_matches_the_c_definition() {
    // 40 in 0.3.0 -> 48 in 0.4.0: the two verification counters sit after
    // failure_count.
    assert_eq!(size_of::<NodestoneBatchResult>(), 48);
    assert_eq!(offset_of_field!(NodestoneBatchResult, files), 0);
    assert_eq!(offset_of_field!(NodestoneBatchResult, file_count), 8);
    assert_eq!(offset_of_field!(NodestoneBatchResult, failed_nsfids), 16);
    assert_eq!(offset_of_field!(NodestoneBatchResult, failed_codes), 24);
    assert_eq!(offset_of_field!(NodestoneBatchResult, failure_count), 32);
    assert_eq!(offset_of_field!(NodestoneBatchResult, files_verified), 40);
    assert_eq!(
        offset_of_field!(NodestoneBatchResult, files_unverifiable),
        44
    );
}

#[test]
fn seed_version_result_matches_the_c_definition() {
    assert_eq!(size_of::<NodestoneSeedVersionResult>(), 88);
    assert_eq!(offset_of_field!(NodestoneSeedVersionResult, version_id), 0);
    assert_eq!(
        offset_of_field!(NodestoneSeedVersionResult, torrents_added),
        8
    );
    assert_eq!(
        offset_of_field!(NodestoneSeedVersionResult, files_seeded),
        16
    );
    assert_eq!(
        offset_of_field!(NodestoneSeedVersionResult, files_missing),
        24
    );
    assert_eq!(
        offset_of_field!(NodestoneSeedVersionResult, files_unknown),
        32
    );
    assert_eq!(
        offset_of_field!(NodestoneSeedVersionResult, torrent_hashes),
        40
    );
    assert_eq!(
        offset_of_field!(NodestoneSeedVersionResult, torrent_hash_count),
        48
    );
    assert_eq!(offset_of_field!(NodestoneSeedVersionResult, missing), 56);
    assert_eq!(
        offset_of_field!(NodestoneSeedVersionResult, missing_count),
        64
    );
    assert_eq!(offset_of_field!(NodestoneSeedVersionResult, unknown), 72);
    assert_eq!(
        offset_of_field!(NodestoneSeedVersionResult, unknown_count),
        80
    );
}

#[test]
fn seed_file_plan_matches_the_c_definition() {
    assert_eq!(size_of::<NodestoneSeedFilePlan>(), 48);
    assert_eq!(offset_of_field!(NodestoneSeedFilePlan, file_index), 0);
    assert_eq!(offset_of_field!(NodestoneSeedFilePlan, rel_path), 8);
    assert_eq!(offset_of_field!(NodestoneSeedFilePlan, expected_path), 16);
    assert_eq!(offset_of_field!(NodestoneSeedFilePlan, size), 24);
    assert_eq!(offset_of_field!(NodestoneSeedFilePlan, actual_size), 32);
    assert_eq!(offset_of_field!(NodestoneSeedFilePlan, present), 40);
}

#[test]
fn seed_plan_matches_the_c_definition() {
    assert_eq!(size_of::<NodestoneSeedPlan>(), 72);
    assert_eq!(offset_of_field!(NodestoneSeedPlan, torrenthash), 0);
    assert_eq!(offset_of_field!(NodestoneSeedPlan, name), 8);
    assert_eq!(offset_of_field!(NodestoneSeedPlan, content_path), 16);
    assert_eq!(offset_of_field!(NodestoneSeedPlan, files), 24);
    assert_eq!(offset_of_field!(NodestoneSeedPlan, file_count), 32);
    assert_eq!(offset_of_field!(NodestoneSeedPlan, missing), 40);
    assert_eq!(offset_of_field!(NodestoneSeedPlan, missing_count), 48);
    assert_eq!(offset_of_field!(NodestoneSeedPlan, size_mismatch), 56);
    assert_eq!(offset_of_field!(NodestoneSeedPlan, size_mismatch_count), 64);
}

#[test]
fn progress_matches_the_c_definition() {
    // 40 in 0.2.x -> 88. The seven trailing fields are the aggregate swarm
    // state the download callbacks now report.
    assert_eq!(size_of::<NodestoneProgress>(), 88);
    assert_eq!(offset_of_field!(NodestoneProgress, current_nsfid), 24);
    assert_eq!(offset_of_field!(NodestoneProgress, rate), 32);
    assert_eq!(offset_of_field!(NodestoneProgress, upload_rate), 40);
    assert_eq!(offset_of_field!(NodestoneProgress, download_rate), 48);
    assert_eq!(offset_of_field!(NodestoneProgress, num_peers), 56);
    assert_eq!(offset_of_field!(NodestoneProgress, num_seeds), 60);
    assert_eq!(offset_of_field!(NodestoneProgress, torrent_count), 64);
    assert_eq!(offset_of_field!(NodestoneProgress, total_upload), 72);
    assert_eq!(offset_of_field!(NodestoneProgress, total_download), 80);
}
