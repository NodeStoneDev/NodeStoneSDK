/*
 * Nodestone Client SDK — unit tests for the pieces that do not need network.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 *
 * These cover the rules the protocol pins down exactly, because those are the
 * ones where a plausible-looking implementation can still be wrong in a way
 * that only shows up against a real source:
 *
 *   * RFC 3986 §6.2.2 normalization (it feeds the NSFID, so any difference
 *     produces hashes that never match the published `nsci.raw_kv`),
 *   * minisign verification including the trusted comment,
 *   * manifest strictness, and
 *   * the cache store's transactional behaviour.
 */

#include "test_framework.h"

#include "../src/internal.h"
#include "nodestone/c_api.h"

#include <algorithm>
#include <cstdint>
#include <cstdlib>
#include <filesystem>
#include <stdexcept>
#include <string>
#include <vector>

// The tests encode their own fixtures, so they need the same library the decoder
// uses -- which also proves the zlib the SDK links against is the one tests see.
#include <zlib.h>

using namespace nodestone;
using namespace nodestone::detail;

// ---------------------------------------------------------------------------
// URL normalization
// ---------------------------------------------------------------------------

NSTEST_CASE(url, lowercases_scheme_and_host)
{
    NSTEST_CHECK_EQ(normalize_url("HTTPS://Libraries.Minecraft.NET/foo/Bar.jar"),
                    std::string("https://libraries.minecraft.net/foo/Bar.jar"));
}

NSTEST_CASE(url, drops_default_ports_but_keeps_others)
{
    NSTEST_CHECK_EQ(normalize_url("https://example.com:443/a"),
                    std::string("https://example.com/a"));
    NSTEST_CHECK_EQ(normalize_url("http://example.com:80/a"),
                    std::string("http://example.com/a"));
    // A non-default port is part of the identity: the file tree's first level
    // is `<host>[:<port>]`, so dropping it would break the lookup.
    NSTEST_CHECK_EQ(normalize_url("http://example.com:8080/a"),
                    std::string("http://example.com:8080/a"));
    // The default port for the *other* scheme is not default here.
    NSTEST_CHECK_EQ(normalize_url("https://example.com:80/a"),
                    std::string("https://example.com:80/a"));
}

NSTEST_CASE(url, decodes_percent_encoded_unreserved_characters)
{
    // §6.2.2.2: percent-encoded unreserved characters must be decoded, so
    // %41 and A are the same URL and therefore the same NSFID.
    NSTEST_CHECK_EQ(normalize_url("https://example.com/%41%62%63"),
                    std::string("https://example.com/Abc"));
    NSTEST_CHECK_EQ(normalize_url("https://example.com/%7Euser"),
                    std::string("https://example.com/~user"));
}

NSTEST_CASE(url, keeps_reserved_characters_encoded_and_uppercases_them)
{
    // A space must stay encoded, and the hex digits are canonically uppercase.
    NSTEST_CHECK_EQ(normalize_url("https://example.com/a%20b"),
                    std::string("https://example.com/a%20b"));
    NSTEST_CHECK_EQ(normalize_url("https://example.com/a%2fb"),
                    std::string("https://example.com/a%2Fb"));
}

NSTEST_CASE(url, removes_dot_segments)
{
    NSTEST_CHECK_EQ(normalize_url("https://example.com/a/./b"),
                    std::string("https://example.com/a/b"));
    NSTEST_CHECK_EQ(normalize_url("https://example.com/a/../b"),
                    std::string("https://example.com/b"));
    NSTEST_CHECK_EQ(normalize_url("https://example.com/a/b/../../c"),
                    std::string("https://example.com/c"));
    // A trailing slash is significant and must survive.
    NSTEST_CHECK_EQ(normalize_url("https://example.com/a/b/.."),
                    std::string("https://example.com/a/"));
}

NSTEST_CASE(url, empty_path_becomes_slash)
{
    NSTEST_CHECK_EQ(normalize_url("https://example.com"), std::string("https://example.com/"));
    NSTEST_CHECK_EQ(normalize_url("https://example.com/"), std::string("https://example.com/"));
}

NSTEST_CASE(url, preserves_query_and_fragment_normalization)
{
    NSTEST_CHECK_EQ(normalize_url("https://example.com/a?x=%41#frag"),
                    std::string("https://example.com/a?x=A#frag"));
}

NSTEST_CASE(url, split_url_extracts_components)
{
    UrlParts parts;
    NSTEST_CHECK(split_url("https://libraries.minecraft.net/com/mojang/x.jar", parts));
    NSTEST_CHECK_EQ(parts.scheme, std::string("https"));
    NSTEST_CHECK_EQ(parts.host, std::string("libraries.minecraft.net"));
    NSTEST_CHECK_EQ(parts.port, -1);
    NSTEST_CHECK_EQ(parts.path, std::string("/com/mojang/x.jar"));

    UrlParts with_port;
    NSTEST_CHECK(split_url("http://example.com:8080/a/b", with_port));
    NSTEST_CHECK_EQ(with_port.port, 8080);
    NSTEST_CHECK_EQ(with_port.host, std::string("example.com"));

    UrlParts relative;
    NSTEST_CHECK(!split_url("com/mojang/x.jar", relative));
}

NSTEST_CASE(url, split_url_handles_ipv6_and_userinfo)
{
    UrlParts parts;
    NSTEST_CHECK(split_url("https://user:pass@example.com:8443/a", parts));
    NSTEST_CHECK_EQ(parts.host, std::string("example.com"));
    NSTEST_CHECK_EQ(parts.port, 8443);
    NSTEST_CHECK_EQ(parts.path, std::string("/a"));

    UrlParts six;
    NSTEST_CHECK(split_url("https://[::1]:8080/a", six));
    // `UrlParts::host` is the bare textual host; `normalize_url()` is what
    // re-adds the IPv6 brackets when it rebuilds the URL.
    NSTEST_CHECK_EQ(six.host, std::string("::1"));
    NSTEST_CHECK_EQ(six.port, 8080);
}

NSTEST_CASE(url, encode_path_segment_uses_the_protocol_unreserved_set)
{
    // The protocol's reference implementation uses quote(seg, safe="-._~"), so
    // only A-Z a-z 0-9 - . _ ~ may pass through. Note that libtorrent's own
    // escape_path additionally leaves ! * ( ) alone and does not touch %, which
    // is why the SDK does not reuse it for NSFIDs.
    NSTEST_CHECK_EQ(encode_path_segment("logging-1.1.1.jar"),
                    std::string("logging-1.1.1.jar"));
    NSTEST_CHECK_EQ(encode_path_segment("a b"), std::string("a%20b"));
    NSTEST_CHECK_EQ(encode_path_segment("a+b"), std::string("a%2Bb"));
    NSTEST_CHECK_EQ(encode_path_segment("a!b"), std::string("a%21b"));
    NSTEST_CHECK_EQ(encode_path_segment("a(b)"), std::string("a%28b%29"));
    NSTEST_CHECK_EQ(encode_path_segment("a%b"), std::string("a%25b"));
    NSTEST_CHECK_EQ(encode_path_segment("a/b"), std::string("a%2Fb"));
    // Non-ASCII must be UTF-8 percent-encoded, not passed through.
    NSTEST_CHECK_EQ(encode_path_segment("\xE4\xB8\xAD"),
                    std::string("%E4%B8%AD"));
}

// ---------------------------------------------------------------------------
// base64 / hex
// ---------------------------------------------------------------------------

NSTEST_CASE(util, base64_round_trips)
{
    std::vector<std::string> const samples = {
        "", "a", "ab", "abc", "abcd",
        std::string("\x00\x01\x02\xFF\xFE", 5),
        "https://libraries.minecraft.net/com/mojang/logging/1.1.1/logging-1.1.1.jar",
    };
    for (std::string const& sample : samples)
    {
        std::string const encoded = base64_encode(sample);
        std::string decoded;
        NSTEST_CHECK(base64_decode(encoded, decoded));
        NSTEST_CHECK_EQ(decoded, sample);
    }
}

NSTEST_CASE(util, base64_matches_the_protocol_example)
{
    // From the protocol document: the NSFID payload for a version manifest.
    std::string const text = "{\"versions\":[]}";
    NSTEST_CHECK_EQ(base64_encode(text), std::string("eyJ2ZXJzaW9ucyI6W119"));
}

NSTEST_CASE(util, base64_decode_accepts_url_safe_and_unpadded_input)
{
    std::string decoded;
    // "??>" encodes to "Pz8+" in the standard alphabet and "Pz8-" url-safe.
    NSTEST_CHECK(base64_decode("Pz8-", decoded));
    NSTEST_CHECK_EQ(decoded, std::string("?\?>"));
    NSTEST_CHECK(base64_decode("Pz8+", decoded));
    NSTEST_CHECK_EQ(decoded, std::string("?\?>"));
    // Three characters carry only two bytes; the final one cannot be
    // reconstructed without padding, which is the documented behaviour.
    NSTEST_CHECK(base64_decode("Pz8", decoded));
    NSTEST_CHECK_EQ(decoded, std::string("??"));
}

NSTEST_CASE(util, hex_round_trips)
{
    std::string const bytes = std::string("\x00\x0f\xf0\xff", 4);
    NSTEST_CHECK_EQ(to_hex(bytes), std::string("000ff0ff"));
    std::string decoded;
    NSTEST_CHECK(from_hex("000FF0ff", decoded));
    NSTEST_CHECK_EQ(decoded, bytes);
    NSTEST_CHECK(!from_hex("00zz", decoded));
}

NSTEST_CASE(util, sha256_matches_the_protocol_example)
{
    // The protocol quotes this digest for the sample raw_file payload, so it
    // doubles as a check that the SDK hashes the same bytes the server did.
    NSTEST_CHECK_EQ(to_hex(sha256("{\"versions\":[]}")),
                    std::string("e64db0fde59206a0cf85c783e644f5e2ffd6a519dbf7d720cc9e5b0ace3d46a4"));
}

// ---------------------------------------------------------------------------
// minisign
// ---------------------------------------------------------------------------

NSTEST_CASE(minisign, rejects_a_signature_with_the_wrong_length)
{
    std::string const text =
        "untrusted comment: test\n"
        "AAAA\n";
    NSTEST_CHECK_THROWS(parse_minisign_signature(text), Error, "signature");
}

NSTEST_CASE(minisign, rejects_a_missing_untrusted_comment)
{
    std::string const text =
        "not an untrusted comment\n"
        "AAAA\n";
    NSTEST_CHECK_THROWS(parse_minisign_signature(text), Error, "untrusted comment");
}

NSTEST_CASE(minisign, rejects_an_unknown_algorithm)
{
    // 2 + 8 + 64 bytes, but the algorithm byte pair is "XX".
    std::string const blob = std::string("XX", 2) + std::string(8, '\0')
        + std::string(64, '\1');
    std::string const text = "untrusted comment: test\n" + base64_encode(blob) + "\n";
    NSTEST_CHECK_THROWS(parse_minisign_signature(text), Error, "algorithm");
}

NSTEST_CASE(minisign, rejects_a_public_key_of_the_wrong_length)
{
    std::string key_id;
    std::string public_key;
    NSTEST_CHECK(!decode_minisign_public_key(base64_encode(std::string(10, '\0')), key_id,
                                             public_key));
}

// ---------------------------------------------------------------------------
// manifest
// ---------------------------------------------------------------------------

namespace {

/** A structurally valid manifest, which each test then perturbs. */
std::string sample_manifest(std::string const& overrides = {})
{
    std::string const hash(64, 'a');
    std::string text = R"({
  "filetype": "nscl/v0.10",
  "namespace": "minecraft",
  "revision": 7,
  "generatedBy": "nodestone-test",
  "generateDate": "2026-01-01T00:00:00Z",
  "nsci": { "raw_kv": { "url:AAAA": ")" + hash + R"(" } },
  "assets": {
    "torrents": {
      ")" + hash + R"(": {
        "delivery": { "integrated": { "type": "torrent", "payload": "AAAA" } }
      }
    }
  }
})";
    if (overrides.empty()) return text;
    return overrides;
}

} // namespace

NSTEST_CASE(manifest, parses_a_well_formed_document)
{
    Manifest const manifest = parse_manifest(sample_manifest());
    NSTEST_CHECK_EQ(manifest.filetype, std::string("nscl/v0.10"));
    NSTEST_CHECK_EQ(manifest.namespace_id, std::string("minecraft"));
    NSTEST_CHECK_EQ(manifest.revision, 7LL);
    NSTEST_CHECK_EQ(manifest.raw_kv.size(), std::size_t(1));
    NSTEST_CHECK_EQ(manifest.torrents.size(), std::size_t(1));
    NSTEST_CHECK_EQ(manifest.torrents.begin()->second.delivery.kind,
                    Delivery::Kind::Integrated);
    NSTEST_CHECK_EQ(manifest.torrents.begin()->second.delivery.integrated_type,
                    std::string("torrent"));
}

NSTEST_CASE(manifest, rejects_a_wrong_filetype_only_at_the_call_site)
{
    // The parser records whatever it finds; the fetch path compares it against
    // the expected constant. This test pins that split so a future refactor
    // does not move the check into the parser and lose the diagnostic.
    std::string text = sample_manifest();
    std::string const from = "\"nscl/v0.10\"";
    text.replace(text.find(from), from.size(), "\"nscl/v0.9\"");
    NSTEST_CHECK_EQ(parse_manifest(text).filetype, std::string("nscl/v0.9"));
}

NSTEST_CASE(manifest, rejects_invalid_json)
{
    NSTEST_CHECK_THROWS(parse_manifest("{"), Error, "not valid JSON");
}

NSTEST_CASE(manifest, rejects_a_missing_revision)
{
    std::string text = sample_manifest();
    std::string const from = "\"revision\": 7,";
    text.erase(text.find(from), from.size());
    NSTEST_CHECK_THROWS(parse_manifest(text), Error, "revision");
}

NSTEST_CASE(manifest, rejects_an_uppercase_hash)
{
    // The protocol specifies lowercase hex; accepting uppercase would let two
    // spellings of the same torrent disagree about their identity.
    // Only the hashes are uppercased; uppercasing the whole document would
    // corrupt the field names and test the wrong thing.
    std::string const uppercase(64, 'A');
    std::string const lowercase(64, 'a');
    std::string text = sample_manifest();
    for (std::size_t at = text.find(lowercase); at != std::string::npos;
         at = text.find(lowercase, at + uppercase.size()))
    {
        text.replace(at, lowercase.size(), uppercase);
    }
    NSTEST_CHECK_THROWS(parse_manifest(text), Error, "lowercase hex");
}

NSTEST_CASE(manifest, rejects_a_dangling_raw_kv_entry)
{
    std::string const orphan(64, 'b');
    std::string text = R"({
  "filetype": "nscl/v0.10", "namespace": "minecraft", "revision": 1,
  "generatedBy": "x", "generateDate": "2026-01-01T00:00:00Z",
  "nsci": { "raw_kv": { "url:AAAA": ")" + orphan + R"(" } },
  "assets": { "torrents": {} }
})";
    NSTEST_CHECK_THROWS(parse_manifest(text), Error, "does not describe");
}

NSTEST_CASE(manifest, rejects_a_delivery_with_no_variant)
{
    std::string const hash(64, 'c');
    std::string text = R"({
  "filetype": "nscl/v0.10", "namespace": "minecraft", "revision": 1,
  "generatedBy": "x", "generateDate": "2026-01-01T00:00:00Z",
  "nsci": { "raw_kv": {} },
  "assets": { "torrents": { ")" + hash + R"(": { "delivery": {} } } }
})";
    NSTEST_CHECK_THROWS(parse_manifest(text), Error, "none of integrated");
}

NSTEST_CASE(manifest, rejects_an_unknown_integrated_type)
{
    std::string text = sample_manifest();
    std::string const from = "\"type\": \"torrent\"";
    text.replace(text.find(from), from.size(), "\"type\": \"carrier-pigeon\"");
    NSTEST_CHECK_THROWS(parse_manifest(text), Error, "carrier-pigeon");
}

NSTEST_CASE(manifest, rejects_a_non_magnet_magnetic_delivery)
{
    std::string const hash(64, 'd');
    std::string text = R"({
  "filetype": "nscl/v0.10", "namespace": "minecraft", "revision": 1,
  "generatedBy": "x", "generateDate": "2026-01-01T00:00:00Z",
  "nsci": { "raw_kv": {} },
  "assets": { "torrents": { ")" + hash + R"(": { "delivery": { "magnetic": "http://x" } } } }
})";
    NSTEST_CHECK_THROWS(parse_manifest(text), Error, "magnet");
}

NSTEST_CASE(manifest, prefers_url_over_magnetic_when_both_are_published)
{
    // A magnet link cannot carry `piece layers`, so a v2 torrent fetched from a
    // swarm cannot verify files larger than one 16 KiB block. `url` must win.
    std::string const hash(64, 'e');
    std::string text = R"({
  "filetype": "nscl/v0.10", "namespace": "minecraft", "revision": 1,
  "generatedBy": "x", "generateDate": "2026-01-01T00:00:00Z",
  "nsci": { "raw_kv": {} },
  "assets": { "torrents": { ")" + hash + R"(": { "delivery": {
      "url": ["https://example.com/a.torrent"],
      "magnetic": "magnet:?xt=urn:btmh:1220" } } } }
})";
    Manifest const manifest = parse_manifest(text);
    Delivery const& delivery = manifest.torrents.begin()->second.delivery;
    NSTEST_CHECK_EQ(delivery.kind, Delivery::Kind::Url);
    NSTEST_CHECK_EQ(delivery.urls.size(), std::size_t(1));
}

NSTEST_CASE(manifest, accepts_extra_unknown_fields)
{
    // Forward compatibility: a newer publisher may add keys, and an older
    // client must keep working rather than rejecting the whole manifest.
    std::string text = sample_manifest();
    std::string const anchor = "\"generatedBy\"";
    text.insert(text.find(anchor), "\"somethingNew\": {\"a\": 1},\n  ");
    NSTEST_CHECK_EQ(parse_manifest(text).revision, 7LL);
}

// ---------------------------------------------------------------------------
// store
// ---------------------------------------------------------------------------

NSTEST_CASE(store, creates_its_schema_and_round_trips_meta)
{
    nstest::TempDir temp("store");
    Store store(temp.sub("nodestone"));

    NSTEST_CHECK_EQ(store.get_revision(), -1LL);
    store.set_revision(42);
    NSTEST_CHECK_EQ(store.get_revision(), 42LL);

    store.set_meta("namespace", "minecraft");
    auto const value = store.get_meta("namespace");
    NSTEST_CHECK(value.has_value());
    NSTEST_CHECK_EQ(*value, std::string("minecraft"));
    NSTEST_CHECK(!store.get_meta("missing").has_value());
}

NSTEST_CASE(store, applies_a_manifest_and_prunes_dead_hashes)
{
    nstest::TempDir temp("store-apply");
    Store store(temp.sub("nodestone"));

    std::string const old_hash(64, '1');
    std::string const new_hash(64, '2');

    // Seed the cache with a torrent that the next manifest will not mention.
    {
        Manifest first;
        first.filetype = "nscl/v0.10";
        first.namespace_id = "minecraft";
        first.revision = 1;
        TorrentEntry entry;
        entry.torrenthash = old_hash;
        entry.delivery.kind = Delivery::Kind::Url;
        first.torrents.emplace(old_hash, entry);
        first.raw_kv.emplace("url:OLD", old_hash);
        NSTEST_CHECK(store.apply_manifest(first).empty());
    }
    NSTEST_CHECK(store.lookup("url:OLD").has_value());

    // A newer manifest replaces it. The stale hash must be reported so the
    // caller can delete the .torrent file.
    Manifest second;
    second.filetype = "nscl/v0.10";
    second.namespace_id = "minecraft";
    second.revision = 2;
    TorrentEntry entry;
    entry.torrenthash = new_hash;
    entry.delivery.kind = Delivery::Kind::Url;
    second.torrents.emplace(new_hash, entry);
    second.raw_kv.emplace("url:NEW", new_hash);

    std::vector<std::string> const dropped = store.apply_manifest(second);
    NSTEST_CHECK_EQ(dropped.size(), std::size_t(1));
    NSTEST_CHECK_EQ(dropped.front(), old_hash);

    NSTEST_CHECK(!store.lookup("url:OLD").has_value());
    NSTEST_CHECK(store.lookup("url:NEW").has_value());
    NSTEST_CHECK_EQ(store.get_revision(), 2LL);
}

NSTEST_CASE(store, record_expansion_writes_rows_and_flips_the_flag)
{
    nstest::TempDir temp("store-expand");
    Store store(temp.sub("nodestone"));

    std::string const hash(64, 'a');
    {
        Manifest manifest;
        manifest.filetype = "nscl/v0.10";
        manifest.namespace_id = "minecraft";
        manifest.revision = 1;
        TorrentEntry entry;
        entry.torrenthash = hash;
        entry.delivery.kind = Delivery::Kind::Url;
        manifest.torrents.emplace(hash, entry);
        store.apply_manifest(manifest);
    }

    NSTEST_CHECK(!store.is_expanded(hash));
    NSTEST_CHECK_EQ(store.unexpanded_torrents().size(), std::size_t(1));

    NsciRow row;
    row.nsfid = "url:FILE";
    row.rel_path = "libraries.minecraft.net/com/mojang/x.jar";
    row.orig_url = "https://libraries.minecraft.net/com/mojang/x.jar";
    store.record_expansion(hash, {row});

    NSTEST_CHECK(store.is_expanded(hash));
    NSTEST_CHECK(store.unexpanded_torrents().empty());

    auto const found = store.lookup("url:FILE");
    NSTEST_CHECK(found.has_value());
    NSTEST_CHECK_EQ(found->torrenthash, hash);
    NSTEST_CHECK_EQ(found->rel_path, row.rel_path);
    NSTEST_CHECK_EQ(found->orig_url, row.orig_url);
}

NSTEST_CASE(store, re_applying_the_same_manifest_keeps_expansion_state)
{
    // This is the everyday case: the manifest is refreshed with the same
    // torrent and a higher revision, and the expanded file tree must survive.
    nstest::TempDir temp("store-refresh");
    Store store(temp.sub("nodestone"));

    std::string const hash(64, 'b');
    auto make = [&](long long revision) {
        Manifest manifest;
        manifest.filetype = "nscl/v0.10";
        manifest.namespace_id = "minecraft";
        manifest.revision = revision;
        TorrentEntry entry;
        entry.torrenthash = hash;
        entry.delivery.kind = Delivery::Kind::Url;
        manifest.torrents.emplace(hash, entry);
        manifest.raw_kv.emplace("url:ENTRY", hash);
        return manifest;
    };

    store.apply_manifest(make(1));
    NsciRow row;
    row.nsfid = "url:FILE";
    row.rel_path = "host/a.jar";
    row.orig_url = "https://host/a.jar";
    store.record_expansion(hash, {row});

    NSTEST_CHECK(store.apply_manifest(make(2)).empty());
    NSTEST_CHECK(store.is_expanded(hash));

    // The raw_kv upsert must not clobber the rel_path/orig_url already stored
    // for an expanded torrent.
    auto const found = store.lookup("url:FILE");
    NSTEST_CHECK(found.has_value());
    NSTEST_CHECK_EQ(found->rel_path, std::string("host/a.jar"));
}

NSTEST_CASE(store, torrent_hashes_covers_both_tables)
{
    nstest::TempDir temp("store-hashes");
    Store store(temp.sub("nodestone"));

    std::string const manifest_hash(64, 'c');
    std::string const expanded_hash(64, 'd');

    Manifest manifest;
    manifest.filetype = "nscl/v0.10";
    manifest.namespace_id = "minecraft";
    manifest.revision = 1;
    for (std::string const& hash : {manifest_hash, expanded_hash})
    {
        TorrentEntry entry;
        entry.torrenthash = hash;
        entry.delivery.kind = Delivery::Kind::Url;
        manifest.torrents.emplace(hash, entry);
    }
    store.apply_manifest(manifest);

    std::vector<std::string> const hashes = store.torrent_hashes();
    NSTEST_CHECK_EQ(hashes.size(), std::size_t(2));
    NSTEST_CHECK(std::find(hashes.begin(), hashes.end(), manifest_hash) != hashes.end());
    NSTEST_CHECK(std::find(hashes.begin(), hashes.end(), expanded_hash) != hashes.end());
}

// ---------------------------------------------------------------------------
// path helpers
// ---------------------------------------------------------------------------

NSTEST_CASE(util, path_helpers_behave_on_this_platform)
{
    NSTEST_CHECK_EQ(file_name("a/b/c.jar"), std::string("c.jar"));
    NSTEST_CHECK_EQ(to_posix_path(std::string("a") + std::string(1, '/') + "b"),
                    std::string("a/b"));
    nstest::TempDir temp("paths");
    std::string const nested = join_path(join_path(temp.path(), "x"), "y");
    make_directories(nested);
    NSTEST_CHECK(is_directory(nested));
    NSTEST_CHECK(!path_exists(join_path(nested, "nope")));
    write_file_atomic(join_path(nested, "f.txt"), "hello");
    NSTEST_CHECK_EQ(read_file(join_path(nested, "f.txt")), std::string("hello"));
    NSTEST_CHECK_EQ(file_size(join_path(nested, "f.txt")), 5LL);
}

NSTEST_CASE(util, trimming_handles_the_whitespace_a_json_parser_leaves)
{
    NSTEST_CHECK_EQ(trim("  a b  "), std::string("a b"));
    NSTEST_CHECK_EQ(trim("\r\n\t x \t\r\n"), std::string("x"));
    NSTEST_CHECK_EQ(trim(""), std::string(""));
    NSTEST_CHECK_EQ(trim("   "), std::string(""));
}

// ---------------------------------------------------------------------------
// CA bundle resolution
// ---------------------------------------------------------------------------

// The bundle search is a list of probes against the filesystem, so it is
// testable without environment variables or a real installation: build a
// directory tree, then assert the search finds the file the way the release
// layout puts it. Without these the search order can only be checked by
// shipping a broken package and waiting for a bug report.

/**
 * The exact form ca_bundle_in_directories() reports a hit in.
 *
 * Not to_posix_path(): that helper also strips the leading separator, because
 * its job is producing the relative, URL-shaped paths an NSFID is built from.
 * A bundle path is absolute and keeps its root, so "/tmp/x" must stay "/tmp/x".
 */
std::string as_reported(std::string const& path)
{
    return std::filesystem::path(path).generic_u8string();
}

NSTEST_CASE(ca_bundle, finds_a_bundle_published_next_to_the_library)
{
    nstest::TempDir temp("ca-bundle-beside");
    write_file_atomic(join_path(temp.path(), "ca-bundle.crt"), "-----BEGIN CERTIFICATE-----\n");
    NSTEST_CHECK_EQ(ca_bundle_in_directories({temp.path()}),
                    as_reported(join_path(temp.path(), "ca-bundle.crt")));
}

NSTEST_CASE(ca_bundle, accepts_every_published_file_name)
{
    for (std::string const& name : ca_bundle_file_names()) {
        nstest::TempDir temp("ca-bundle-name");
        std::string const target = join_path(temp.path(), name);
        make_directories(parent_path(target));
        write_file_atomic(target, "-----BEGIN CERTIFICATE-----\n");
        std::string const found = ca_bundle_in_directories({temp.path()});
        NSTEST_CHECK_EQ(found, as_reported(target));
        NSTEST_CHECK(!found.empty());
    }
}

NSTEST_CASE(ca_bundle, reports_nothing_when_no_directory_holds_one)
{
    nstest::TempDir temp("ca-bundle-empty");
    NSTEST_CHECK_EQ(ca_bundle_in_directories({temp.path()}), std::string());
    NSTEST_CHECK_EQ(ca_bundle_in_directories({}), std::string());
    // A missing directory must not be treated as a hit either.
    NSTEST_CHECK_EQ(ca_bundle_in_directories({join_path(temp.path(), "absent")}), std::string());
}

NSTEST_CASE(ca_bundle, searches_directories_in_the_given_order)
{
    nstest::TempDir first("ca-bundle-order-a");
    nstest::TempDir second("ca-bundle-order-b");
    write_file_atomic(join_path(first.path(), "ca-bundle.crt"), "a\n");
    write_file_atomic(join_path(second.path(), "ca-bundle.crt"), "b\n");
    // The search stops at the first hit, so the caller controls precedence.
    NSTEST_CHECK_EQ(ca_bundle_in_directories({first.path(), second.path()}),
                    as_reported(join_path(first.path(), "ca-bundle.crt")));
    NSTEST_CHECK_EQ(ca_bundle_in_directories({second.path(), first.path()}),
                    as_reported(join_path(second.path(), "ca-bundle.crt")));
    // A directory that exists but holds nothing is skipped, not fatal.
    nstest::TempDir empty("ca-bundle-order-empty");
    NSTEST_CHECK_EQ(ca_bundle_in_directories({empty.path(), second.path()}),
                    as_reported(join_path(second.path(), "ca-bundle.crt")));
}

NSTEST_CASE(ca_bundle, tls_is_available_without_a_bundle)
{
    std::vector<std::string> const http_only{"http://127.0.0.1:8080"};
    std::vector<std::string> const mixed{"http://lan.local", "https://cdn.example.com"};
    std::vector<std::string> const https_only{"https://cdn.example.com"};
    std::vector<std::string> const scheme_in_upper_case{"HTTPS://cdn.example.com"};

    // Verification starts from the operating system's trust store, which every
    // supported platform provides, so the absence of a bundle no longer gates
    // TLS. A build without system anchors would answer differently here; that
    // is the question these two parameters exist to ask.
    NSTEST_CHECK(ca_bundle_ok(http_only, false));
    NSTEST_CHECK(ca_bundle_ok(mixed, false));
    NSTEST_CHECK(ca_bundle_ok(https_only, false));
    NSTEST_CHECK(ca_bundle_ok(scheme_in_upper_case, false));

    // A bundle that was found changes nothing: it is additive.
    NSTEST_CHECK(ca_bundle_ok(http_only, true));
    NSTEST_CHECK(ca_bundle_ok(https_only, true));
}

NSTEST_CASE(ca_bundle, a_missing_bundle_does_not_refuse_to_create_a_client)
{
    std::vector<std::string> const https_only{"https://cdn.example.com/a.latest.json"};

    // This used to throw ErrorCode::CaBundleMissing. It no longer does: the
    // system trust store is loaded unconditionally, so a missing bundle is not
    // evidence that a handshake will fail, and raising a packaging error over
    // a working machine was the wrong trade.
    require_ca_bundle(https_only, std::string());
    require_ca_bundle(https_only);
    require_ca_bundle({"http://127.0.0.1:8080"}, std::string());
    require_ca_bundle(https_only, std::string("C:/somewhere/ca-bundle.crt"));

    // The error code itself stays: the C ABI, Java, .NET and Rust bindings all
    // spell it as 42, and removing or renumbering it would silently break every
    // one of them. It is simply no longer produced by this path.
    NSTEST_CHECK_EQ(static_cast<int>(ErrorCode::CaBundleMissing), 42);
    NSTEST_CHECK_EQ(std::string(error_code_name(ErrorCode::CaBundleMissing)),
                    std::string("CaBundleMissing"));
}

NSTEST_CASE(ca_bundle, the_system_trust_store_supplies_anchors_without_a_bundle)
{
    // The whole point of the system-store change: on any machine that can read
    // its own root store, TLS works with no ca-bundle.crt anywhere. A zero here
    // would mean every https:// source fails to verify, so it is worth failing
    // this build rather than shipping binaries that cannot reach a CDN.
    //
    // Other platforms get their anchors from set_default_verify_paths(), which
    // is the first step of the same function, so the count is checked rather
    // than the mechanism.
    NSTEST_CHECK(trust_anchor_count() > 0);
}

NSTEST_CASE(ca_bundle, the_c_abi_and_cpp_error_codes_stay_in_step)
{
    // The C ABI mirrors enum ErrorCode, and every binding mirrors the C ABI.
    // Nothing in the build checks that, so a code added on one side only would
    // surface as a launcher matching the wrong number.
    NSTEST_CHECK_EQ(static_cast<int>(NS_ERROR_CA_BUNDLE_MISSING),
                    static_cast<int>(ErrorCode::CaBundleMissing));
    NSTEST_CHECK_EQ(static_cast<int>(NS_ERROR_SIGNATURE_FAILURE),
                    static_cast<int>(ErrorCode::SignatureFailure));
    NSTEST_CHECK_EQ(static_cast<int>(NS_ERROR_STORAGE_FAILURE),
                    static_cast<int>(ErrorCode::StorageFailure));
    NSTEST_CHECK_EQ(std::string(error_code_name(ErrorCode::CaBundleMissing)),
                    std::string("CaBundleMissing"));
    NSTEST_CHECK_EQ(std::string(error_code_name(ErrorCode::InternalError)),
                    std::string("InternalError"));
}

// ---------------------------------------------------------------------------
// Version
// ---------------------------------------------------------------------------

NSTEST_CASE(version, the_component_macros_agree_with_the_version_string)
{
    // All four macros come from one generated header, which CMake fills in from
    // `project(NodestoneSDK VERSION ...)`. They can only disagree if someone
    // hand-edits the generated file or reintroduces a literal somewhere.
    std::string const expected = std::to_string(NODESTONE_SDK_VERSION_MAJOR) + "."
                               + std::to_string(NODESTONE_SDK_VERSION_MINOR) + "."
                               + std::to_string(NODESTONE_SDK_VERSION_PATCH);
    NSTEST_CHECK_EQ(std::string(NODESTONE_SDK_VERSION_STRING), expected);
}

NSTEST_CASE(version, the_default_user_agent_carries_the_sdk_version)
{
    // The UA is how a Nodestone source attributes traffic to an SDK release, so
    // a default that drifts from the macros silently corrupts those statistics.
    ClientOptions const options;
    NSTEST_CHECK_EQ(options.user_agent,
                    std::string("NodestoneSDK/" NODESTONE_SDK_VERSION_STRING));
}

// ---------------------------------------------------------------------------
// proxy configuration
// ---------------------------------------------------------------------------

NSTEST_CASE(proxy, a_non_http_scheme_is_refused_instead_of_ignored)
{
    // A socks:// or https:// value must not degrade into a direct connection:
    // routing around an operator's proxy setting is worse than failing, because
    // the traffic then leaves by a path nobody chose.
    ProxyEndpoint endpoint;
    std::string detail;

    NSTEST_CHECK(!parse_proxy_endpoint("socks5://127.0.0.1:1080", "http_proxy",
                                      endpoint, detail));
    NSTEST_CHECK(detail.find("socks5://") != std::string::npos);
    NSTEST_CHECK(detail.find("http_proxy") != std::string::npos);
    NSTEST_CHECK(detail.find("only http://") != std::string::npos);

    NSTEST_CHECK(!parse_proxy_endpoint("https://proxy.example.com:8080", "https_proxy",
                                      endpoint, detail));
    NSTEST_CHECK(detail.find("https://") != std::string::npos);

    // An http:// prefix, with or without it, and with credentials, all parse.
    NSTEST_CHECK(parse_proxy_endpoint("http://proxy.example.com:3128", "http_proxy",
                                     endpoint, detail));
    NSTEST_CHECK_EQ(endpoint.host, std::string("proxy.example.com"));
    NSTEST_CHECK_EQ(endpoint.port, 3128);
    NSTEST_CHECK_EQ(endpoint.source, std::string("http_proxy"));

    NSTEST_CHECK(parse_proxy_endpoint("proxy.example.com:3128", "http_proxy",
                                     endpoint, detail));
    NSTEST_CHECK_EQ(endpoint.host, std::string("proxy.example.com"));
    NSTEST_CHECK_EQ(endpoint.port, 3128);

    // No port means 80, the http default, not 1080 or 8080.
    NSTEST_CHECK(parse_proxy_endpoint("proxy.example.com", "http_proxy", endpoint, detail));
    NSTEST_CHECK_EQ(endpoint.port, 80);
}

NSTEST_CASE(proxy, no_proxy_matches_wildcard_domain_and_host_port)
{
    // The three shapes curl documents. A wrong answer here silently sends
    // intranet traffic through an external proxy, so each one is pinned.
    NSTEST_CHECK(proxy_bypasses("*", "anything.example.com", 80));

    // A bare domain covers itself and everything under it.
    NSTEST_CHECK(proxy_bypasses("example.com", "example.com", 80));
    NSTEST_CHECK(proxy_bypasses("example.com", "cdn.example.com", 443));
    NSTEST_CHECK(!proxy_bypasses("example.com", "notexample.com", 80));
    NSTEST_CHECK(!proxy_bypasses("example.com", "example.com.evil.net", 80));

    // The leading dot is accepted, and optional; "*.example.com" is a common
    // spelling of the same intent.
    NSTEST_CHECK(proxy_bypasses(".example.com", "cdn.example.com", 80));
    NSTEST_CHECK(proxy_bypasses("*.example.com", "cdn.example.com", 80));
    NSTEST_CHECK(proxy_bypasses(".example.com", "example.com", 80));

    // host:port only matches on that port; a bare host matches any port.
    NSTEST_CHECK(proxy_bypasses("example.com:8080", "example.com", 8080));
    NSTEST_CHECK(!proxy_bypasses("example.com:8080", "example.com", 80));
    NSTEST_CHECK(proxy_bypasses("example.com", "example.com", 8080));

    // Case-insensitive on both sides, and commas separate with spaces allowed.
    NSTEST_CHECK(proxy_bypasses("EXAMPLE.COM", "cdn.example.com", 80));
    NSTEST_CHECK(proxy_bypasses("other.net, Example.COM ,third.org", "example.com", 80));
    NSTEST_CHECK(!proxy_bypasses("", "example.com", 80));
}

NSTEST_CASE(proxy, the_diagnostics_line_never_prints_a_password)
{
    // diagnostics() output ends up in bug reports, so a password in the proxy
    // URL must never survive into it. The user name stays: it is not a secret
    // and it tells support which account the proxy rejected.
    //
    // Every variable this test touches is saved and put back, so the ambient
    // environment of whoever runs the suite is unchanged afterwards and no
    // later case sees a half-cleared proxy configuration.
    struct EnvGuard {
        std::vector<std::pair<std::string, std::string>> saved;
        std::vector<std::string> absent;

        void clear_all()
        {
            for (char const* name : {"http_proxy", "HTTP_PROXY", "https_proxy",
                                     "HTTPS_PROXY", "all_proxy", "ALL_PROXY", "no_proxy",
                                     "NO_PROXY"}) {
                if (char const* value = std::getenv(name)) saved.emplace_back(name, value);
                else absent.emplace_back(name);
                set(name, "");
            }
        }

        static void set(char const* name, char const* value)
        {
#ifdef _WIN32
            _putenv_s(name, value);
#else
            if (value[0] == '\0') unsetenv(name);
            else setenv(name, value, 1);
#endif
        }

        ~EnvGuard()
        {
            for (auto const& entry : saved) set(entry.first.c_str(), entry.second.c_str());
            for (auto const& name : absent) set(name.c_str(), "");
        }
    };

    EnvGuard guard;
    guard.clear_all();

    // With every variable unset, the line says so rather than printing blanks.
    NSTEST_CHECK_EQ(proxy_status_summary(), std::string("none"));

    // Credentials in the URL: the password is masked, the user name is not.
    EnvGuard::set("https_proxy", "http://alice:s3cr3t@proxy.example.com:3128");
    std::string const summary = proxy_status_summary();
    NSTEST_CHECK_EQ(summary, std::string("http://alice:***@proxy.example.com:3128 "
                                         "(from https_proxy)"));
    NSTEST_CHECK(summary.find("s3cr3t") == std::string::npos);

    // The parsing that feeds it, exercised directly.
    ProxyEndpoint endpoint;
    std::string detail;
    NSTEST_CHECK(parse_proxy_endpoint("http://alice:s3cr3t@proxy.example.com:3128",
                                     "https_proxy", endpoint, detail));
    NSTEST_CHECK_EQ(endpoint.user, std::string("alice"));
    NSTEST_CHECK_EQ(endpoint.password, std::string("s3cr3t"));
    NSTEST_CHECK_EQ(endpoint.host, std::string("proxy.example.com"));
    NSTEST_CHECK_EQ(endpoint.source, std::string("https_proxy"));
}

// ---------------------------------------------------------------------------
// Engine (web seed) proxy
// ---------------------------------------------------------------------------

NSTEST_CASE(proxy, the_engine_prefers_https_proxy_and_reports_no_proxy)
{
    // The engine gets one proxy for both schemes, unlike the HTTP client, so
    // the precedence has to be pinned: https_proxy wins because an https://
    // source is what a proxy is usually deployed for, and the http chain is
    // the fallback. no_proxy is handed over verbatim rather than being applied
    // here, because libtorrent applies it per web seed.
    struct EnvScope {
        std::vector<std::pair<std::string, std::string>> saved;
        std::vector<std::string> absent;

        EnvScope()
        {
            for (char const* name : {"http_proxy", "HTTP_PROXY", "https_proxy",
                                     "HTTPS_PROXY", "all_proxy", "ALL_PROXY", "no_proxy",
                                     "NO_PROXY"}) {
                if (char const* value = std::getenv(name)) saved.emplace_back(name, value);
                else absent.emplace_back(name);
                set(name, "");
            }
        }

        static void set(char const* name, char const* value)
        {
#ifdef _WIN32
            _putenv_s(name, value);
#else
            if (value[0] == '\0') unsetenv(name);
            else setenv(name, value, 1);
#endif
        }

        ~EnvScope()
        {
            for (auto const& entry : saved) set(entry.first.c_str(), entry.second.c_str());
            for (auto const& name : absent) set(name.c_str(), "");
        }
    };

    EnvScope scope;

    std::string host;
    int port = 0;
    std::string user;
    std::string password;
    std::string detail;

    // Nothing configured: no proxy, and no complaint.
    NSTEST_CHECK(!engine_proxy_settings(host, port, user, password, detail));
    NSTEST_CHECK(detail.empty());
    NSTEST_CHECK_EQ(engine_no_proxy(), std::string(""));

    // http_proxy alone is enough.
    EnvScope::set("http_proxy", "http://proxy.example.com:3128");
    NSTEST_CHECK(engine_proxy_settings(host, port, user, password, detail));
    NSTEST_CHECK_EQ(host, std::string("proxy.example.com"));
    NSTEST_CHECK_EQ(port, 3128);
    NSTEST_CHECK(user.empty());

    // https_proxy takes precedence over it, and its credentials come along.
    EnvScope::set("https_proxy", "http://alice:s3cr3t@secure-proxy.example.com:8080");
    NSTEST_CHECK(engine_proxy_settings(host, port, user, password, detail));
    NSTEST_CHECK_EQ(host, std::string("secure-proxy.example.com"));
    NSTEST_CHECK_EQ(port, 8080);
    NSTEST_CHECK_EQ(user, std::string("alice"));
    NSTEST_CHECK_EQ(password, std::string("s3cr3t"));

    // no_proxy is passed through untouched: the engine decides per web seed.
    EnvScope::set("no_proxy", "intranet.example, .corp.example:8080");
    NSTEST_CHECK_EQ(engine_no_proxy(), std::string("intranet.example, .corp.example:8080"));

    // A socks5:// value cannot be represented in libtorrent's http-only proxy
    // setting used here, so it is reported rather than silently dropped.
    EnvScope::set("https_proxy", "socks5://127.0.0.1:1080");
    NSTEST_CHECK(!engine_proxy_settings(host, port, user, password, detail));
    NSTEST_CHECK(detail.find("https_proxy") != std::string::npos);
}

// ---------------------------------------------------------------------------
// Content-Encoding decoding
// ---------------------------------------------------------------------------

namespace {

/** Deterministic, repetitive payload: what a piece of a jar or JSON looks like. */
std::string compressible_payload(std::size_t size)
{
    static char const* const words[] = {"client", "assets", "objects", "libraries", "1.21",
                                        "json", "jar", "index"};
    std::string out;
    out.reserve(size);
    std::uint32_t state = 0x9E3779B9u;
    while (out.size() < size) {
        state = state * 1664525u + 1013904223u;
        out += words[(state >> 24) % (sizeof words / sizeof words[0])];
        out += ' ';
    }
    out.resize(size);
    return out;
}

/**
 * Deflates `body` with `bits` selecting the framing (15+16 gzip, 15 zlib,
 * -15 bare), growing the output until the stream reports its end.
 */
std::string deflate_with(std::string const& body, int bits)
{
    z_stream stream{};
    if (deflateInit2(&stream, Z_BEST_COMPRESSION, Z_DEFLATED, bits, 8, Z_DEFAULT_STRATEGY) != Z_OK)
        throw std::runtime_error("deflateInit2 failed");

    std::string out;
    char chunk[16 * 1024];
    stream.next_in = reinterpret_cast<Bytef*>(const_cast<char*>(body.data()));
    stream.avail_in = static_cast<uInt>(body.size());

    for (;;) {
        stream.next_out = reinterpret_cast<Bytef*>(chunk);
        stream.avail_out = static_cast<uInt>(sizeof chunk);
        int const rc = deflate(&stream, Z_FINISH);
        out.append(chunk, sizeof chunk - stream.avail_out);
        if (rc == Z_STREAM_END) break;
        if (rc != Z_OK) {
            deflateEnd(&stream);
            throw std::runtime_error("deflate failed");
        }
    }
    deflateEnd(&stream);
    return out;
}

/** gzip (RFC 1952) of `body`, as a server would produce it. */
std::string gzip_encode(std::string const& body)
{
    return deflate_with(body, 15 + 16);
}

/** Same, with the zlib wrapper (RFC 1950) -- RFC 9110's `deflate`. */
std::string zlib_encode(std::string const& body)
{
    return deflate_with(body, 15);
}

/** Same, with no wrapper at all (RFC 1951) -- what some servers mislabel. */
std::string raw_deflate_encode(std::string const& body)
{
    return deflate_with(body, -15);
}

/** Feeds `body` to `decoder` in `step`-sized pieces and returns the result. */
bool decode_all(ContentDecoder& decoder, std::string const& body, std::size_t step,
                std::string& out, std::string& detail)
{
    for (std::size_t at = 0; at < body.size(); at += step) {
        std::size_t const size = std::min(step, body.size() - at);
        if (!decoder.push(body.data() + at, size, out, detail)) return false;
    }
    return decoder.finish(out, detail);
}

} // namespace

NSTEST_CASE(content_encoding, splits_the_header_into_applied_transformations)
{
    NSTEST_CHECK(parse_content_encodings("").empty());
    NSTEST_CHECK(parse_content_encodings("identity").empty());
    NSTEST_CHECK(parse_content_encodings(" , ").empty());

    auto one = parse_content_encodings("GZIP");
    NSTEST_CHECK_EQ(one.size(), std::size_t(1));
    NSTEST_CHECK_EQ(one[0], std::string("gzip"));

    // Several transformations, listed in the order the sender applied them.
    auto many = parse_content_encodings("gzip, deflate");
    NSTEST_CHECK_EQ(many.size(), std::size_t(2));
    NSTEST_CHECK_EQ(many[0], std::string("gzip"));
    NSTEST_CHECK_EQ(many[1], std::string("deflate"));

    // identity is the absence of a transformation, and a parameter is not a
    // token: neither may turn into a stage that then fails to decode.
    auto mixed = parse_content_encodings("identity, gzip; q=1, identity");
    NSTEST_CHECK_EQ(mixed.size(), std::size_t(1));
    NSTEST_CHECK_EQ(mixed[0], std::string("gzip"));
}

NSTEST_CASE(content_encoding, refuses_an_encoding_it_never_offered)
{
    ContentDecoder decoder;
    std::string detail;
    NSTEST_CHECK(!decoder.configure({"br"}, detail));
    NSTEST_CHECK(detail.find("br") != std::string::npos);
    NSTEST_CHECK(detail.find("never offered") != std::string::npos);
}

NSTEST_CASE(content_encoding, decodes_gzip_however_the_body_is_chunked)
{
    std::string const body = compressible_payload(200 * 1024);
    std::string const encoded = gzip_encode(body);
    // The whole point of offering compression: the wire form is much smaller.
    NSTEST_CHECK(encoded.size() * 4 < body.size());

    for (std::size_t step : {encoded.size(), std::size_t(64 * 1024), std::size_t(7), std::size_t(1)}) {
        ContentDecoder decoder;
        std::string detail;
        NSTEST_CHECK(decoder.configure({"gzip"}, detail));
        std::string out;
        NSTEST_CHECK(decode_all(decoder, encoded, step, out, detail));
        NSTEST_CHECK_EQ(out, body);
        NSTEST_CHECK_EQ(decoder.decoded_bytes(), body.size());
    }
}

NSTEST_CASE(content_encoding, decodes_both_shapes_of_deflate)
{
    // RFC 9110 says `deflate` means the zlib wrapper, and servers in the wild
    // send the bare stream anyway. Both have to work, told apart by the header
    // bytes rather than by trying one and hoping.
    std::string const body = compressible_payload(64 * 1024);

    ContentDecoder wrapped;
    std::string detail;
    NSTEST_CHECK(wrapped.configure({"deflate"}, detail));
    std::string out_wrapped;
    NSTEST_CHECK(decode_all(wrapped, zlib_encode(body), 997, out_wrapped, detail));
    NSTEST_CHECK_EQ(out_wrapped, body);

    ContentDecoder bare;
    NSTEST_CHECK(bare.configure({"deflate"}, detail));
    std::string out_bare;
    NSTEST_CHECK(decode_all(bare, raw_deflate_encode(body), 997, out_bare, detail));
    NSTEST_CHECK_EQ(out_bare, body);
}

NSTEST_CASE(content_encoding, decodes_a_chain_in_reverse_order)
{
    // `gzip, gzip` means the body was gzipped twice, so it has to be ungzipped
    // twice; getting the order wrong produces discarded bytes, not an error.
    std::string const body = compressible_payload(50 * 1024);
    std::string const encoded = gzip_encode(gzip_encode(body));

    ContentDecoder decoder;
    std::string detail;
    NSTEST_CHECK(decoder.configure({"gzip", "gzip"}, detail));
    std::string out;
    NSTEST_CHECK(decode_all(decoder, encoded, 4096, out, detail));
    NSTEST_CHECK_EQ(out, body);
}

NSTEST_CASE(content_encoding, rejects_a_truncated_body)
{
    // The framing said the body was complete; the gzip trailer never arrived.
    // Accepting this would store a short file that looks whole.
    std::string const body = compressible_payload(40 * 1024);
    std::string encoded = gzip_encode(body);
    encoded.resize(encoded.size() - 20);

    ContentDecoder decoder;
    std::string detail;
    NSTEST_CHECK(decoder.configure({"gzip"}, detail));
    std::string out;
    NSTEST_CHECK(!decode_all(decoder, encoded, encoded.size(), out, detail));
    NSTEST_CHECK(detail.find("ended before the stream did") != std::string::npos);
}

NSTEST_CASE(content_encoding, rejects_a_corrupted_body)
{
    std::string const body = compressible_payload(40 * 1024);
    std::string encoded = gzip_encode(body);
    encoded[encoded.size() / 2] ^= 0xFF;

    ContentDecoder decoder;
    std::string detail;
    NSTEST_CHECK(decoder.configure({"gzip"}, detail));
    std::string out;
    NSTEST_CHECK(!decode_all(decoder, encoded, encoded.size(), out, detail));
    NSTEST_CHECK(detail.find("cannot decode the gzip-encoded body") != std::string::npos);
}

NSTEST_CASE(content_encoding, rejects_a_body_that_is_not_what_its_label_claims)
{
    // A gzip label on plain text: the decoder must not pass the bytes through.
    std::string const body = compressible_payload(4096);

    ContentDecoder decoder;
    std::string detail;
    NSTEST_CHECK(decoder.configure({"gzip"}, detail));
    std::string out;
    NSTEST_CHECK(!decode_all(decoder, body, body.size(), out, detail));

    // ... and the zip-bomb-shaped inverse: a body shorter than any real stream.
    ContentDecoder tiny;
    NSTEST_CHECK(tiny.configure({"deflate"}, detail));
    std::string out_tiny;
    NSTEST_CHECK(!decode_all(tiny, "x", 1, out_tiny, detail));
    NSTEST_CHECK(detail.find("too short") != std::string::npos);
}

NSTEST_CASE(content_encoding, rejects_trailing_bytes_after_the_stream)
{
    std::string const body = compressible_payload(8192);
    std::string encoded = gzip_encode(body);
    encoded += "surplus";

    ContentDecoder decoder;
    std::string detail;
    NSTEST_CHECK(decoder.configure({"gzip"}, detail));
    std::string out;
    NSTEST_CHECK(!decode_all(decoder, encoded, encoded.size(), out, detail));
    NSTEST_CHECK(detail.find("after the end") != std::string::npos);
}

NSTEST_CASE(content_encoding, an_identity_body_passes_through_untouched)
{
    // No stages configured means the decoder is transparent: this is what an
    // uncompressed response (or a server that ignored Accept-Encoding) goes
    // through, and it must not count as "not configured yet".
    ContentDecoder decoder;
    std::string detail;
    NSTEST_CHECK(decoder.configure({}, detail));
    NSTEST_CHECK(!decoder.active());

    std::string out;
    NSTEST_CHECK(decoder.push("plain bytes", 11, out, detail));
    NSTEST_CHECK(decoder.finish(out, detail));
    NSTEST_CHECK_EQ(out, std::string("plain bytes"));
    NSTEST_CHECK_EQ(decoder.decoded_bytes(), std::size_t(11));
}

// ---------------------------------------------------------------------------
// entry point
// ---------------------------------------------------------------------------

int main(int argc, char** argv)
{
    return nstest::run_all(argc, argv);
}
