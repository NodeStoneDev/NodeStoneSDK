/*
 * Nodestone Client SDK — unit tests for the pieces that do not need network.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 *
 * These cover the rules the protocol pins down exactly, because those are the
 * ones where a plausible-looking implementation can still be wrong in a way
 * that only shows up against a real source:
 *
 *   * NCP-URL normalization (it feeds the NSFID, so any difference produces
 *     hashes that never match the published `nsci.raw_kv`),
 *   * minisign verification including the trusted comment,
 *   * manifest strictness, and
 *   * the cache store's transactional behaviour.
 */

#include "test_framework.h"

#include "../src/internal.h"
#include "nodestone/c_api.h"

#include <openssl/evp.h>

#include <algorithm>
#include <cstdint>
#include <cstdlib>
#include <filesystem>
#include <limits>
#include <stdexcept>
#include <string>
#include <utility>
#include <vector>

// The tests encode their own fixtures, so they need the same library the decoder
// uses -- which also proves the zlib the SDK links against is the one tests see.
#include <zlib.h>

using namespace nodestone;
using namespace nodestone::detail;

// ---------------------------------------------------------------------------
// URL normalization (NCP v0.11 §3.4)
// ---------------------------------------------------------------------------
//
// The normalized string is Base64-encoded into the NSFID, so every byte here is
// part of a file's identity on the wire: a case difference does not produce a
// "similar" hash, it produces a lookup that misses.

NSTEST_CASE(url, lowercases_scheme_and_host)
{
    NSTEST_CHECK_EQ(normalize_url("HTTPS://Libraries.Minecraft.NET/foo/Bar.jar"),
                    std::string("https://libraries.minecraft.net/foo/Bar.jar"));
    // A trailing root dot names the same host, so it is not part of the id.
    NSTEST_CHECK_EQ(normalize_url("https://libraries.minecraft.net./foo"),
                    std::string("https://libraries.minecraft.net/foo"));
}

NSTEST_CASE(url, drops_only_a_default_port)
{
    NSTEST_CHECK_EQ(normalize_url("https://example.com:443/a"),
                    std::string("https://example.com/a"));
    NSTEST_CHECK_EQ(normalize_url("http://example.com:80/a"),
                    std::string("http://example.com/a"));
    // The default port of the *other* scheme is not a default here, so it is
    // kept: the HTTP layer already accepts such a URL, and an identifier that
    // refused it would disagree with the URL it names.
    NSTEST_CHECK_EQ(normalize_url("https://example.com:80/a"),
                    std::string("https://example.com:80/a"));
    NSTEST_CHECK_EQ(normalize_url("http://example.com:8080/a"),
                    std::string("http://example.com:8080/a"));
}

NSTEST_CASE(url, percent_decoding_is_canonical)
{
    // Decoding every segment and re-encoding it is what makes "%41" and "A"
    // the same identifier, and it is why uppercase hex is mandatory below.
    NSTEST_CHECK_EQ(normalize_url("https://example.com/%41%62%63"),
                    std::string("https://example.com/Abc"));
    NSTEST_CHECK_EQ(normalize_url("https://example.com/%7Euser"),
                    std::string("https://example.com/~user"));
    NSTEST_CHECK_EQ(normalize_url("https://example.com/a%20b"),
                    std::string("https://example.com/a%20b"));
    // "café": the raw UTF-8 bytes are percent-encoded with UPPERCASE hex, so a
    // lower-case spelling of the same URL collapses onto the same NSFID.
    NSTEST_CHECK_EQ(normalize_url("https://example.com/caf%c3%a9"),
                    std::string("https://example.com/caf%C3%A9"));
    NSTEST_CHECK_EQ(normalize_url("https://example.com/caf\xC3\xA9"),
                    std::string("https://example.com/caf%C3%A9"));
}

NSTEST_CASE(url, keeps_the_identifier_literals_literal)
{
    // NCP v0.11 keeps `! * ( )` literal on top of RFC 3986's unreserved set.
    // That is neither RFC 3986 §6.2.2 nor libtorrent's escape_path(), which is
    // why the SDK does not reuse either one for NSFIDs.
    NSTEST_CHECK_EQ(normalize_url("https://example.com/a!b*c(d)"),
                    std::string("https://example.com/a!b*c(d)"));
    NSTEST_CHECK_EQ(normalize_url("https://example.com/a%21b%2Ac%28d%29"),
                    std::string("https://example.com/a!b*c(d)"));
    // The rest of the sub-delimiter range stays encoded, with upper-case hex.
    NSTEST_CHECK_EQ(normalize_url("https://example.com/a+b"),
                    std::string("https://example.com/a%2Bb"));
    // A literal '%' has to arrive as %25; a bare one is malformed, not literal.
    NSTEST_CHECK_EQ(normalize_url("https://example.com/a%25b"),
                    std::string("https://example.com/a%25b"));
    // And the output is a fixed point: re-normalizing changes nothing.
    NSTEST_CHECK_EQ(normalize_url("https://example.com/a!b*c(d)"),
                    normalize_url(normalize_url("https://example.com/a!b*c(d)")));
}

NSTEST_CASE(url, empty_path_becomes_slash)
{
    NSTEST_CHECK_EQ(normalize_url("https://example.com"), std::string("https://example.com/"));
    NSTEST_CHECK_EQ(normalize_url("https://example.com/"), std::string("https://example.com/"));
}

NSTEST_CASE(url, normalizes_a_realistic_table)
{
    // Each row is (input, normalized form). The normalized form is what goes
    // into `url:<Base64(...)>`, so these are effectively golden NSFID payloads.
    struct Row {
        std::string input;
        std::string expected;
    };
    std::vector<Row> const table = {
        {"HTTPS://Libraries.Minecraft.NET/foo/Bar.jar",
         "https://libraries.minecraft.net/foo/Bar.jar"},
        {"https://example.com", "https://example.com/"},
        {"https://example.com/", "https://example.com/"},
        {"https://example.com:443/a", "https://example.com/a"},
        {"https://example.com:8443/a", "https://example.com:8443/a"},
        {"http://example.com:80/a", "http://example.com/a"},
        {"https://example.com./a", "https://example.com/a"},
        {"https://example.com/%41%62%63", "https://example.com/Abc"},
        {"https://example.com/%7Euser", "https://example.com/~user"},
        {"https://example.com/caf%c3%a9", "https://example.com/caf%C3%A9"},
        {"https://example.com/a!b*c(d)", "https://example.com/a!b*c(d)"},
        {"https://example.com/a%21b%2Ac%28d%29", "https://example.com/a!b*c(d)"},
        {"https://example.com/a+b", "https://example.com/a%2Bb"},
        {"https://example.com/a%20b", "https://example.com/a%20b"},
        {"https://example.com/a//b", "https://example.com/a//b"},
        {"https://example.com/a/", "https://example.com/a/"},
    };
    for (Row const& row : table) {
        std::string const actual = normalize_url(row.input);
        if (actual != row.expected)
            NSTEST_FAIL("normalize_url(\"" + row.input + "\") == \"" + actual
                        + "\", expected \"" + row.expected + "\"");
    }
}

NSTEST_CASE(url, normalization_is_idempotent)
{
    // The NSFID can be recomputed from either the original or an already
    // normalized URL; if those disagreed, a client and a publisher would
    // derive different identifiers for the same file.
    std::vector<std::string> const accepted = {
        "https://example.com",
        "https://example.com/",
        "HTTPS://Libraries.Minecraft.NET/com/mojang/logging/1.1.1/logging-1.1.1.jar",
        "https://example.com:443/a",
        "http://example.com:80/a",
        "https://example.com./a",
        "https://example.com/%41%62%63",
        "https://example.com/%7Euser",
        "https://example.com/caf%c3%a9",
        "https://example.com/caf\xC3\xA9",
        "https://example.com/a!b*c(d)",
        "https://example.com/a%21b%2Ac%28d%29",
        "https://example.com/a+b",
        "https://example.com/a%20b",
        "https://example.com/a//b",
        "https://example.com/a/",
    };
    for (std::string const& input : accepted) {
        std::string const once = normalize_url(input);
        std::string const twice = normalize_url(once);
        if (twice != once)
            NSTEST_FAIL("not idempotent: \"" + input + "\" -> \"" + once
                        + "\" -> \"" + twice + "\"");
    }
}

NSTEST_CASE(url, rejects_what_cannot_be_an_identifier)
{
    // Everything here has two spellings, or names something the file tree
    // cannot address, so accepting it would create identifiers that never match.
    NSTEST_CHECK_THROWS(normalize_url("https://example.com/a?x=1"),
                        Error, "Query String");
    NSTEST_CHECK_THROWS(normalize_url("https://example.com/a#frag"),
                        Error, "Fragment");
    NSTEST_CHECK_THROWS(normalize_url("https://user@example.com/a"),
                        Error, "userinfo");
    NSTEST_CHECK_THROWS(normalize_url("https://[::1]/a"),
                        Error, "IPv6");
    NSTEST_CHECK_THROWS(normalize_url("ftp://example.com/a"),
                        Error, "only http and https");
    NSTEST_CHECK_THROWS(normalize_url("com/mojang/x.jar"),
                        Error, "not an absolute");
    NSTEST_CHECK_THROWS(normalize_url("https://example.com/a%2Fb"),
                        Error, "path separator");
    NSTEST_CHECK_THROWS(normalize_url("https://example.com/a%5Cb"),
                        Error, "path separator");
    NSTEST_CHECK_THROWS(normalize_url("https://example.com/a/./b"),
                        Error, "dot segment");
    NSTEST_CHECK_THROWS(normalize_url("https://example.com/a/../b"),
                        Error, "dot segment");
    NSTEST_CHECK_THROWS(normalize_url("https://example.com/%2E%2E/b"),
                        Error, "dot segment");
    NSTEST_CHECK_THROWS(normalize_url("https://example.com/%ZZ"),
                        Error, "percent-encoding");
    NSTEST_CHECK_THROWS(normalize_url("https://example.com/a%2"),
                        Error, "percent-encoding");
    NSTEST_CHECK_THROWS(normalize_url("https://example.com/%00"),
                        Error, "percent-encoding");
    NSTEST_CHECK_THROWS(normalize_url("https://ex\xC3\xA4mple.com/a"),
                        Error, "A-label");
    NSTEST_CHECK_THROWS(normalize_url("https://example.com../a"),
                        Error, "trailing dot");
}

NSTEST_CASE(url, decode_and_encode_round_trip_awkward_segments)
{
    // The two halves of the identifier layer have to agree exactly, including
    // on bytes that are awkward in a URL, a shell and a file name at once.
    std::vector<std::string> const raw = {
        "logging-1.1.1.jar",
        "-_.~",
        "a b",
        "a+b",
        "a%b",
        "a!b*c(d)",
        "a/b",
        "a\\b",
        "a:b",
        "a?b",
        "a#b",
        "a\"b",
        "a<b>c|d",
        "caf\xC3\xA9",
        "\xE4\xB8\xAD",
    };
    for (std::string const& segment : raw) {
        std::string const encoded = encode_path_segment(segment);
        std::string decoded;
        NSTEST_CHECK(decode_path_segment(encoded, decoded));
        NSTEST_CHECK_EQ(decoded, segment);
        // Re-encoding the decoded bytes must return the same identifier form.
        NSTEST_CHECK_EQ(encode_path_segment(decoded), encoded);
    }

    std::string out = "stale";
    // A raw NUL cannot survive into an identifier, and neither can a truncated
    // or non-hex triplet.
    NSTEST_CHECK(!decode_path_segment(std::string("a\0b", 3), out));
    NSTEST_CHECK(out.empty());
    NSTEST_CHECK(!decode_path_segment("a%00b", out));
    NSTEST_CHECK(out.empty());
    NSTEST_CHECK(!decode_path_segment("a%2", out));
    NSTEST_CHECK(!decode_path_segment("a%ZZ", out));
}

NSTEST_CASE(url, is_portable_segment_flags_what_windows_cannot_store)
{
    // Identifier validity and filesystem safety are different questions: `a:b`
    // is a fine identifier that Windows cannot write, which is exactly why the
    // file tree stores decoded names and the writer sanitizes separately.
    NSTEST_CHECK(is_portable_segment("assets"));
    NSTEST_CHECK(is_portable_segment("logging-1.1.1.jar"));
    NSTEST_CHECK(is_portable_segment("caf\xC3\xA9"));

    NSTEST_CHECK(!is_portable_segment("con"));
    NSTEST_CHECK(!is_portable_segment("CON.txt"));
    NSTEST_CHECK(!is_portable_segment("Lpt9.log"));
    NSTEST_CHECK(!is_portable_segment("a:b"));
    NSTEST_CHECK(!is_portable_segment("a\\b"));
    NSTEST_CHECK(!is_portable_segment("a*b"));
    NSTEST_CHECK(!is_portable_segment("a?b"));
    NSTEST_CHECK(!is_portable_segment("a\"b"));
    NSTEST_CHECK(!is_portable_segment("trailing."));
    NSTEST_CHECK(!is_portable_segment("trailing "));
    // An empty element cannot be created on any filesystem.
    NSTEST_CHECK(!is_portable_segment(""));
}

NSTEST_CASE(url, make_portable_segment_rewrites_what_windows_cannot_store)
{
    // A direct_file URL's last segment is the provider's choice, so it cannot be
    // rejected the way an identifier can — it has to be made storable.
    NSTEST_CHECK_EQ(make_portable_segment("logging-1.1.1.jar"),
                    std::string("logging-1.1.1.jar"));
    NSTEST_CHECK_EQ(make_portable_segment("caf\xC3\xA9"), std::string("caf\xC3\xA9"));
    NSTEST_CHECK_EQ(make_portable_segment("a:b"), std::string("a_b"));
    NSTEST_CHECK_EQ(make_portable_segment("a\\b"), std::string("a_b"));
    NSTEST_CHECK_EQ(make_portable_segment("con"), std::string("_con"));
    NSTEST_CHECK_EQ(make_portable_segment("CON.txt"), std::string("_CON.txt"));
    NSTEST_CHECK_EQ(make_portable_segment("Lpt9.log"), std::string("_Lpt9.log"));
    NSTEST_CHECK_EQ(make_portable_segment("trailing."), std::string("trailing"));
    NSTEST_CHECK_EQ(make_portable_segment("trailing "), std::string("trailing"));
    // Nothing storable is left, and an empty file name cannot be created at all.
    NSTEST_CHECK_EQ(make_portable_segment(".."), std::string("download.bin"));
    NSTEST_CHECK_EQ(make_portable_segment(""), std::string("download.bin"));

    // Whatever comes out is by construction something the writer can store.
    NSTEST_CHECK(is_portable_segment(make_portable_segment("lpt9:a")));
    NSTEST_CHECK(is_portable_segment(make_portable_segment("a?b*c|d")));
}

NSTEST_CASE(util, torrent_file_paths_are_portable_and_case_unique)
{
    auto file = [](std::string rel_path, bool pad = false) {
        TorrentFileEntry entry;
        entry.rel_path = std::move(rel_path);
        entry.pad_file = pad;
        return entry;
    };

    validate_torrent_file_paths(
        "ok.torrent",
        {file("assets.minecraft.net/assets/a.jar"), file("pad", true)});

    auto rejected = [&](std::vector<TorrentFileEntry> files, std::string const& needle) {
        try {
            validate_torrent_file_paths("bad.torrent", files);
        }
        catch (Error const& error) {
            NSTEST_CHECK(error.code() == ErrorCode::TorrentInvalid);
            NSTEST_CHECK(std::string(error.what()).find(needle) != std::string::npos);
            return;
        }
        NSTEST_FAIL("expected TorrentInvalid mentioning \"" + needle + "\"");
    };

    rejected({file("assets.minecraft.net/CON.txt")}, "non-portable");
    rejected({file("assets.minecraft.net/a:b")}, "non-portable");
    rejected({file("assets.minecraft.net/../escape")}, "non-portable");
    rejected({file("assets.minecraft.net/trailing.")}, "non-portable");
    rejected({file("assets.minecraft.net/A.txt"), file("assets.minecraft.net/a.txt")},
             "A.txt");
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
    // `UrlParts::host` is the bare textual host. The HTTP layer still has to
    // fetch from an IPv6 literal; `normalize_url()` is what refuses to give it
    // an identifier.
    NSTEST_CHECK_EQ(six.host, std::string("::1"));
    NSTEST_CHECK_EQ(six.port, 8080);
}

NSTEST_CASE(url, url_directory_strips_the_last_element)
{
    // http.cpp resolves a relative redirect against this, so the two cases that
    // matter are "there is a path" and "there is not".
    NSTEST_CHECK_EQ(url_directory("https://example.com/a/b.jar"),
                    std::string("https://example.com/a"));
    NSTEST_CHECK_EQ(url_directory("https://example.com/a/b/"),
                    std::string("https://example.com/a/b"));
    NSTEST_CHECK_EQ(url_directory("https://example.com"),
                    std::string("https://example.com"));
    NSTEST_CHECK_EQ(url_directory("https://example.com/x?q=1"),
                    std::string("https://example.com"));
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
// minisign, NCP v0.11 rules
// ---------------------------------------------------------------------------
//
// `verify_minisign_v011()` is stricter than `verify_minisign()`: it pins the
// algorithm, requires the trusted comment *and* the signature over it, and
// checks the namespace. The interesting failures — a comment spliced onto a
// genuine signature — are only reachable with a real key pair, so these cases
// sign with a fixed seed rather than with a literal fixture blob.

namespace {

/** Ed25519 key material for the v0.11 signature cases. */
struct SigningKey {
    std::string secret;          /**< 32 raw bytes, the seed. */
    std::string public_key;      /**< 32 raw bytes. */
    std::string public_key_b64;  /**< `Ed || key id || key`, as `minisign.pub` carries it. */
};

/**
 * Derives the test key pair from a fixed seed.
 *
 * `seed` only distinguishes the cases that need two keys; any 32 bytes are a
 * valid Ed25519 secret, so no key generation (and no randomness) is needed.
 */
SigningKey make_signing_key(int seed = 1)
{
    SigningKey key;
    key.secret.assign(32, '\0');
    for (std::size_t i = 0; i < key.secret.size(); ++i)
        key.secret[i] = static_cast<char>((seed + static_cast<int>(i)) & 0xff);

    EVP_PKEY* pkey = EVP_PKEY_new_raw_private_key(
        EVP_PKEY_ED25519, nullptr,
        reinterpret_cast<unsigned char const*>(key.secret.data()), key.secret.size());
    if (pkey == nullptr) NSTEST_FAIL("cannot load the Ed25519 test key");

    key.public_key.assign(32, '\0');
    std::size_t public_size = key.public_key.size();
    bool const ok = EVP_PKEY_get_raw_public_key(
                        pkey, reinterpret_cast<unsigned char*>(&key.public_key[0]), &public_size)
                        == 1
                    && public_size == key.public_key.size();
    EVP_PKEY_free(pkey);
    if (!ok) NSTEST_FAIL("cannot derive the Ed25519 test public key");

    // The key id is only a lookup hint, so any 8 bytes do; the decoder checks
    // the shape, not the value.
    key.public_key_b64 =
        base64_encode(std::string("Ed", 2) + std::string(8, 'k') + key.public_key);
    return key;
}

/** Ed25519 over `message`. Returns the 64 raw signature bytes. */
std::string ed25519_sign(std::string_view message, std::string const& secret)
{
    std::string signature(64, '\0');
    std::size_t signature_size = signature.size();

    EVP_PKEY* key = EVP_PKEY_new_raw_private_key(
        EVP_PKEY_ED25519, nullptr,
        reinterpret_cast<unsigned char const*>(secret.data()), secret.size());
    EVP_MD_CTX* ctx = key != nullptr ? EVP_MD_CTX_new() : nullptr;
    bool const ok = ctx != nullptr
                    && EVP_DigestSignInit(ctx, nullptr, nullptr, nullptr, key) == 1
                    && EVP_DigestSign(ctx, reinterpret_cast<unsigned char*>(&signature[0]),
                                      &signature_size,
                                      reinterpret_cast<unsigned char const*>(message.data()),
                                      message.size())
                           == 1
                    && signature_size == signature.size();
    EVP_MD_CTX_free(ctx);
    EVP_PKEY_free(key);
    if (!ok) NSTEST_FAIL("Ed25519 signing failed");
    return signature;
}

/** BLAKE2b-512 of `bytes`, which is what an `ED` signature covers. */
std::string blake2b_digest(std::string_view bytes)
{
    std::string digest(64, '\0');
    unsigned int digest_size = 0;

    EVP_MD_CTX* ctx = EVP_MD_CTX_new();
    bool const ok = ctx != nullptr
                    && EVP_DigestInit_ex(ctx, EVP_blake2b512(), nullptr) == 1
                    && EVP_DigestUpdate(ctx, bytes.data(), bytes.size()) == 1
                    && EVP_DigestFinal_ex(ctx, reinterpret_cast<unsigned char*>(&digest[0]),
                                          &digest_size)
                           == 1
                    && digest_size == digest.size();
    EVP_MD_CTX_free(ctx);
    if (!ok) NSTEST_FAIL("BLAKE2b-512 failed");
    return digest;
}

/**
 * Builds a `MinisignSignature` over `message` the way minisign itself does.
 *
 * `legacy` selects the `Ed` algorithm (the signature covers the message bytes
 * instead of their prehash), which is the form v0.11 refuses by default.
 */
MinisignSignature sign_message(std::string const& message, SigningKey const& key,
                               std::string const& trusted_comment, bool legacy = false,
                               bool with_global = true)
{
    MinisignSignature signature;
    signature.algorithm = legacy ? "Ed" : "ED";
    signature.key_id = std::string(8, 'k');
    signature.trusted_comment = trusted_comment;
    signature.signature =
        ed25519_sign(legacy ? message : blake2b_digest(message), key.secret);
    if (with_global)
        signature.global_signature =
            ed25519_sign(signature.signature + signature.trusted_comment, key.secret);
    return signature;
}

} // namespace

NSTEST_CASE(minisign_v011, accepts_an_ed_signature_that_names_the_namespace)
{
    SigningKey const key = make_signing_key();
    std::string const message = R"({"filetype":"nscl/v0.11","namespace":"minecraft"})";
    MinisignSignature const signature =
        sign_message(message, key, "namespace minecraft, revision 7");

    // The fixture public key has to survive the real decoder, otherwise the
    // cases below would only prove that signing and verifying agree with each
    // other inside this file.
    std::string key_id;
    std::string decoded;
    NSTEST_CHECK(decode_minisign_public_key(key.public_key_b64, key_id, decoded));
    NSTEST_CHECK_EQ(decoded, key.public_key);

    std::string detail;
    NSTEST_CHECK(verify_minisign_v011(message, signature, key.public_key, false, "minecraft",
                                      &detail));
    NSTEST_CHECK(detail.empty());

    // The namespace is pinned only when the caller asks for one.
    NSTEST_CHECK(verify_minisign_v011(message, signature, key.public_key, false, "", &detail));
}

NSTEST_CASE(minisign_v011, rejects_a_legacy_ed_signature)
{
    SigningKey const key = make_signing_key();
    std::string const message = "{}";
    MinisignSignature const legacy = sign_message(message, key, "namespace minecraft", true);

    std::string detail;
    NSTEST_CHECK(
        !verify_minisign_v011(message, legacy, key.public_key, false, "minecraft", &detail));
    NSTEST_CHECK(detail.find("Ed") != std::string::npos);

    // The same signature is accepted once the caller opts into legacy mode,
    // which is what keeps a pre-v0.11 source working.
    detail.clear();
    NSTEST_CHECK(
        verify_minisign_v011(message, legacy, key.public_key, true, "minecraft", &detail));
    NSTEST_CHECK(detail.empty());
}

NSTEST_CASE(minisign_v011, rejects_a_signature_without_a_trusted_comment)
{
    SigningKey const key = make_signing_key();
    std::string const message = "{}";
    MinisignSignature const signature = sign_message(message, key, "", false, false);
    NSTEST_CHECK(signature.trusted_comment.empty());

    std::string detail;
    NSTEST_CHECK(
        !verify_minisign_v011(message, signature, key.public_key, false, "", &detail));
    NSTEST_CHECK(detail.find("trusted comment") != std::string::npos);
}

NSTEST_CASE(minisign_v011, rejects_a_global_signature_that_does_not_cover_the_comment)
{
    SigningKey const key = make_signing_key();
    std::string const message = "{}";

    // A genuine signature and a genuine comment signature, but over a different
    // comment: exactly the shape of a namespace spliced onto a valid file.
    MinisignSignature spliced = sign_message(message, key, "namespace minecraft");
    spliced.trusted_comment = "namespace not-minecraft";

    std::string detail;
    NSTEST_CHECK(
        !verify_minisign_v011(message, spliced, key.public_key, false, "", &detail));
    NSTEST_CHECK(detail.find("global signature") != std::string::npos);

    // A missing global signature is refused for the same reason: without it the
    // comment is not covered by anything.
    MinisignSignature const uncovered =
        sign_message(message, key, "namespace minecraft", false, false);
    detail.clear();
    NSTEST_CHECK(
        !verify_minisign_v011(message, uncovered, key.public_key, false, "", &detail));
    NSTEST_CHECK(detail.find("global signature") != std::string::npos);
}

NSTEST_CASE(minisign_v011, rejects_a_comment_that_names_another_namespace)
{
    SigningKey const key = make_signing_key();
    std::string const message = "{}";
    MinisignSignature const signature =
        sign_message(message, key, "namespace other-project, revision 2");

    std::string detail;
    NSTEST_CHECK(
        !verify_minisign_v011(message, signature, key.public_key, false, "minecraft", &detail));
    NSTEST_CHECK(detail.find("minecraft") != std::string::npos);

    // Unpinned, the same signature is fine, so the failure above is the
    // namespace check and not a broken fixture.
    detail.clear();
    NSTEST_CHECK(verify_minisign_v011(message, signature, key.public_key, false, "", &detail));
    NSTEST_CHECK(detail.empty());
}

NSTEST_CASE(minisign_v011, rejects_a_signature_from_another_key)
{
    SigningKey const key = make_signing_key(1);
    SigningKey const other = make_signing_key(77);
    std::string const message = "{}";
    MinisignSignature const signature = sign_message(message, key, "namespace minecraft");

    std::string detail;
    NSTEST_CHECK(
        !verify_minisign_v011(message, signature, other.public_key, false, "", &detail));
    NSTEST_CHECK(detail.find("does not verify") != std::string::npos);
}

// ---------------------------------------------------------------------------
// manifest
// ---------------------------------------------------------------------------

namespace {

/** The torrent the fixtures publish. */
std::string fixture_torrent_hash() { return std::string(64, 'a'); }

/** The whole-file digest of the entry-index document the fixtures point at. */
std::string fixture_index_hash() { return std::string(64, 'b'); }

/** An `integrated` delivery with an inline payload and no `type` member. */
std::string integrated_torrent_delivery()
{
    // NCP v0.11 dropped `delivery.integrated.type`: the container says what the
    // payload is, so the manifest cannot claim anything else.
    return R"({ "integrated": { "payload": "AAAA" } })";
}

/**
 * The v0.11 envelope around two container bodies.
 *
 * `nsci` is passed without its `sha256:` prefix, so a test can hand in a
 * malformed digest without also having to spell the prefix.
 */
std::string v011_manifest(std::string const& nsci, std::string const& torrents,
                          std::string const& direct_file)
{
    return R"({
  "filetype": "nscl/v0.11",
  "namespace": "minecraft",
  "revision": 7,
  "generatedBy": "nodestone-test",
  "generateDate": "2026-01-01T00:00:00Z",
  "nsci": "sha256:)" + nsci + R"(",
  "assets": {
    "torrents": )" + torrents + R"(,
    "direct_file": )" + direct_file + R"(
  }
})";
}

/** A structurally valid v0.11 manifest, which each test then perturbs. */
std::string sample_manifest()
{
    std::string const torrent = fixture_torrent_hash();
    std::string const index = fixture_index_hash();

    std::string const torrents = R"({
      ")" + torrent + R"(": { "delivery": )" + integrated_torrent_delivery() + R"( }
    })";
    // The entry-index document is published like any other raw file, which is
    // how a client can fetch it: `nsci` names it by digest.
    std::string const direct = R"({
      ")" + index + R"(": { "size": 3, "delivery": { "integrated": { "payload": "AAAA" } } }
    })";
    return v011_manifest(index, torrents, direct);
}

} // namespace

NSTEST_CASE(manifest, parses_a_well_formed_document)
{
    Manifest const manifest = parse_manifest(sample_manifest());
    NSTEST_CHECK_EQ(manifest.filetype, std::string("nscl/v0.11"));
    NSTEST_CHECK(manifest.v011);
    NSTEST_CHECK_EQ(manifest.namespace_id, std::string("minecraft"));
    NSTEST_CHECK_EQ(manifest.revision, 7LL);
    // The mapping lives in the entry-index document, so parsing the manifest
    // must not invent one.
    NSTEST_CHECK(manifest.raw_kv.empty());
    NSTEST_CHECK_EQ(manifest.nsci, "sha256:" + fixture_index_hash());

    NSTEST_CHECK_EQ(manifest.torrents.size(), std::size_t(1));
    Delivery const& torrent = manifest.torrents.begin()->second.delivery;
    NSTEST_CHECK_EQ(torrent.kind, Delivery::Kind::Integrated);
    NSTEST_CHECK_EQ(torrent.integrated_type, std::string("torrent"));
    NSTEST_CHECK_EQ(torrent.payload.size(), std::size_t(3));

    NSTEST_CHECK_EQ(manifest.direct_files.size(), std::size_t(1));
    DirectFileEntry const& direct = manifest.direct_files.begin()->second;
    NSTEST_CHECK_EQ(direct.sha256, fixture_index_hash());
    NSTEST_CHECK_EQ(direct.size, 3LL);
    // The same JSON payload means a .torrent in one container and a raw file in
    // the other; the container is the only thing that says which.
    NSTEST_CHECK_EQ(direct.delivery.integrated_type, std::string("raw_file"));
}

NSTEST_CASE(manifest, rejects_an_unknown_filetype_tag)
{
    // A v0.10 tag is not "close enough": the two revisions are structurally
    // different documents, and the diagnostic has to say what is accepted.
    std::string text = sample_manifest();
    std::string const from = "\"nscl/v0.11\"";
    text.replace(text.find(from), from.size(), "\"nscl/v0.10\"");
    NSTEST_CHECK_THROWS(parse_manifest(text), Error,
                        "expected 'nscl/v0.11' or the legacy 'nscl'");

    std::string older = sample_manifest();
    older.replace(older.find(from), from.size(), "\"nscl/v0.9\"");
    NSTEST_CHECK_THROWS(parse_manifest(older), Error,
                        "expected 'nscl/v0.11' or the legacy 'nscl'");
}

NSTEST_CASE(manifest, parses_a_legacy_document_with_inline_raw_kv)
{
    // Pre-v0.11 sources still exist, so the legacy shape keeps parsing: `nscl`
    // plus the mapping inline in `nsci.raw_kv`.
    std::string const hash = fixture_torrent_hash();
    std::string const text = R"({
  "filetype": "nscl",
  "namespace": "minecraft",
  "revision": 4,
  "generatedBy": "nodestone-test",
  "generateDate": "2026-01-01T00:00:00Z",
  "nsci": { "raw_kv": { "url:AAAA": ")" + hash + R"(" } },
  "assets": { "torrents": { ")" + hash + R"(": {
      "delivery": { "url": ["https://example.com/a.torrent"] } } } }
})";
    Manifest const manifest = parse_manifest(text);
    NSTEST_CHECK(!manifest.v011);
    NSTEST_CHECK_EQ(manifest.filetype, std::string("nscl"));
    NSTEST_CHECK(manifest.nsci.empty());
    NSTEST_CHECK_EQ(manifest.raw_kv.size(), std::size_t(1));
    NSTEST_CHECK_EQ(manifest.torrents.size(), std::size_t(1));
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
    // A legacy document publishes the mapping inline, so every entry has to
    // resolve to a payload the same document publishes.
    std::string const orphan(64, 'b');
    std::string const text = R"({
  "filetype": "nscl", "namespace": "minecraft", "revision": 1,
  "generatedBy": "x", "generateDate": "2026-01-01T00:00:00Z",
  "nsci": { "raw_kv": { "url:AAAA": ")" + orphan + R"(" } },
  "assets": { "torrents": {} }
})";
    NSTEST_CHECK_THROWS(parse_manifest(text), Error, "does not describe");
}

NSTEST_CASE(manifest, rejects_a_delivery_with_no_variant)
{
    std::string const hash(64, 'c');
    std::string const torrents = R"({ ")" + hash + R"(": { "delivery": {} } })";
    NSTEST_CHECK_THROWS(parse_manifest(v011_manifest(fixture_index_hash(), torrents, "{}")),
                        Error, "none of integrated");
}

NSTEST_CASE(manifest, rejects_an_integrated_delivery_combined_with_a_url)
{
    // A payload is either embedded or referenced, never both: the two forms
    // disagree about where the bytes come from.
    std::string const hash(64, 'c');
    std::string const torrents = R"({ ")" + hash + R"(": { "delivery": {
      "integrated": { "payload": "AAAA" },
      "url": ["https://example.com/a.torrent"] } } })";
    NSTEST_CHECK_THROWS(parse_manifest(v011_manifest(fixture_index_hash(), torrents, "{}")),
                        Error, "combines 'integrated' with 'url'");
}

NSTEST_CASE(manifest, rejects_an_integrated_payload_that_is_not_base64)
{
    std::string const hash(64, 'c');
    std::string const torrents = R"({ ")" + hash
        + R"(": { "delivery": { "integrated": { "payload": "not base64!" } } } })";
    NSTEST_CHECK_THROWS(parse_manifest(v011_manifest(fixture_index_hash(), torrents, "{}")),
                        Error, "not valid base64");
}

NSTEST_CASE(manifest, rejects_an_integrated_type_that_disagrees_with_its_container)
{
    // v0.11 removed the `type` member, but a half-migrated publisher may still
    // send one. It is tolerated only while it agrees with the container.
    std::string const hash(64, 'c');
    std::string const direct = R"({ ")" + hash + R"(": { "delivery": { "integrated": {
      "type": "torrent", "payload": "AAAA" } } } })";
    NSTEST_CHECK_THROWS(parse_manifest(v011_manifest(fixture_index_hash(), "{}", direct)),
                        Error, "assets.direct_file publishes 'raw_file' payloads");

    // The agreeing spelling is still accepted, so this is a cross-check and not
    // a ban on the field.
    std::string const agreeing = R"({ ")" + hash + R"(": { "delivery": { "integrated": {
      "type": "raw_file", "payload": "AAAA" } } } })";
    Manifest const manifest =
        parse_manifest(v011_manifest(fixture_index_hash(), "{}", agreeing));
    NSTEST_CHECK_EQ(manifest.direct_files.begin()->second.delivery.integrated_type,
                    std::string("raw_file"));
}

NSTEST_CASE(manifest, rejects_a_non_magnet_magnetic_delivery)
{
    std::string const hash(64, 'd');
    std::string const torrents =
        R"({ ")" + hash + R"(": { "delivery": { "magnetic": "http://x" } } })";
    NSTEST_CHECK_THROWS(parse_manifest(v011_manifest(fixture_index_hash(), torrents, "{}")),
                        Error, "magnet");
}

NSTEST_CASE(manifest, rejects_a_magnetic_delivery_in_direct_file)
{
    // A raw file has no swarm; the split containers are what make this
    // checkable at all, which is why v0.11 introduced them.
    std::string const hash(64, 'd');
    std::string const direct = R"({ ")" + hash + R"(": { "delivery": {
      "magnetic": "magnet:?xt=urn:btmh:1220aa" } } })";
    NSTEST_CHECK_THROWS(parse_manifest(v011_manifest(fixture_index_hash(), "{}", direct)),
                        Error, "not allowed in assets.direct_file");
}

NSTEST_CASE(manifest, rejects_a_missing_direct_file_container)
{
    // A missing container usually means a pre-v0.11 body under a v0.11
    // filetype, which would silently drop every direct file.
    std::string const text = R"({
  "filetype": "nscl/v0.11", "namespace": "minecraft", "revision": 1,
  "generatedBy": "x", "generateDate": "2026-01-01T00:00:00Z",
  "nsci": "sha256:)" + fixture_index_hash() + R"(",
  "assets": { "torrents": {} }
})";
    NSTEST_CHECK_THROWS(parse_manifest(text), Error, "assets.direct_file");
}

NSTEST_CASE(manifest, rejects_a_hash_published_in_both_containers)
{
    // One hash must mean one thing, otherwise "torrent or raw file?" has no
    // answer, so the manifest is refused rather than resolved by precedence.
    std::string const hash(64, 'f');
    std::string const torrents =
        R"({ ")" + hash + R"(": { "delivery": )" + integrated_torrent_delivery() + R"( } })";
    std::string const direct = R"({ ")" + hash
        + R"(": { "delivery": { "integrated": { "payload": "AAAA" } } } })";
    NSTEST_CHECK_THROWS(parse_manifest(v011_manifest(fixture_index_hash(), torrents, direct)),
                        Error, "published in both");
}

NSTEST_CASE(manifest, rejects_an_nsci_without_the_algorithm_prefix)
{
    std::string text = v011_manifest(fixture_index_hash(), "{}", "{}");
    std::string const from = "sha256:";
    text.replace(text.find(from), from.size(), "");
    NSTEST_CHECK_THROWS(parse_manifest(text), Error, "expected the prefix 'sha256:'");
}

NSTEST_CASE(manifest, rejects_an_nsci_digest_that_is_not_lowercase_hex)
{
    std::string const uppercase(64, 'B');
    NSTEST_CHECK_THROWS(parse_manifest(v011_manifest(uppercase, "{}", "{}")),
                        Error, "64 lowercase hex characters");

    // Wrong length is rejected for the same reason: only a bare 32 byte digest
    // names an entry the client can fetch and verify.
    std::string const truncated(10, 'b');
    NSTEST_CHECK_THROWS(parse_manifest(v011_manifest(truncated, "{}", "{}")),
                        Error, "64 lowercase hex characters");
}

NSTEST_CASE(manifest, prefers_url_over_magnetic_when_both_are_published)
{
    // A magnet link cannot carry `piece layers`, so a v2 torrent fetched from a
    // swarm cannot verify files larger than one 16 KiB block. `url` must win,
    // but the magnet stays populated for a caller that prefers the swarm.
    std::string const hash(64, 'e');
    std::string const torrents = R"({ ")" + hash + R"(": { "delivery": {
      "url": ["https://example.com/a.torrent"],
      "magnetic": "magnet:?xt=urn:btmh:1220aa" } } })";
    Manifest const manifest =
        parse_manifest(v011_manifest(fixture_index_hash(), torrents, "{}"));
    Delivery const& delivery = manifest.torrents.begin()->second.delivery;
    NSTEST_CHECK_EQ(delivery.kind, Delivery::Kind::Url);
    NSTEST_CHECK_EQ(delivery.urls.size(), std::size_t(1));
    NSTEST_CHECK_EQ(delivery.magnet, std::string("magnet:?xt=urn:btmh:1220aa"));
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
// entry-index documents (the document a v0.11 `nsci` names)
// ---------------------------------------------------------------------------

NSTEST_CASE(nsci, parses_an_entry_index_document)
{
    std::string const target(64, 'a');
    std::string const text = R"({ "raw_kv": { "url:AAAA": ")" + target + R"(" } })";
    NsciDocument const document = parse_nsci_document(text);
    NSTEST_CHECK_EQ(document.raw_kv.size(), std::size_t(1));
    NSTEST_CHECK_EQ(document.raw_kv.begin()->second, target);
    // The digest is filled in by the caller once it has hashed the bytes, so
    // the parser must never claim one.
    NSTEST_CHECK(document.sha256.empty());
    NSTEST_CHECK_EQ(document.revision, -1LL);
}

NSTEST_CASE(nsci, accepts_the_optional_filetype_and_revision_members)
{
    std::string const target(64, 'a');
    std::string const text = R"({
  "filetype": "nscl/v0.11",
  "revision": 9,
  "raw_kv": { "sha256:)" + target + R"(": ")" + target + R"(" }
})";
    NsciDocument const document = parse_nsci_document(text);
    NSTEST_CHECK_EQ(document.revision, 9LL);
    NSTEST_CHECK_EQ(document.raw_kv.size(), std::size_t(1));

    // A `filetype` that is not a string is a publisher bug, not a value to
    // coerce.
    std::string bad_type = text;
    std::string const from = "\"filetype\": \"nscl/v0.11\"";
    bad_type.replace(bad_type.find(from), from.size(), "\"filetype\": 11");
    NSTEST_CHECK_THROWS(parse_nsci_document(bad_type), Error, "'filetype' is not a string");
}

NSTEST_CASE(nsci, rejects_a_mapping_that_is_not_64_lowercase_hex)
{
    std::string const uppercase(64, 'A');
    std::string const text = R"({ "raw_kv": { "url:AAAA": ")" + uppercase + R"(" } })";
    NSTEST_CHECK_THROWS(parse_nsci_document(text), Error, "lowercase hex");

    // A short value would silently become an identifier nobody can resolve.
    NSTEST_CHECK_THROWS(parse_nsci_document(R"({ "raw_kv": { "url:AAAA": "abc" } })"),
                        Error, "lowercase hex");
}

NSTEST_CASE(nsci, rejects_a_document_without_a_mapping)
{
    NSTEST_CHECK_THROWS(parse_nsci_document("{}"), Error,
                        "missing the object field 'raw_kv'");
    NSTEST_CHECK_THROWS(parse_nsci_document(R"({ "raw_kv": [] })"), Error,
                        "raw_kv is not an object");
}

// ---------------------------------------------------------------------------
// store
//
// These fixtures only fill in the fields the code under test reads; the parser
// cases above are what prove a whole document is accepted.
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

NSTEST_CASE(store, opens_under_a_chinese_cache_dir)
{
    // The cache root reaches SQLite as UTF-8, and SQLite does its own
    // conversion, so a non-ASCII directory is a different path from the SDK's
    // own file writes: the schema has to land there and the .torrent area
    // under it has to be creatable.
    nstest::TempDir temp("store-unicode");
    // "缓存/游戏", spelled in bytes so the test does not depend on the
    // compiler's source encoding.
    std::string const root =
        join_path(temp.path(), "\xE7\xBC\x93\xE5\xAD\x98/\xE6\xB8\xB8\xE6\x88\x8F");
    Store store(root);

    NSTEST_CHECK_EQ(store.get_revision(), -1LL);
    store.set_revision(7);
    NSTEST_CHECK_EQ(store.get_revision(), 7LL);
    store.set_meta("namespace", "minecraft");
    auto const value = store.get_meta("namespace");
    NSTEST_CHECK(value.has_value());
    NSTEST_CHECK_EQ(*value, std::string("minecraft"));

    NSTEST_CHECK(is_directory(store.torrents_dir()));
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
        first.filetype = NODESTONE_NCP_FILETYPE;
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
    second.filetype = NODESTONE_NCP_FILETYPE;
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
        manifest.filetype = NODESTONE_NCP_FILETYPE;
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
        manifest.filetype = NODESTONE_NCP_FILETYPE;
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
    manifest.filetype = NODESTONE_NCP_FILETYPE;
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

    // `to_posix_path()` normalizes URL-derived identifiers, which are relative:
    // it strips the root. A save path must keep it, or libtorrent resolves the
    // caller's files against the process's working directory instead of the
    // game directory the launcher named.
    NSTEST_CHECK(std::filesystem::path(to_generic_path(nested)).is_absolute());
    NSTEST_CHECK_EQ(to_generic_path(nested), to_generic_path(to_generic_path(nested)));
    make_directories(nested);
    NSTEST_CHECK(is_directory(nested));
    NSTEST_CHECK(!is_regular_file(nested));
    NSTEST_CHECK(!path_exists(join_path(nested, "nope")));
    write_file_atomic(join_path(nested, "f.txt"), "hello");
    NSTEST_CHECK(is_regular_file(join_path(nested, "f.txt")));
    NSTEST_CHECK_EQ(read_file(join_path(nested, "f.txt")), std::string("hello"));
    NSTEST_CHECK_EQ(file_size(join_path(nested, "f.txt")), 5LL);
    sync_file(join_path(nested, "f.txt"));
    NSTEST_CHECK_EQ(list_directory(nested).size(), std::size_t(1));

    // A non-ASCII name is where the two conventions used to split: the
    // directory was created from the UTF-8 bytes, and the file written through
    // the narrow CRT under a name re-encoded to the ANSI code page, so it
    // appeared as mojibake next to the directory it belonged in.
    //
    // "测试/缓存" and "测试.txt", spelled in bytes so the test does not depend
    // on the compiler's source encoding (and stays valid once u8"" is char8_t).
    std::string const unicode_dir =
        join_path(nested, "\xE6\xB5\x8B\xE8\xAF\x95/\xE7\xBC\x93\xE5\xAD\x98");
    make_directories(unicode_dir);
    NSTEST_CHECK(is_directory(unicode_dir));

    std::string const unicode_name = "\xE6\xB5\x8B\xE8\xAF\x95.txt";
    std::string const unicode_file = join_path(unicode_dir, unicode_name);
    write_file_atomic(unicode_file, "unicode");
    NSTEST_CHECK_EQ(read_file(unicode_file), std::string("unicode"));
    NSTEST_CHECK_EQ(file_size(unicode_file), 7LL);

    // The bytes round-trip unchanged, so a caller that hands the same name back
    // reaches the same file instead of a look-alike.
    NSTEST_CHECK_EQ(file_name(unicode_file), unicode_name);

    // to_posix_path only rewrites separators, so the UTF-8 name survives it.
    std::string const unicode_posix = to_posix_path(unicode_file);
    NSTEST_CHECK(unicode_posix.find('\\') == std::string::npos);
    NSTEST_CHECK(unicode_posix.find(unicode_name) != std::string::npos);
}

// ---------------------------------------------------------------------------
// paths
// ---------------------------------------------------------------------------
//
// The API takes UTF-8 and the OS does not, so every path crosses a conversion
// and, on Windows, a prefix that lifts MAX_PATH. These pin the parts that are
// easy to get subtly wrong.

NSTEST_CASE(paths, native_makes_an_absolute_prefixed_path)
{
    std::string const relative = join_path("a", "b");
    std::string const resolved = to_utf8(native(to_path(relative)));
#if defined(_WIN32)
    // Without the prefix the OS stops at MAX_PATH; with it, separators must be
    // plain backslashes and no ".." may remain, because the prefix turns off
    // the normalization that would otherwise handle both.
    NSTEST_CHECK_EQ(resolved.rfind("\\\\?\\", 0), std::size_t(0));
    NSTEST_CHECK(resolved.find('/') == std::string::npos);
    NSTEST_CHECK(resolved.find("..") == std::string::npos);
    NSTEST_CHECK(resolved.size() > relative.size());

    // Applying it twice must not stack a second prefix.
    NSTEST_CHECK_EQ(to_utf8(native(to_path(resolved))), resolved);
#else
    // POSIX has no such prefix, so native() is the identity.
    NSTEST_CHECK_EQ(resolved, relative);
#endif

    // ".." is resolved before anything is prefixed, so a relative path with one
    // in it still names a real location. That resolution belongs to the prefix:
    // POSIX has nothing to lift, so native() hands the caller's own spelling
    // back untouched.
    std::string const dotted = join_path("a", join_path("..", "b"));
    std::string const normalized = to_utf8(native(to_path(dotted)));
#if defined(_WIN32)
    NSTEST_CHECK(normalized.find("..") == std::string::npos);
    NSTEST_CHECK_EQ(file_name(normalized), std::string("b"));
#else
    NSTEST_CHECK_EQ(normalized, dotted);
#endif
}

NSTEST_CASE(paths, native_handles_unc_and_device_paths)
{
#if defined(_WIN32)
    // A share path keeps its own form: \\?\UNC\ instead of \\?\C:\.
    NSTEST_CHECK_EQ(to_utf8(native(to_path("\\\\server\\share\\dir\\file.bin"))),
                    std::string("\\\\?\\UNC\\server\\share\\dir\\file.bin"));

    // A caller that builds paths with forward slashes means the same share.
    NSTEST_CHECK_EQ(to_utf8(native(to_path("//server/share/dir/file.bin"))),
                    std::string("\\\\?\\UNC\\server\\share\\dir\\file.bin"));

    // An already prefixed path comes back unchanged, prefix included.
    std::string const prefixed = "\\\\?\\C:\\already\\prefixed";
    NSTEST_CHECK_EQ(to_utf8(native(to_path(prefixed))), prefixed);

    // A device path is not a file path and must not gain a second prefix.
    NSTEST_CHECK_EQ(to_utf8(native(to_path("\\\\.\\NUL"))), std::string("\\\\.\\NUL"));

    // Forward slashes are converted here because the prefix disables Win32's
    // own conversion, and \\?\C:/a/b is not the same file as \\?\C:\a\b.
    std::string const swapped = to_utf8(native(to_path("C:/a/b")));
    NSTEST_CHECK_EQ(swapped.rfind("\\\\?\\C:\\a\\b", 0), std::size_t(0));
#else
    // Backslashes are ordinary characters in a POSIX file name.
    NSTEST_CHECK_EQ(to_utf8(native(to_path("\\\\server\\share"))),
                    std::string("\\\\server\\share"));
#endif
}

NSTEST_CASE(paths, rejects_non_utf8_input_with_an_error)
{
    // GBK bytes for "测试": what a Windows console program passes if it assumes
    // the API takes whatever the ANSI code page produces. Silently reinterpreting
    // them would create a file nobody can find again, so this has to fail loudly.
    std::string const gbk("\xB2\xE2\xCA\xD4");

    bool threw = false;
    try {
        to_path(gbk);
    } catch (Error const& error) {
        threw = true;
        NSTEST_CHECK_EQ(static_cast<int>(error.code()),
                        static_cast<int>(ErrorCode::InvalidArgument));
    }
    NSTEST_CHECK(threw);

    // The message names the problem, so a launcher can tell the user to send
    // UTF-8 instead of guessing at a storage failure.
    NSTEST_CHECK_THROWS(to_path(gbk), Error, "UTF-8");

    // A lone continuation byte and a truncated sequence are both rejected; a
    // decoder that only checks the lead byte would accept both.
    NSTEST_CHECK_THROWS(to_path(std::string("\x80")), Error, "UTF-8");
    NSTEST_CHECK_THROWS(to_path(std::string("\xE6\xB5")), Error, "UTF-8");
    // A surrogate half encoded as UTF-8 is not a code point and cannot name a
    // file either.
    NSTEST_CHECK_THROWS(to_path(std::string("\xED\xA0\x80")), Error, "UTF-8");
}

NSTEST_CASE(paths, round_trips_a_long_path)
{
#if defined(_WIN32)
    std::size_t const target_length = 300; // past MAX_PATH
#elif defined(__APPLE__)
    // macOS PATH_MAX is 1024: a path longer than that cannot be handed to
    // posix_stat/posix_open at all, so stay under the limit while still
    // covering a deeply nested path.
    std::size_t const target_length = 900;
#else
    std::size_t const target_length = 3000; // past PATH_MAX on most systems
#endif
    nstest::TempDir temp("long-path");
    std::string const deep = temp.deep(target_length);
    NSTEST_CHECK(deep.size() >= target_length);

    // Every one of these used to fail past the limit, and some of them failed
    // silently: fs::exists() reports false with ec == 0 for a path it cannot
    // even ask about, which the completeness check then read as "not done".
    make_directories(deep);
    NSTEST_CHECK(is_directory(deep));

    std::string const file = join_path(deep, "leaf.bin");
    write_file_atomic(file, "deep");
    NSTEST_CHECK_EQ(read_file(file), std::string("deep"));
    NSTEST_CHECK_EQ(file_size(file), 4LL);
    NSTEST_CHECK(path_exists(file));

    // list_directory reports the caller's spelling back, without the prefix the
    // iterator had to use internally.
    auto const entries = list_directory(deep);
    NSTEST_CHECK_EQ(entries.size(), std::size_t(1));
    NSTEST_CHECK_EQ(file_name(entries.front()), std::string("leaf.bin"));
    NSTEST_CHECK(entries.front().find("\\\\?\\") == std::string::npos);
}

NSTEST_CASE(paths, refuses_a_cache_dir_that_leaves_no_room_for_the_database)
{
#if defined(_WIN32)
    // The cache is one SQLite database at "<cache_dir>/.nodestone/cache/nsci.db",
    // and SQLite's Windows VFS stops at MAX_PATH. Refusing the root up front is
    // the only answer that does not surface later as a corrupt cache.
    nstest::TempDir temp("budget");
    std::string const long_dir = temp.deep(300);

    Provider provider;
    provider.namespace_id = "minecraft";
    provider.urls = {"https://compass.nodest.one"};
    provider.minisign_keys = {"RWQexample"};

    bool threw = false;
    try {
        Client::create(provider, long_dir, temp.sub("download"), ClientOptions());
    } catch (Error const& error) {
        threw = true;
        NSTEST_CHECK_EQ(static_cast<int>(error.code()),
                        static_cast<int>(ErrorCode::InvalidArgument));
        NSTEST_CHECK(std::string(error.what()).find("cache_dir") != std::string::npos);
    }
    NSTEST_CHECK(threw);

    // Nothing was created: the check runs before the cache root is made, so a
    // caller can retry with a shorter directory without cleaning up first.
    NSTEST_CHECK(!path_exists(join_path(long_dir, ".nodestone")));
#endif
}

NSTEST_CASE(util, trimming_handles_the_whitespace_a_json_parser_leaves)
{
    NSTEST_CHECK_EQ(trim("  a b  "), std::string("a b"));
    NSTEST_CHECK_EQ(trim("\r\n\t x \t\r\n"), std::string("x"));
    NSTEST_CHECK_EQ(trim(""), std::string(""));
    NSTEST_CHECK_EQ(trim("   "), std::string(""));
}

// ---------------------------------------------------------------------------
// error codes
// ---------------------------------------------------------------------------
//
// The C ABI has to spell every enum value the same way as the C++ enum, because
// the Java, .NET and Rust bindings mirror that numbering.

NSTEST_CASE(error_codes, the_c_abi_and_cpp_error_codes_stay_in_step)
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
    NSTEST_CHECK_EQ(static_cast<int>(NS_ERROR_DISK_FULL),
                    static_cast<int>(ErrorCode::DiskFull));
    NSTEST_CHECK_EQ(std::string(error_code_name(ErrorCode::DiskFull)),
                    std::string("DiskFull"));
    NSTEST_CHECK_EQ(std::string(error_code_name(ErrorCode::InternalError)),
                    std::string("InternalError"));
}

NSTEST_CASE(disk_space, rejects_impossible_space_requirements)
{
    nstest::TempDir temp("disk-space");
    bool small_ok = true;
    try
    {
        require_free_space(temp.path(), 1);
    }
    catch (...)
    {
        small_ok = false;
    }
    NSTEST_CHECK(small_ok);

    bool threw = false;
    try
    {
        require_free_space(temp.path(), std::numeric_limits<std::int64_t>::max());
    }
    catch (Error const& error)
    {
        threw = true;
        NSTEST_CHECK_EQ(static_cast<int>(error.code()),
                        static_cast<int>(ErrorCode::DiskFull));
    }
    NSTEST_CHECK(threw);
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

NSTEST_CASE(proxy, an_unknown_scheme_is_refused_instead_of_ignored)
{
    // A scheme this build cannot speak must not degrade into a direct
    // connection: routing around an operator's proxy setting is worse than
    // failing, because the traffic then leaves by a path nobody chose.
    ProxyEndpoint endpoint;
    std::string detail;

    NSTEST_CHECK(!parse_proxy_endpoint("socks4://127.0.0.1:1080", "http_proxy",
                                      endpoint, detail));
    NSTEST_CHECK(detail.find("socks4://") != std::string::npos);
    NSTEST_CHECK(detail.find("http_proxy") != std::string::npos);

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

NSTEST_CASE(proxy, socks5_and_socks5h_parse_with_the_port_and_dns_side)
{
    ProxyEndpoint endpoint;
    std::string detail;

    // socks5:// is the port every SOCKS5 deployment uses, and the name is
    // resolved locally: the proxy only ever sees an address.
    NSTEST_CHECK(parse_proxy_endpoint("socks5://proxy.example.com", "all_proxy",
                                      endpoint, detail));
    NSTEST_CHECK_EQ(endpoint.kind, ProxyKind::Socks5);
    NSTEST_CHECK_EQ(endpoint.port, 1080);
    NSTEST_CHECK_EQ(endpoint.host, std::string("proxy.example.com"));
    NSTEST_CHECK(!endpoint.remote_dns);

    // socks5h:// hands the name to the proxy instead, which is the difference
    // that matters on a machine whose own resolver cannot see the name.
    NSTEST_CHECK(parse_proxy_endpoint("socks5h://proxy.example.com:9050", "https_proxy",
                                      endpoint, detail));
    NSTEST_CHECK_EQ(endpoint.kind, ProxyKind::Socks5);
    NSTEST_CHECK_EQ(endpoint.port, 9050);
    NSTEST_CHECK(endpoint.remote_dns);

    // RFC 1929 credentials ride in the same userinfo field an http proxy uses.
    NSTEST_CHECK(parse_proxy_endpoint("socks5://alice:s3cr3t@127.0.0.1:1080", "all_proxy",
                                      endpoint, detail));
    NSTEST_CHECK_EQ(endpoint.user, std::string("alice"));
    NSTEST_CHECK_EQ(endpoint.password, std::string("s3cr3t"));

    // http stays the default kind, so an existing configuration is unaffected.
    NSTEST_CHECK(parse_proxy_endpoint("proxy.example.com:3128", "http_proxy", endpoint,
                                      detail));
    NSTEST_CHECK_EQ(endpoint.kind, ProxyKind::Http);
    NSTEST_CHECK(!endpoint.remote_dns);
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
                                     "NO_PROXY", "NODESTONE_SYSTEM_PROXY"}) {
                if (char const* value = std::getenv(name)) saved.emplace_back(name, value);
                else absent.emplace_back(name);
                set(name, "");
            }
            set("NODESTONE_SYSTEM_PROXY", "off");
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

NSTEST_CASE(proxy, windows_proxy_server_parses_global_and_per_scheme_values)
{
    std::string server;
    std::string detail;

    NSTEST_CHECK(parse_windows_proxy_server("proxy.example.com:8080", false, server, detail));
    NSTEST_CHECK_EQ(server, std::string("proxy.example.com:8080"));

    std::string const per_scheme =
        "http=127.0.0.1:8080; https=127.0.0.1:8443; ftp=127.0.0.1:2121";
    NSTEST_CHECK(parse_windows_proxy_server(per_scheme, false, server, detail));
    NSTEST_CHECK_EQ(server, std::string("127.0.0.1:8080"));
    NSTEST_CHECK(parse_windows_proxy_server(per_scheme, true, server, detail));
    NSTEST_CHECK_EQ(server, std::string("127.0.0.1:8443"));

    // A per-scheme value that names only https leaves http direct.
    NSTEST_CHECK(parse_windows_proxy_server("https=127.0.0.1:8443", false, server, detail));
    NSTEST_CHECK(server.empty());

    // socks= is not something the HTTP client can speak: fail instead of
    // silently connecting directly.
    NSTEST_CHECK(!parse_windows_proxy_server("socks=127.0.0.1:1080", false, server, detail));
    NSTEST_CHECK(detail.find("socks") != std::string::npos);

    // Mixing bare and scheme= entries is ambiguous (which scheme does the bare
    // value apply to?), so it is refused as well.
    NSTEST_CHECK(!parse_windows_proxy_server("127.0.0.1:8080;https=127.0.0.1:8443",
                                            false, server, detail));
    NSTEST_CHECK(!parse_windows_proxy_server("http=one:1;http=two:2", false, server, detail));
}

NSTEST_CASE(proxy, windows_proxy_overrides_follow_registry_rules)
{
    std::string const overrides =
        "localhost;*.example.com;192.168.*;10.0.0.1:8080;<local>";

    NSTEST_CHECK(windows_proxy_bypasses(overrides, "localhost", 443));
    NSTEST_CHECK(windows_proxy_bypasses(overrides, "api.example.com", 443));
    NSTEST_CHECK(windows_proxy_bypasses(overrides, "example.com", 443));
    NSTEST_CHECK(windows_proxy_bypasses(overrides, "192.168.1.5", 80));
    NSTEST_CHECK(windows_proxy_bypasses(overrides, "10.0.0.1", 8080));
    NSTEST_CHECK(!windows_proxy_bypasses(overrides, "10.0.0.1", 80));
    NSTEST_CHECK(windows_proxy_bypasses(overrides, "intranet", 80));  // <local>
    NSTEST_CHECK(!windows_proxy_bypasses(overrides, "notexample.com", 443));
    NSTEST_CHECK(!windows_proxy_bypasses("localhost;<local>", "intranet.example.com", 80));
    NSTEST_CHECK(windows_proxy_bypasses("localhost;<local>", "intranet", 80));
    NSTEST_CHECK(windows_proxy_bypasses("*", "anything.example", 443));
    NSTEST_CHECK(windows_proxy_bypasses("*.corp.example", "a.b.corp.example", 443));
    NSTEST_CHECK(!windows_proxy_bypasses("*.corp.example", "corp.example.evil", 443));

    // Only entries the libtorrent no_proxy matcher understands survive the
    // conversion; <local> and arbitrary wildcards are documented as not
    // representable there.
    NSTEST_CHECK_EQ(windows_proxy_no_proxy(overrides),
                    std::string("localhost, example.com, 10.0.0.1:8080"));
    NSTEST_CHECK_EQ(windows_proxy_no_proxy("<local>;*"), std::string("*"));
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
                                     "NO_PROXY", "NODESTONE_SYSTEM_PROXY"}) {
                if (char const* value = std::getenv(name)) saved.emplace_back(name, value);
                else absent.emplace_back(name);
                set(name, "");
            }
            set("NODESTONE_SYSTEM_PROXY", "off");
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

    std::string detail;

    auto engine = [&detail]() {
        EngineProxy out;
        bool const found = engine_proxy_settings(out, detail);
        return std::make_pair(found, out);
    };

    // Nothing configured: no proxy, and no complaint.
    NSTEST_CHECK(!engine().first);
    NSTEST_CHECK(detail.empty());
    NSTEST_CHECK_EQ(engine_no_proxy(), std::string(""));

    // http_proxy alone is enough.
    EnvScope::set("http_proxy", "http://proxy.example.com:3128");
    NSTEST_CHECK(engine().first);
    NSTEST_CHECK_EQ(engine().second.host, std::string("proxy.example.com"));
    NSTEST_CHECK_EQ(engine().second.port, 3128);
    NSTEST_CHECK(engine().second.user.empty());
    NSTEST_CHECK_EQ(engine().second.kind, ProxyKind::Http);

    // https_proxy takes precedence over it, and its credentials come along.
    EnvScope::set("https_proxy", "http://alice:s3cr3t@secure-proxy.example.com:8080");
    NSTEST_CHECK(engine().first);
    NSTEST_CHECK_EQ(engine().second.host, std::string("secure-proxy.example.com"));
    NSTEST_CHECK_EQ(engine().second.port, 8080);
    NSTEST_CHECK_EQ(engine().second.user, std::string("alice"));
    NSTEST_CHECK_EQ(engine().second.password, std::string("s3cr3t"));

    // no_proxy is passed through untouched: the engine decides per web seed.
    EnvScope::set("no_proxy", "intranet.example, .corp.example:8080");
    NSTEST_CHECK_EQ(engine_no_proxy(), std::string("intranet.example, .corp.example:8080"));

    // A SOCKS5 proxy reaches the engine with its kind and DNS side intact: the
    // SDK maps kind to libtorrent's socks5/socks5_pw and remote_dns to
    // proxy_hostnames, so a mismatched pair would send web-seed traffic around
    // the proxy the HTTP client is using.
    EnvScope::set("https_proxy", "socks5h://127.0.0.1:1080");
    NSTEST_CHECK(engine().first);
    NSTEST_CHECK_EQ(engine().second.kind, ProxyKind::Socks5);
    NSTEST_CHECK_EQ(engine().second.port, 1080);
    NSTEST_CHECK(engine().second.remote_dns);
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

NSTEST_CASE(tls_trust, the_anchor_report_says_which_sources_loaded)
{
    // On Windows the machine or user ROOT store must open. The old code opened
    // "ROOT" through the user profile with write access, which a restricted
    // process cannot do, and it swallowed the failure -- so this test exists to
    // keep "no anchors at all" from ever looking like success again.
    HttpClient client;
    TrustAnchorReport const report = client.trustAnchors();
#ifdef _WIN32
    NSTEST_CHECK(report.counts.machine_root_opened || report.counts.user_root_opened);
    NSTEST_CHECK(report.counts.machine_root + report.counts.user_root > 0);
#endif
}

// ---------------------------------------------------------------------------
// upload policy on metered links
// ---------------------------------------------------------------------------

NSTEST_CASE(upload_policy, an_unknown_link_keeps_the_configured_rate)
{
    // Unknown must fail open: a probe that cannot answer is not evidence of a
    // metered link, and silently refusing to seed because COM failed would be
    // worse than uploading.
    UploadLimits limits;
    limits.rate_limit = 1500;
    UploadPolicy policy;

    NSTEST_CHECK_EQ(effective_upload_rate(limits, false, NetworkCost::Unknown, policy),
                    std::int64_t(1500));
}

NSTEST_CASE(upload_policy, a_spent_daily_budget_wins_over_everything)
{
    // The upload budget contract predates the cost policy: when the day's
    // allowance is gone the session stays connected at 1 B/s until UTC
    // midnight, even on a link that would otherwise be allowed to seed.
    UploadLimits limits;
    limits.rate_limit = 1500;
    UploadPolicy policy;
    policy.upload_while_downloading = true;

    NSTEST_CHECK_EQ(effective_upload_rate(limits, true, NetworkCost::Metered, policy),
                    std::int64_t(1));
    NSTEST_CHECK_EQ(effective_upload_rate(limits, true, NetworkCost::Unmetered, policy),
                    std::int64_t(1));
}

NSTEST_CASE(upload_policy, a_metered_link_stops_uploading_for_downloads_when_asked)
{
    // "Do not upload while downloading" has to be a real stop. Throttling would
    // leave DHT and tracker traffic untouched and only break the handshake.
    UploadLimits limits;
    limits.rate_limit = 1500;
    UploadPolicy policy;
    policy.upload_while_downloading = false;

    NSTEST_CHECK_EQ(effective_upload_rate(limits, false, NetworkCost::Metered, policy),
                    std::int64_t(1));
}

NSTEST_CASE(upload_policy, a_metered_link_keeps_uploading_for_downloads_by_default)
{
    // An upload-free leecher gets choked by tit-for-tat and a magnet fallback
    // has nothing but peers to fetch from, so the default keeps this on.
    UploadLimits limits;
    limits.rate_limit = 1500;
    UploadPolicy policy;

    NSTEST_CHECK_EQ(effective_upload_rate(limits, false, NetworkCost::Metered, policy),
                    std::int64_t(1500));
}

NSTEST_CASE(upload_policy, an_unlimited_rate_stays_unlimited)
{
    UploadLimits limits;  // rate_limit = 0 means unlimited
    UploadPolicy policy;

    NSTEST_CHECK_EQ(effective_upload_rate(limits, false, NetworkCost::Metered, policy),
                    std::int64_t(0));
}

NSTEST_CASE(upload_policy, refusal_only_comes_from_a_metered_link)
{
    UploadPolicy policy;  // seed_on_metered = false
    NSTEST_CHECK(SeedGate::refusal(NetworkCost::Metered, policy) != nullptr);
    NSTEST_CHECK(SeedGate::refusal(NetworkCost::Unmetered, policy) == nullptr);
    NSTEST_CHECK(SeedGate::refusal(NetworkCost::Unknown, policy) == nullptr);

    policy.seed_on_metered = true;
    NSTEST_CHECK(SeedGate::refusal(NetworkCost::Metered, policy) == nullptr);
}

NSTEST_CASE(upload_policy, the_gate_remembers_only_what_it_paused)
{
    // Restoring must never resurrect a seed the launcher paused on purpose, so
    // the gate owns the record and forgets a torrent the moment the caller
    // touches it explicitly.
    SeedGate gate;
    NSTEST_CHECK(gate.paused().empty());

    NSTEST_CHECK_EQ(gate.remember({"aaa", "bbb"}), std::size_t(2));
    NSTEST_CHECK_EQ(gate.paused().size(), std::size_t(2));

    NSTEST_CHECK(gate.forget("aaa"));
    NSTEST_CHECK(!gate.forget("aaa"));
    NSTEST_CHECK_EQ(gate.paused().size(), std::size_t(1));

    gate.clear();
    NSTEST_CHECK(gate.paused().empty());
}

NSTEST_CASE(upload_policy, cost_names_are_stable)
{
    // Diagnostics print these, and the C ABI maps its enum onto the same
    // values, so the spelling is part of the observable surface.
    NSTEST_CHECK_EQ(std::string(network_cost_name(NetworkCost::Unknown)), std::string("unknown"));
    NSTEST_CHECK_EQ(std::string(network_cost_name(NetworkCost::Unmetered)), std::string("unmetered"));
    NSTEST_CHECK_EQ(std::string(network_cost_name(NetworkCost::Metered)), std::string("metered"));
}

NSTEST_CASE(upload_policy, a_static_source_walks_the_link_from_metered_to_not)
{
    // The seam the engine polls. Walking it proves a probe result change is what
    // drives the policy, not a decision taken once at start().
    StaticNetworkCostSource const_init(NetworkCost::Metered);
    NSTEST_CHECK(SeedGate::refusal(const_init.probe(), UploadPolicy{}) != nullptr);

    StaticNetworkCostSource source(NetworkCost::Metered);
    UploadPolicy policy;
    UploadLimits limits;
    limits.rate_limit = 700;

    NSTEST_CHECK_EQ(effective_upload_rate(limits, false, source.probe(), policy),
                    std::int64_t(700));

    source.set(NetworkCost::Unmetered);
    NSTEST_CHECK(SeedGate::refusal(source.probe(), policy) == nullptr);
}

// ---------------------------------------------------------------------------
// manifest freshness policy
// ---------------------------------------------------------------------------

NSTEST_CASE(manifest_policy, a_positive_ttl_keeps_a_fresh_manifest_authoritative)
{
    // 3600s TTL, fetched now: the cached copy is the answer, so no lookup pays
    // a network round trip for it.
    NSTEST_CHECK(!manifest_is_stale(3600, true, 1000, 1000));
    NSTEST_CHECK(!manifest_is_stale(3600, true, 1000, 4599));
    // One second past the TTL is stale: the boundary is symmetric, so a test
    // that waits exactly the TTL cannot pass by accident.
    NSTEST_CHECK(manifest_is_stale(3600, true, 1000, 4600));
}

NSTEST_CASE(manifest_policy, a_missing_manifest_is_always_stale)
{
    // Nothing is cached, however generous the TTL: the first lookup must fetch.
    NSTEST_CHECK(manifest_is_stale(3600, false, 0, 1000));
    NSTEST_CHECK(manifest_is_stale(3600, false, 1000, 1000));
    // A negative TTL is checked before the manifest is: it is an explicit
    // opt-out, so the SDK never refreshes on its own, not even to obtain a
    // first manifest. Such a client answers only from a manifest it was given.
    NSTEST_CHECK(!manifest_is_stale(-1, false, 0, 1000));
}

NSTEST_CASE(manifest_policy, a_zero_ttl_makes_every_manifest_stale)
{
    // TTL 0 is "verify every time": the caller asked for it explicitly, so even
    // a manifest fetched this very second is refreshed by the next lookup.
    NSTEST_CHECK(manifest_is_stale(0, true, 1000, 1000));
    NSTEST_CHECK(manifest_is_stale(0, true, 1000, 1001));
}

NSTEST_CASE(manifest_policy, a_negative_ttl_disables_implicit_refreshes)
{
    // TTL < 0 is the opt-out: only refreshManifest() (or the one-shot retry for
    // an expired direct URL) reaches the network.
    NSTEST_CHECK(!manifest_is_stale(-1, true, 1000, 1000));
    NSTEST_CHECK(!manifest_is_stale(-1, true, 1000, 1'000'000));
}

NSTEST_CASE(manifest_policy, an_undated_manifest_cannot_be_trusted)
{
    // A manifest restored from a cache that lost its timestamp would otherwise
    // be trusted forever, which is the worst possible answer.
    NSTEST_CHECK(manifest_is_stale(3600, true, 0, 5000));
    NSTEST_CHECK(manifest_is_stale(3600, true, -1, 5000));
}

NSTEST_CASE(manifest_policy, a_retry_delay_follows_the_ttl_between_floor_and_ceiling)
{
    // A fast-changing namespace retries quickly, but never faster than the
    // floor: retrying a dead source every second would time out every lookup.
    NSTEST_CHECK_EQ(manifest_retry_delay(10), kManifestRetryFloorSeconds);
    // A TTL inside the window is used as is, so a five-minute namespace is not
    // pinned to the floor either.
    NSTEST_CHECK_EQ(manifest_retry_delay(300), std::int64_t(300));
    // A TTL above the ceiling follows it no further, or one dead source would
    // stay untried for hours.
    NSTEST_CHECK_EQ(manifest_retry_delay(3600), kManifestRetryCeilingSeconds);
    // A TTL measured in hours must not keep a source that came back silent
    // until the client restarts.
    NSTEST_CHECK_EQ(manifest_retry_delay(86400), kManifestRetryCeilingSeconds);
    // 0 and negative are "always stale" and "never refresh"; both get the
    // floor, because the delay only matters after a failed attempt.
    NSTEST_CHECK_EQ(manifest_retry_delay(0), kManifestRetryFloorSeconds);
    NSTEST_CHECK_EQ(manifest_retry_delay(-1), kManifestRetryFloorSeconds);
    // The floor is smaller than the ceiling, or the two clamps would fight.
    NSTEST_CHECK(kManifestRetryFloorSeconds < kManifestRetryCeilingSeconds);
}

// ---------------------------------------------------------------------------
// seed plan
// ---------------------------------------------------------------------------
//
// `build_seed_plan()` is the single place that decides where a downloaded
// torrent's payload is supposed to be. A wrong answer is invisible at runtime --
// the seeder just reports 0% -- so the layout derived from the download
// directory is pinned here, together with the two ways a file can be unusable.

namespace {

TorrentFileEntry downloaded_entry(int index, std::string const& rel_path, std::int64_t size)
{
    TorrentFileEntry entry;
    entry.file_index = index;
    entry.rel_path = rel_path;
    // libtorrent reports the path with the torrent's own name in front; the
    // plan has to drop exactly that when it builds the download location.
    entry.local_path = "nodestone-seed-fixture/" + rel_path;
    entry.size = size;
    return entry;
}

TorrentInspection inspection_of(std::string const& name, std::vector<TorrentFileEntry> files)
{
    TorrentInspection inspection;
    inspection.torrenthash = std::string(64, 'a');
    inspection.name = name;
    for (auto const& file : files) inspection.total_size += file.size;
    inspection.files = std::move(files);
    return inspection;
}

std::string absolute_of(std::string const& path)
{
    return std::filesystem::absolute(std::filesystem::path(path)).string();
}

} // namespace

NSTEST_CASE(seed_plan, multi_file_layout_matches_the_download_directory)
{
    nstest::TempDir temp("seed-plan");
    std::string const download_dir = temp.sub("downloads");
    std::string const alpha_rel = join_path("libraries.minecraft.net", join_path("fixture", "alpha.txt"));
    std::string const beta_rel = join_path("piston-meta.mojang.com", join_path("fixture", "beta.txt"));
    std::string const alpha_body = "alpha payload";
    std::string const beta_body = "beta payload";
    make_directories(join_path(download_dir, "libraries.minecraft.net/fixture"));
    make_directories(join_path(download_dir, "piston-meta.mojang.com/fixture"));
    write_file_atomic(join_path(download_dir, alpha_rel), alpha_body);
    write_file_atomic(join_path(download_dir, beta_rel), beta_body);

    TorrentInspection inspection = inspection_of(
        "nodestone-seed-fixture",
        {downloaded_entry(0, alpha_rel, std::int64_t(alpha_body.size())),
         downloaded_entry(1, beta_rel, std::int64_t(beta_body.size()))});
    // Padding files carry no payload and must not show up in the plan.
    TorrentFileEntry pad;
    pad.file_index = 2;
    pad.pad_file = true;
    pad.size = 7;
    inspection.files.push_back(pad);

    SeedPlan const plan = build_seed_plan(inspection, download_dir);

    NSTEST_CHECK(plan.complete());
    NSTEST_CHECK(plan.missing.empty());
    NSTEST_CHECK(plan.size_mismatch.empty());
    NSTEST_CHECK_EQ(plan.name, std::string("nodestone-seed-fixture"));
    // The payload sits directly under the download directory: that is what
    // makes `content_path == download_dir` self-consistent, and what a launcher
    // gets wrong when it hands over a directory named after the torrent.
    NSTEST_CHECK_EQ(plan.content_path, absolute_of(download_dir));
    NSTEST_CHECK_EQ(plan.files.size(), std::size_t(2));
    NSTEST_CHECK_EQ(plan.files[0].rel_path, alpha_rel);
    NSTEST_CHECK_EQ(plan.files[0].expected_path, absolute_of(join_path(download_dir, alpha_rel)));
    NSTEST_CHECK_EQ(plan.files[0].actual_size, std::int64_t(alpha_body.size()));
    NSTEST_CHECK(plan.files[0].present);
    NSTEST_CHECK_EQ(plan.files[1].file_index, 1);
    NSTEST_CHECK_EQ(plan.files[1].expected_path, absolute_of(join_path(download_dir, beta_rel)));
    NSTEST_CHECK(plan.files[1].present);
}

NSTEST_CASE(seed_plan, a_missing_file_is_reported_by_its_index)
{
    nstest::TempDir temp("seed-plan-missing");
    std::string const download_dir = temp.sub("downloads");
    std::string const alpha_rel = join_path("libraries.minecraft.net", join_path("fixture", "alpha.txt"));
    std::string const beta_rel = join_path("piston-meta.mojang.com", join_path("fixture", "beta.txt"));
    std::string const alpha_body = "alpha payload";
    std::string const beta_body = "beta payload";
    make_directories(join_path(download_dir, "libraries.minecraft.net/fixture"));
    write_file_atomic(join_path(download_dir, alpha_rel), alpha_body);
    // beta.txt is never written: a launcher that got only part of a download
    // has to see which file is missing, not merely that seeding is incomplete.

    SeedPlan const plan = build_seed_plan(
        inspection_of("nodestone-seed-fixture",
                      {downloaded_entry(0, alpha_rel, std::int64_t(alpha_body.size())),
                       downloaded_entry(1, beta_rel, std::int64_t(beta_body.size()))}),
        download_dir);

    NSTEST_CHECK(!plan.complete());
    NSTEST_CHECK_EQ(plan.missing.size(), std::size_t(1));
    NSTEST_CHECK_EQ(plan.missing[0], 1);
    NSTEST_CHECK(plan.size_mismatch.empty());
    NSTEST_CHECK_EQ(plan.files[1].actual_size, std::int64_t(-1));
    NSTEST_CHECK(!plan.files[1].present);
    NSTEST_CHECK(plan.files[0].present);
}

NSTEST_CASE(seed_plan, a_wrong_size_file_is_not_confused_with_a_missing_one)
{
    nstest::TempDir temp("seed-plan-size");
    std::string const download_dir = temp.sub("downloads");
    std::string const alpha_rel = join_path("libraries.minecraft.net", join_path("fixture", "alpha.txt"));
    std::string const beta_rel = join_path("piston-meta.mojang.com", join_path("fixture", "beta.txt"));
    std::string const beta_body = "beta payload";
    make_directories(join_path(download_dir, "libraries.minecraft.net/fixture"));
    make_directories(join_path(download_dir, "piston-meta.mojang.com/fixture"));
    // A truncated file, not an absent one: the two failures need different
    // launcher behaviour (re-download vs delete-and-retry), so they are kept
    // in separate lists.
    write_file_atomic(join_path(download_dir, alpha_rel), std::string("alpha"));
    write_file_atomic(join_path(download_dir, beta_rel), beta_body);

    SeedPlan const plan = build_seed_plan(
        inspection_of("nodestone-seed-fixture",
                      {downloaded_entry(0, alpha_rel, std::int64_t(13)),
                       downloaded_entry(1, beta_rel, std::int64_t(beta_body.size()))}),
        download_dir);

    NSTEST_CHECK(!plan.complete());
    NSTEST_CHECK(plan.missing.empty());
    NSTEST_CHECK_EQ(plan.size_mismatch.size(), std::size_t(1));
    NSTEST_CHECK_EQ(plan.size_mismatch[0], 0);
    NSTEST_CHECK_EQ(plan.files[0].actual_size, std::int64_t(5));
    NSTEST_CHECK(!plan.files[0].present);
    NSTEST_CHECK(plan.files[1].present);
}

NSTEST_CASE(seed_plan, a_single_file_torrent_seeds_from_the_file_itself)
{
    nstest::TempDir temp("seed-plan-single");
    std::string const download_dir = temp.sub("downloads");
    std::string const name = "nodestone-single.iso";
    std::string const body = "single file payload";
    make_directories(download_dir);
    write_file_atomic(join_path(download_dir, name), body);

    TorrentFileEntry entry;
    entry.file_index = 0;
    entry.rel_path.clear(); // a single-file torrent has no path below the root
    entry.local_path = name;
    entry.size = std::int64_t(body.size());

    SeedPlan const plan = build_seed_plan(inspection_of(name, {entry}), download_dir);

    NSTEST_CHECK(plan.complete());
    NSTEST_CHECK_EQ(plan.files.size(), std::size_t(1));
    NSTEST_CHECK(plan.files[0].rel_path.empty());
    // seedTorrent() wants the payload file for a single-file torrent, not the
    // directory holding it: the two content paths are not interchangeable here.
    NSTEST_CHECK_EQ(plan.content_path, absolute_of(join_path(download_dir, name)));
    NSTEST_CHECK_EQ(plan.files[0].expected_path, plan.content_path);
}

// ---------------------------------------------------------------------------
// Minecraft version metadata
// ---------------------------------------------------------------------------
//
// `parse_version_document()` is what decides which files an installed version
// contains, and that list is the yardstick the extra MOJANG/BMCLAPI check
// measures a download against. A wrong `rules` decision therefore does not fail
// loudly: it silently verifies the wrong set of files, or none at all. These
// tests pin the parts a document actually varies.

namespace {

/** A version document shaped like the one a launcher writes, minus the noise. */
std::string version_document(std::string const& libraries = "[]")
{
    return std::string(R"({
        "id": "1.21.4",
        "downloads": {
            "client": {
                "url": "https://piston-data.mojang.com/v1/objects/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/client.jar",
                "sha1": "0123456789abcdef0123456789abcdef01234567",
                "size": 1024
            },
            "assetIndex": {
                "id": "17",
                "url": "https://piston-meta.mojang.com/v1/packages/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/17.json",
                "sha1": "89abcdef0123456789abcdef0123456789abcdef",
                "size": 512
            }
        },
        "libraries": )") + libraries + R"(
    })";
}

/**
 * One library entry whose Maven path is `name`, optionally guarded by a
 * single platform rule.
 *
 * Real documents spell the path out in `downloads.artifact.path`; using the
 * coordinates as the path keeps the fixture readable and is what the parser
 * falls back to when a document carries no `downloads` at all.
 */
std::string library_entry(std::string const& name, std::string const& rule)
{
    std::string entry = R"({"name":")" + name + R"(",)";
    if (!rule.empty()) entry += R"("rules":[)" + rule + R"(],)";
    entry += R"("downloads":{"artifact":{"path":")" + name + R"(.jar",)"
             R"("url":"https://libraries.minecraft.net/)" + name + R"(.jar",)"
             R"("sha1":"3333333333333333333333333333333333333333","size":10}}})";
    return entry;
}

} // namespace

NSTEST_CASE(metadata, names_the_client_jar_and_the_asset_index)
{
    VersionMetadata const metadata = parse_version_document(version_document());
    NSTEST_CHECK_EQ(metadata.id, std::string("1.21.4"));
    NSTEST_CHECK_EQ(metadata.files.size(), std::size_t(2));

    NSTEST_CHECK_EQ(metadata.files[0].kind, std::string("client"));
    NSTEST_CHECK_EQ(metadata.files[0].path, std::string("versions/1.21.4/1.21.4.jar"));
    NSTEST_CHECK_EQ(metadata.files[0].size, std::int64_t(1024));
    NSTEST_CHECK_EQ(metadata.files[0].sha1,
                    std::string("0123456789abcdef0123456789abcdef01234567"));

    // The index lives under its own id ("17"), not under the version id, and the
    // document is what names it: this is the file `seedVersion` looks for before
    // it can know about a single asset.
    NSTEST_CHECK_EQ(metadata.files[1].kind, std::string("asset_index"));
    NSTEST_CHECK_EQ(metadata.files[1].path, std::string("assets/indexes/17.json"));
    NSTEST_CHECK_EQ(metadata.asset_index_url, metadata.files[1].url);
}

NSTEST_CASE(metadata, records_a_sha256_when_the_document_publishes_one)
{
    // Vanilla's and BMCLAPI's documents carry SHA-1 only. A mirror that also
    // publishes SHA-256 gets the stronger digest checked, so the parser has to
    // keep it next to the SHA-1 rather than pick one.
    std::string const sha256_digest =
        "aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899";
    std::string document = version_document();
    std::string const needle = R"("sha1": "0123456789abcdef0123456789abcdef01234567",)";
    auto const at = document.find(needle);
    NSTEST_CHECK(at != std::string::npos);
    document.insert(at + needle.size(), "\n                \"sha256\": \"" + sha256_digest + "\",");

    VersionMetadata const metadata = parse_version_document(document);
    NSTEST_CHECK_EQ(metadata.files[0].sha256, sha256_digest);
    NSTEST_CHECK_EQ(metadata.files[0].sha1,
                    std::string("0123456789abcdef0123456789abcdef01234567"));

    NSTEST_CHECK(is_hex_sha256(sha256_digest));
    NSTEST_CHECK(!is_hex_sha256(std::string(64, 'A')));      // uppercase is not a digest
    NSTEST_CHECK(!is_hex_sha256(std::string(40, 'a')));      // SHA-1 length
}

NSTEST_CASE(metadata, selects_only_the_libraries_whose_rules_allow_this_platform)
{
    std::string const foreign_os = host_os_name() == "windows" ? "linux" : "windows";
    std::string const libraries = std::string("[") +
        library_entry("com/example/any/1.0/any-1.0", "") + "," +
        library_entry("com/example/foreign/1.0/foreign-1.0",
                      std::string(R"({"action":"allow","os":{"name":")") + foreign_os + R"("}})") + "," +
        library_entry("com/example/here/1.0/here-1.0",
                      std::string(R"({"action":"allow","os":{"name":")") + host_os_name() + R"("}})") +
        "]";

    VersionMetadata const metadata = parse_version_document(version_document(libraries));

    // Client jar, asset index, and exactly two of the three libraries.
    NSTEST_CHECK_EQ(metadata.files.size(), std::size_t(4));
    NSTEST_CHECK(metadata.find_by_path("libraries/com/example/any/1.0/any-1.0.jar").has_value());
    NSTEST_CHECK(metadata.find_by_path("libraries/com/example/here/1.0/here-1.0.jar").has_value());
    NSTEST_CHECK(!metadata.find_by_path("libraries/com/example/foreign/1.0/foreign-1.0.jar").has_value());
}

NSTEST_CASE(metadata, expands_an_asset_index_into_lowercase_object_paths)
{
    VersionMetadata metadata = parse_version_document(version_document());
    apply_asset_index(metadata, R"({"objects":{
        "minecraft/sounds/note.ogg":{
            "hash":"AB0123456789ABCDEF0123456789ABCDEF012345","size":7},
        "not-a-hash":{"hash":"nope","size":1}
    }})");

    // The malformed entry is skipped, not turned into a bogus target path.
    NSTEST_CHECK_EQ(metadata.files.size(), std::size_t(3));

    auto const file =
        metadata.find_by_path("assets/objects/ab/ab0123456789abcdef0123456789abcdef012345");
    NSTEST_CHECK(file.has_value());
    NSTEST_CHECK_EQ(file->kind, std::string("asset"));
    NSTEST_CHECK_EQ(file->sha1, std::string("ab0123456789abcdef0123456789abcdef012345"));
    NSTEST_CHECK_EQ(file->size, std::int64_t(7));
    // Assets always come from Mojang's object host, whatever host the index was
    // fetched from: the hash names the object, not the mirror.
    NSTEST_CHECK_EQ(file->url,
                    std::string("https://resources.download.minecraft.net/ab/"
                                "ab0123456789abcdef0123456789abcdef012345"));
}

NSTEST_CASE(metadata, matches_a_mirror_url_by_its_trailing_path)
{
    std::string const libraries = std::string("[") +
        library_entry("com/example/any/1.0/any-1.0", "") + "]";
    VersionMetadata const metadata = parse_version_document(version_document(libraries));

    // A mirror serves the same object under its own host but keeps the path, and
    // the extra check has to recognise it or every mirrored download reports
    // "unknown" instead of "verified".
    auto const mirrored = metadata.find_by_url(
        "https://mirror.example.com/libraries/com/example/any/1.0/any-1.0.jar");
    NSTEST_CHECK(mirrored.has_value());
    NSTEST_CHECK_EQ(mirrored->path, std::string("libraries/com/example/any/1.0/any-1.0.jar"));

    // A file this version does not describe stays unknown, which is what keeps a
    // launcher's own extras from being deleted.
    NSTEST_CHECK(!metadata
                      .find_by_url("https://mirror.example.com/libraries/com/example/other/1.0/other-1.0.jar")
                      .has_value());
}

NSTEST_CASE(metadata, rejects_a_version_document_without_an_id)
{
    NSTEST_CHECK_THROWS(parse_version_document("{}"), Error, "id");
    NSTEST_CHECK_THROWS(parse_version_document("not json"), Error, "JSON");
}

NSTEST_CASE(metadata, parses_the_version_manifest_into_id_to_url)
{
    auto const versions = parse_version_manifest(R"({
        "latest": {"release": "1.21.4"},
        "versions": [
            {"id": "1.21.4", "type": "release",
             "url": "https://piston-meta.mojang.com/v1/packages/cccccccccccccccccccccccccccccccccccccccc/1.21.4.json"},
            {"id": "1.21.4", "type": "snapshot",
             "url": "https://piston-meta.mojang.com/v1/packages/dddddddddddddddddddddddddddddddddddddddd/1.21.4.json"},
            {"id": "", "url": "https://piston-meta.mojang.com/v1/packages/eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee/x.json"}
        ]
    })");

    // The duplicate id keeps the first entry and the id-less one is dropped.
    NSTEST_CHECK_EQ(versions.size(), std::size_t(1));
    NSTEST_CHECK_EQ(versions.at("1.21.4"),
                    std::string("https://piston-meta.mojang.com/v1/packages/"
                                "cccccccccccccccccccccccccccccccccccccccc/1.21.4.json"));
}

NSTEST_CASE(metadata, rejects_a_version_manifest_that_is_not_usable)
{
    NSTEST_CHECK_THROWS(parse_version_manifest("[]"), Error, "JSON object");
    NSTEST_CHECK_THROWS(parse_version_manifest(R"({"latest":{}})"), Error, "versions");
}

// ---------------------------------------------------------------------------
// entry point
// ---------------------------------------------------------------------------

int main(int argc, char** argv)
{
    return nstest::run_all(argc, argv);
}
