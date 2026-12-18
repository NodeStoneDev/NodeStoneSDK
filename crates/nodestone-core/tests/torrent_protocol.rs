use nodestone_core::error::{ErrorCode, ErrorPhase};
use nodestone_core::protocol::torrent::parse_torrent;
use nodestone_core::protocol::url::nsfid_from_url;

const SEEDING_FIXTURE: &[u8] = include_bytes!("fixtures/seeding-fixture.torrent");

fn bytes(value: &[u8]) -> Vec<u8> {
    let mut out = format!("{}:", value.len()).into_bytes();
    out.extend_from_slice(value);
    out
}

fn integer(value: i64) -> Vec<u8> {
    format!("i{value}e").into_bytes()
}

fn list(items: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"l".to_vec();
    for item in items {
        out.extend_from_slice(item);
    }
    out.push(b'e');
    out
}

fn dict(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut sorted: Vec<(&[u8], &[u8])> = entries
        .iter()
        .map(|(key, value)| (key.as_bytes(), value.as_slice()))
        .collect();
    sorted.sort_by(|left, right| left.0.cmp(right.0));
    for pair in sorted.windows(2) {
        assert_ne!(pair[0].0, pair[1].0, "test dictionary has a duplicate key");
    }
    let mut out = b"d".to_vec();
    for (key, value) in sorted {
        out.extend_from_slice(format!("{}:", key.len()).as_bytes());
        out.extend_from_slice(key);
        out.extend_from_slice(value);
    }
    out.push(b'e');
    out
}

fn leaf(length: i64, root_byte: Option<u8>) -> Vec<u8> {
    let mut metadata: Vec<(&str, Vec<u8>)> = vec![("length", integer(length))];
    if let Some(byte) = root_byte {
        metadata.push(("pieces root", bytes(&[byte; 32])));
    }
    dict(&[("", dict(&metadata))])
}

fn v2_torrent(
    name: &str,
    piece_length: i64,
    tree: Vec<u8>,
    extra: Vec<(&str, Vec<u8>)>,
) -> Vec<u8> {
    let mut info: Vec<(&str, Vec<u8>)> = vec![
        ("file tree", tree),
        ("meta version", integer(2)),
        ("name", bytes(name.as_bytes())),
        ("piece length", integer(piece_length)),
    ];
    info.extend(extra);
    dict(&[("info", dict(&info))])
}

fn assert_torrent_invalid(bytes: &[u8], label: &str) {
    let error = parse_torrent(bytes).expect_err(label);
    assert_eq!(
        error.code,
        ErrorCode::TorrentInvalid,
        "{label}: {}",
        error.message
    );
    assert_eq!(error.phase, ErrorPhase::Parse, "{label}");
}

#[test]
fn parses_seeding_fixture_like_inspect() {
    let parsed = parse_torrent(SEEDING_FIXTURE).expect("fixture parses");

    assert_eq!(parsed.name, "nodestone-seed-fixture");
    assert_eq!(
        parsed.torrenthash,
        "a3a3a729dee92dbe99ad6ea7817c4efbb64c77ea9dae13870bd80e94593edee0"
    );
    assert_eq!(parsed.piece_length, 16384);
    assert_eq!(parsed.total_size, 32768);
    assert_eq!(parsed.files.len(), 4);

    let expected = [
        (
            0usize,
            33u64,
            false,
            "libraries.minecraft.net/fixture/alpha.txt",
        ),
        (1, 16351, true, ""),
        (2, 32, false, "piston-meta.mojang.com/fixture/beta.txt"),
        (3, 16352, true, ""),
    ];
    for (file, (index, size, pad_file, rel_path)) in parsed.files.iter().zip(expected) {
        assert_eq!(file.index, index);
        assert_eq!(file.size, size);
        assert_eq!(file.pad_file, pad_file);
        assert_eq!(file.rel_path, rel_path);
    }

    let alpha = &parsed.files[0];
    assert_eq!(
        alpha.orig_urls,
        [
            "http://libraries.minecraft.net/fixture/alpha.txt",
            "https://libraries.minecraft.net/fixture/alpha.txt",
        ]
    );
    assert_eq!(
        alpha.nsfids,
        [
            "url:aHR0cDovL2xpYnJhcmllcy5taW5lY3JhZnQubmV0L2ZpeHR1cmUvYWxwaGEudHh0",
            "url:aHR0cHM6Ly9saWJyYXJpZXMubWluZWNyYWZ0Lm5ldC9maXh0dXJlL2FscGhhLnR4dA==",
        ]
    );
    let beta = &parsed.files[2];
    assert_eq!(
        beta.orig_urls,
        [
            "http://piston-meta.mojang.com/fixture/beta.txt",
            "https://piston-meta.mojang.com/fixture/beta.txt",
        ]
    );
    assert_eq!(
        beta.nsfids,
        [
            "url:aHR0cDovL3Bpc3Rvbi1tZXRhLm1vamFuZy5jb20vZml4dHVyZS9iZXRhLnR4dA==",
            "url:aHR0cHM6Ly9waXN0b24tbWV0YS5tb2phbmcuY29tL2ZpeHR1cmUvYmV0YS50eHQ=",
        ]
    );
    for pad in [&parsed.files[1], &parsed.files[3]] {
        assert!(pad.orig_urls.is_empty());
        assert!(pad.nsfids.is_empty());
    }
    let real_files: Vec<_> = parsed.files.iter().filter(|file| !file.pad_file).collect();
    assert_eq!(real_files.len(), 2);
    assert_eq!(
        real_files.iter().map(|file| file.size).sum::<u64>(),
        33 + 32
    );
}

#[test]
fn normalizes_schemes_and_preserves_raw_file_tree_paths() {
    let tree = dict(&[
        (
            "Example.COM",
            dict(&[(
                "dir",
                dict(&[
                    ("a b.txt", leaf(3, Some(0x11))),
                    ("raw%20.txt", leaf(0, None)),
                ]),
            )]),
        ),
        ("zz.example", dict(&[("c.bin", leaf(5, Some(0x22)))])),
    ]);
    let schemes = list(&[
        bytes(b"HTTP://"),
        bytes(b" ftp "),
        integer(123),
        bytes(b"HTTPS/"),
        bytes(b"http"),
        bytes(b""),
    ]);
    let torrent = v2_torrent("weird-paths", 16384, tree, vec![("ns-schemes", schemes)]);

    let parsed = parse_torrent(&torrent).expect("hand-built torrent parses");
    assert_eq!(parsed.name, "weird-paths");
    assert_eq!(parsed.total_size, 32768);
    assert_eq!(parsed.files.len(), 5);

    let expected = [
        (0usize, 3u64, false, "Example.COM/dir/a b.txt"),
        (1, 16381, true, ""),
        (2, 0, false, "Example.COM/dir/raw%20.txt"),
        (3, 5, false, "zz.example/c.bin"),
        (4, 16379, true, ""),
    ];
    for (file, (index, size, pad_file, rel_path)) in parsed.files.iter().zip(expected) {
        assert_eq!(file.index, index);
        assert_eq!(file.size, size);
        assert_eq!(file.pad_file, pad_file);
        assert_eq!(file.rel_path, rel_path);
    }

    let spaced = &parsed.files[0];
    assert_eq!(
        spaced.orig_urls,
        [
            "http://example.com/dir/a%20b.txt",
            "https://example.com/dir/a%20b.txt",
        ]
    );
    let percent = &parsed.files[2];
    assert_eq!(
        percent.orig_urls,
        [
            "http://example.com/dir/raw%2520.txt",
            "https://example.com/dir/raw%2520.txt",
        ]
    );
    let third = &parsed.files[3];
    assert_eq!(
        third.orig_urls,
        ["http://zz.example/c.bin", "https://zz.example/c.bin"]
    );
    for file in [spaced, percent, third] {
        assert_eq!(file.nsfids.len(), file.orig_urls.len());
        for (url, nsfid) in file.orig_urls.iter().zip(&file.nsfids) {
            assert_eq!(
                nsfid,
                &nsfid_from_url(url).expect("URL is a valid identifier")
            );
        }
    }
}

#[test]
fn defaults_to_https_when_ns_schemes_is_absent_or_empty() {
    let cases: [Vec<(&str, Vec<u8>)>; 2] = [Vec::new(), vec![("ns-schemes", list(&[]))]];
    for extra in cases {
        let tree = dict(&[("h.example", dict(&[("f.txt", leaf(1, Some(1)))]))]);
        let parsed = parse_torrent(&v2_torrent("defaults", 16384, tree, extra))
            .expect("torrent with default scheme parses");
        assert_eq!(parsed.files.len(), 2);
        let file = &parsed.files[0];
        assert_eq!(file.rel_path, "h.example/f.txt");
        assert_eq!(file.orig_urls, ["https://h.example/f.txt"]);
        assert_eq!(
            file.nsfids,
            [nsfid_from_url("https://h.example/f.txt").expect("valid URL")]
        );
        assert_eq!(parsed.files[1].size, 16383);
        assert!(parsed.files[1].pad_file);
        assert_eq!(parsed.total_size, 16384);
    }
}

#[test]
fn single_file_torrent_has_no_rel_path_or_urls() {
    let tree = dict(&[("solo.bin", leaf(10, Some(3)))]);
    let parsed =
        parse_torrent(&v2_torrent("single", 16384, tree, vec![])).expect("single-file torrent");
    assert_eq!(parsed.files.len(), 2);
    let file = &parsed.files[0];
    assert_eq!(file.index, 0);
    assert_eq!(file.rel_path, "");
    assert_eq!(file.size, 10);
    assert!(!file.pad_file);
    assert!(file.orig_urls.is_empty());
    assert!(file.nsfids.is_empty());
    assert_eq!(parsed.files[1].index, 1);
    assert_eq!(parsed.files[1].size, 16374);
    assert!(parsed.files[1].pad_file);
    assert_eq!(parsed.total_size, 16384);
}

#[test]
fn rejects_invalid_torrents() {
    assert_torrent_invalid(b"", "empty input");
    assert_torrent_invalid(b"not bencode", "garbage");
    assert_torrent_invalid(b"i1e", "root is not a dictionary");
    assert_torrent_invalid(b"d3:info", "unterminated dictionary");
    assert_torrent_invalid(&dict(&[("other", integer(1))]), "missing info");
    assert_torrent_invalid(&dict(&[("info", integer(1))]), "info is not a dictionary");
    assert_torrent_invalid(b"d1:c1:a1:a1:be", "unsorted dictionary keys");
    assert_torrent_invalid(b"d1:a1:a1:be", "duplicate dictionary keys");

    let valid_tree = dict(&[("h", dict(&[("f", leaf(1, Some(1)))]))]);
    let valid = v2_torrent("ok", 16384, valid_tree.clone(), vec![]);
    let mut trailing = valid.clone();
    trailing.push(b'x');
    assert_torrent_invalid(&trailing, "trailing bytes");

    let v1_info = dict(&[
        ("meta version", integer(1)),
        ("name", bytes(b"v1")),
        ("piece length", integer(16384)),
    ]);
    assert_torrent_invalid(&dict(&[("info", v1_info)]), "v1-only torrent");

    let no_tree_info = dict(&[
        ("meta version", integer(2)),
        ("name", bytes(b"no-tree")),
        ("piece length", integer(16384)),
    ]);
    assert_torrent_invalid(&dict(&[("info", no_tree_info)]), "missing file tree");

    let no_name_info = dict(&[
        ("file tree", valid_tree.clone()),
        ("meta version", integer(2)),
        ("piece length", integer(16384)),
    ]);
    assert_torrent_invalid(&dict(&[("info", no_name_info)]), "missing name");

    assert_torrent_invalid(
        &v2_torrent("small-piece", 1024, valid_tree.clone(), vec![]),
        "piece length below minimum",
    );
    assert_torrent_invalid(
        &v2_torrent("odd-piece", 20000, valid_tree.clone(), vec![]),
        "piece length not a power of two",
    );

    let no_root_tree = dict(&[("h", dict(&[("f", leaf(5, None))]))]);
    assert_torrent_invalid(
        &v2_torrent("no-root", 16384, no_root_tree, vec![]),
        "missing pieces root",
    );
    let zero_root_tree = dict(&[("h", dict(&[("f", leaf(5, Some(0)))]))]);
    assert_torrent_invalid(
        &v2_torrent("zero-root", 16384, zero_root_tree, vec![]),
        "all-zero pieces root",
    );

    let pad_metadata = dict(&[
        ("attr", bytes(b"p")),
        ("length", integer(1)),
        ("pieces root", bytes(&[1u8; 32])),
    ]);
    let pad_leaf = dict(&[("", pad_metadata)]);
    let pad_tree = dict(&[("h", dict(&[("f", pad_leaf)]))]);
    assert_torrent_invalid(
        &v2_torrent("pad-in-tree", 16384, pad_tree, vec![]),
        "pad attr in file tree",
    );

    let traversal_tree = dict(&[("h", dict(&[("..", leaf(1, Some(1)))]))]);
    assert_torrent_invalid(
        &v2_torrent("traversal", 16384, traversal_tree, vec![]),
        "dot-dot path segment",
    );
    let non_portable_tree = dict(&[("h", dict(&[("a:b.txt", leaf(1, Some(1)))]))]);
    assert_torrent_invalid(
        &v2_torrent("non-portable", 16384, non_portable_tree, vec![]),
        "non-portable path segment",
    );
    let colliding_tree = dict(&[
        ("Host", dict(&[("x.txt", leaf(1, Some(1)))])),
        ("host", dict(&[("x.txt", leaf(1, Some(2)))])),
    ]);
    assert_torrent_invalid(
        &v2_torrent("case-collision", 16384, colliding_tree, vec![]),
        "case-colliding file paths",
    );
}
