/*
 * Nodestone Client SDK — `latest.json` (NSCL) parsing, NCP v0.11.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 *
 * v0.11 splits the payload containers: `assets.torrents` publishes BT v2
 * info-hashes, `assets.direct_file` publishes whole-file SHA-256 digests, and
 * the NSFID mapping moves out of the manifest into a separate entry-index
 * document that `nsci` names by digest. The split is load-bearing: it lets a
 * client tell "this is a torrent" from "this is a raw file" from where the
 * entry was published, instead of trusting a `type` field inside the payload.
 *
 * Parsing is deliberately strict about the things the protocol pins down
 * (filetype, hash shape, the delivery variant, container/payload agreement)
 * and lenient about the things it leaves open (any extra fields are ignored,
 * so a newer publisher can add keys without breaking older clients).
 *
 * The namespace check is *not* done here: it needs the provider's expected
 * namespace, so it happens in the manifest fetch path, right next to the
 * signature check and the anti-rollback check.
 *
 * A pre-v0.11 document (`"filetype": "nscl"`) is still accepted for
 * compatibility. It has no `assets.direct_file` requirement and publishes the
 * NSFID mapping inline as `nsci.raw_kv`, which is the shape v0.10 publishers
 * emit and the shape the older fixtures produce.
 */

#include "internal.h"

#include "nlohmann/json.hpp"

#include <map>
#include <string>

namespace nodestone {
namespace detail {

namespace {

using json = nlohmann::json;

[[noreturn]] void reject(std::string const& why)
{
    throw Error(ErrorCode::ManifestRejected, "manifest rejected: " + why);
}

/**
 * True when `value` is exactly 64 lowercase hex characters.
 *
 * The same shape is used for BT v2 info-hashes and for whole-file SHA-256
 * digests, so one predicate serves both containers; what distinguishes them is
 * the container they are published in, never the spelling.
 */
bool is_lower_hex_hash(std::string const& value)
{
    if (value.size() != 64) return false;
    for (char const c : value) {
        bool const digit = c >= '0' && c <= '9';
        bool const lower_hex = c >= 'a' && c <= 'f';
        if (!digit && !lower_hex) return false;
    }
    return true;
}

/** Requires a JSON string field to be present and of type string. */
std::string require_string(json const& object, char const* key, std::string const& where)
{
    auto const it = object.find(key);
    if (it == object.end() || !it->is_string())
        reject(where + " is missing the string field '" + key + "'");
    return it->get<std::string>();
}

/**
 * Reads an optional integer member into `out`.
 *
 * Returns false when the member is absent (leaving `out` untouched). Rejects
 * non-integers — a JSON string, a float or a boolean is always a publisher
 * bug, not a value to coerce — and unsigned values that do not fit `long long`
 * rather than letting `json::out_of_range` escape as a non-`Error` exception.
 */
bool read_integer(json const& object, char const* key, std::string const& where, long long& out)
{
    auto const it = object.find(key);
    if (it == object.end()) return false;
    if (!it->is_number_integer())
        reject(where + " field '" + key + "' is not an integer");
    try {
        out = it->get<long long>();
    } catch (json::exception const&) {
        reject(where + " field '" + key + "' is out of range");
    }
    return true;
}

/** Which `assets.*` container an entry was found in. */
enum class Container {
    Torrents,  /**< `assets.torrents`, keyed by BT v2 info-hash. */
    DirectFile /**< `assets.direct_file`, keyed by whole-file SHA-256. */
};

/** The JSON path of `container`, for diagnostics. */
char const* container_path(Container container)
{
    return container == Container::Torrents ? "assets.torrents" : "assets.direct_file";
}

/**
 * The payload kind `container` publishes: `.torrent` bytes for a swarm entry,
 * the raw file body for a direct-file entry.
 *
 * NCP v0.11 removed the `type` field from `delivery.integrated` so that this
 * cannot be claimed independently of the container it was published in.
 */
char const* container_payload_type(Container container)
{
    return container == Container::Torrents ? "torrent" : "raw_file";
}

/**
 * Parses one `delivery` object found in `container`.
 *
 * `hash` is the container key; every diagnostic names it, because a real
 * manifest publishes thousands of entries and an unlabelled error is useless.
 *
 * A delivery carries at least one of `integrated`, `url` or `magnetic`.
 * `integrated` is exclusive with the two reference forms; `url` and `magnetic`
 * may be published together, and when they are, `kind` reports the URL while
 * `magnet` is still filled in for a caller that prefers the swarm.
 */
Delivery parse_delivery(json const& node, std::string const& hash, Container container)
{
    if (!node.is_object()) reject("delivery of " + hash + " is not an object");

    for (auto const& member : node.items()) {
        std::string const& key = member.key();
        if (key != "integrated" && key != "url" && key != "magnetic")
            reject("delivery of " + hash + " carries the unknown field '" + key
                   + "', expected one of integrated, url, or magnetic");
    }

    // `integrated` is exclusive: a payload is either embedded in the manifest or
    // referenced by it, never both. `url` and `magnetic` may legitimately
    // coexist — the canonical v0.11 example publishes both for the same torrent
    // — and the fetch path resolves that pair by preferring the URL and falling
    // back to the magnet, so both members are kept populated here.
    bool const has_integrated = node.contains("integrated");
    bool const has_url = node.contains("url");
    bool const has_magnetic = node.contains("magnetic");
    if (!has_integrated && !has_url && !has_magnetic)
        reject("delivery of " + hash + " carries none of integrated, url, or magnetic");
    if (has_integrated && (has_url || has_magnetic))
        reject("delivery of " + hash + " combines 'integrated' with '"
               + (has_url ? "url" : "magnetic")
               + "'; an embedded payload cannot also be referenced");

    Delivery delivery;

    // -- integrated --------------------------------------------------------
    if (has_integrated) {
        json const& integrated = node.at("integrated");
        if (!integrated.is_object())
            reject("delivery.integrated of " + hash + " is not an object");

        delivery.kind = Delivery::Kind::Integrated;
        delivery.integrated_type = container_payload_type(container);

        // v0.11 dropped `type` here. A document that still carries it is
        // accepted only while it agrees with the container it was found in;
        // disagreement is exactly the confusion the split containers prevent.
        if (auto const type_it = integrated.find("type"); type_it != integrated.end()) {
            if (!type_it->is_string())
                reject("delivery.integrated.type of " + hash + " is not a string");
            std::string const claimed = trim(type_it->get<std::string>());
            if (claimed != delivery.integrated_type)
                reject("delivery.integrated.type of " + hash + " is '" + claimed
                       + "', but " + container_path(container) + " publishes '"
                       + delivery.integrated_type + "' payloads");
        }

        std::string const payload =
            require_string(integrated, "payload", "delivery.integrated of " + hash);
        if (!base64_decode(payload, delivery.payload))
            reject("delivery.integrated.payload of " + hash + " is not valid base64");
        if (delivery.payload.empty())
            reject("delivery.integrated.payload of " + hash + " is empty");
        return delivery;
    }

    // -- url ---------------------------------------------------------------
    if (has_url) {
        json const& urls = node.at("url");
        delivery.kind = Delivery::Kind::Url;
        auto const add = [&](json const& entry) {
            if (!entry.is_string())
                reject("delivery.url of " + hash + " contains a non-string entry");
            // Only non-emptiness is checked: a direct_file URL legitimately
            // carries query strings and signatures, so anything stricter would
            // reject payloads the publisher is allowed to serve.
            std::string const url = trim(entry.get<std::string>());
            if (url.empty())
                reject("delivery.url of " + hash + " contains an empty URL");
            delivery.urls.push_back(url);
        };
        // Pre-v0.11 published a single string; v0.11 publishes a list. Both
        // normalize to the vector, which is what the fetch path walks.
        if (urls.is_string()) {
            add(urls);
        } else if (urls.is_array()) {
            for (auto const& entry : urls) add(entry);
        } else {
            reject("delivery.url of " + hash + " is neither a string nor a list of URLs");
        }
        if (delivery.urls.empty())
            reject("delivery.url of " + hash + " is an empty list");
    }

    // -- magnetic ----------------------------------------------------------
    if (has_magnetic) {
        // A raw file has no swarm, so this variant exists on the torrents side
        // only; the split containers are what make that check possible.
        if (container == Container::DirectFile)
            reject("delivery.magnetic of " + hash
                   + " is not allowed in assets.direct_file; a raw file has no swarm");
        json const& magnetic = node.at("magnetic");
        if (!magnetic.is_string())
            reject("delivery.magnetic of " + hash + " is not a string");
        delivery.magnet = trim(magnetic.get<std::string>());
        if (!starts_with(delivery.magnet, "magnet:?"))
            reject("delivery.magnetic of " + hash
                   + " is not a magnet link (expected a 'magnet:?' prefix)");
        // A published URL wins over the magnet; `kind` records that preference
        // so the fetch path does not have to re-derive it.
        if (!has_url) delivery.kind = Delivery::Kind::Magnetic;
    }
    return delivery;
}

/**
 * Fills `out` from a `raw_kv` shaped object (NSFID -> target hash).
 *
 * `where` names the object in diagnostics: `nsci.raw_kv` inside a legacy
 * manifest, plain `raw_kv` inside an entry-index document. Keys are only
 * checked for shape and non-emptiness — validating a `url:` identifier means
 * decoding and normalizing the URL, which belongs to the identifier layer, not
 * here — while targets must be a 64 character lowercase hex hash.
 */
void parse_raw_kv(json const& node, std::map<std::string, std::string>& out, std::string const& where)
{
    if (!node.is_object()) reject(where + " is not an object");
    for (auto const& member : node.items()) {
        std::string const& key = member.key();
        bool const url_key = starts_with(key, "url:") && key.size() > 4;
        bool const hash_key = starts_with(key, "sha256:") && key.size() > 7;
        if (!url_key && !hash_key)
            reject(where + " contains the key '" + key
                   + "', which is neither a url: nor a sha256: identifier");
        if (!member.value().is_string())
            reject(where + "['" + key + "'] is not a string");
        std::string const hash = member.value().get<std::string>();
        if (!is_lower_hex_hash(hash))
            reject(where + "['" + key + "'] is not a 64 character lowercase hex hash");
        if (!out.emplace(key, hash).second)
            reject(where + " maps the identifier '" + key + "' twice");
    }
}

/** Parses the `assets.torrents` container into `manifest.torrents`. */
void parse_torrents_container(json const& node, Manifest& manifest)
{
    if (!node.is_object()) reject("assets.torrents is not an object");
    for (auto const& member : node.items()) {
        std::string const& hash = member.key();
        json const& entry = member.value();
        if (!is_lower_hex_hash(hash))
            reject("assets.torrents contains '" + hash
                   + "', which is not a 64 character lowercase hex hash");
        if (!entry.is_object())
            reject("assets.torrents['" + hash + "'] is not an object");
        auto const delivery_it = entry.find("delivery");
        if (delivery_it == entry.end())
            reject("assets.torrents['" + hash + "'] has no delivery");
        TorrentEntry parsed;
        parsed.torrenthash = hash;
        parsed.delivery = parse_delivery(*delivery_it, hash, Container::Torrents);
        manifest.torrents.emplace(hash, std::move(parsed));
    }
}

/** Parses the `assets.direct_file` container into `manifest.direct_files`. */
void parse_direct_file_container(json const& node, Manifest& manifest)
{
    if (!node.is_object()) reject("assets.direct_file is not an object");
    for (auto const& member : node.items()) {
        std::string const& hash = member.key();
        json const& entry = member.value();
        if (!is_lower_hex_hash(hash))
            reject("assets.direct_file contains '" + hash
                   + "', which is not a 64 character lowercase hex SHA-256");
        if (!entry.is_object())
            reject("assets.direct_file['" + hash + "'] is not an object");

        DirectFileEntry parsed;
        parsed.sha256 = hash;
        // `size` is optional: -1 means "the manifest does not publish one".
        long long size = -1;
        if (read_integer(entry, "size", "assets.direct_file['" + hash + "']", size)) {
            if (size < 0)
                reject("assets.direct_file['" + hash + "'].size is negative");
            parsed.size = size;
        }

        auto const delivery_it = entry.find("delivery");
        if (delivery_it == entry.end())
            reject("assets.direct_file['" + hash + "'] has no delivery");
        parsed.delivery = parse_delivery(*delivery_it, hash, Container::DirectFile);
        manifest.direct_files.emplace(hash, std::move(parsed));
    }
}

/**
 * Rejects a hash published in both containers.
 *
 * The split exists so a hash means exactly one thing; an entry that appears on
 * both sides makes "is this a torrent or a raw file?" unanswerable, so the
 * whole manifest is refused rather than resolved by precedence.
 */
void reject_ambiguous_hashes(Manifest const& manifest)
{
    for (auto const& item : manifest.torrents) {
        if (manifest.direct_files.find(item.first) != manifest.direct_files.end())
            reject("the hash '" + item.first
                   + "' is published in both assets.torrents and assets.direct_file");
    }
}

/**
 * Parses the v0.11 `nsci` reference: a `sha256:<64 lowercase hex>` string
 * naming the entry-index document whose bytes must hash to that digest.
 *
 * `nsci` is a pointer, not a document: it is the `sha256:` key of an entry in
 * `assets.direct_file`. The value is returned verbatim, prefix included, which
 * is the form `Manifest::nsci` documents; a caller that needs the bare digest
 * to index `direct_file` strips the seven character prefix itself.
 */
std::string parse_nsci_reference(json const& doc)
{
    auto const it = doc.find("nsci");
    if (it == doc.end())
        reject("the v0.11 manifest is missing the string field 'nsci'");
    if (!it->is_string())
        reject("the v0.11 manifest field 'nsci' is not a string (expected 'sha256:<64 hex>')");

    std::string const value = trim(it->get<std::string>());
    if (!starts_with(value, "sha256:"))
        reject("nsci is '" + value + "', expected the prefix 'sha256:'");
    std::string const digest = value.substr(7);
    if (!is_lower_hex_hash(digest))
        reject("nsci is '" + value
               + "', expected 'sha256:' followed by 64 lowercase hex characters");
    return value;
}

/**
 * Parses the v0.11 `assets` container.
 *
 * `assets.torrents` is optional (absent or `{}` both mean "no torrents"), but
 * `assets.direct_file` must be present: an empty object is the explicit "no
 * raw files" form, and a missing container usually means a publisher emitted
 * the pre-v0.11 shape under a v0.11 filetype.
 */
void parse_v011_assets(json const& doc, Manifest& manifest)
{
    auto const assets_it = doc.find("assets");
    if (assets_it == doc.end() || !assets_it->is_object())
        reject("the v0.11 manifest is missing the object field 'assets'");

    if (auto const torrents_it = assets_it->find("torrents"); torrents_it != assets_it->end())
        parse_torrents_container(*torrents_it, manifest);

    auto const direct_it = assets_it->find("direct_file");
    if (direct_it == assets_it->end())
        reject("the v0.11 manifest is missing the object field 'assets.direct_file' "
               "(publish {} when it carries no raw files)");
    parse_direct_file_container(*direct_it, manifest);

    reject_ambiguous_hashes(manifest);
}

/**
 * Parses the mapping and the optional `assets` of a pre-v0.11 document.
 *
 * v0.10 publishes `nsci.raw_kv` inline and may omit `assets` entirely; when
 * the container is present it still has to be well formed, so a document that
 * half-upgraded is rejected instead of silently losing entries.
 */
void parse_legacy_assets(json const& doc, Manifest& manifest)
{
    auto const nsci_it = doc.find("nsci");
    if (nsci_it == doc.end())
        reject("the legacy 'nscl' manifest is missing the object field 'nsci' "
               "(it publishes the NSFID mapping inline as nsci.raw_kv)");
    if (!nsci_it->is_object())
        reject("the legacy 'nscl' manifest field 'nsci' is not an object "
               "(a pre-v0.11 document publishes the mapping inline as nsci.raw_kv)");
    auto const raw_kv_it = nsci_it->find("raw_kv");
    if (raw_kv_it == nsci_it->end())
        reject("the legacy 'nscl' manifest is missing the object field 'nsci.raw_kv'");
    parse_raw_kv(*raw_kv_it, manifest.raw_kv, "nsci.raw_kv");

    auto const assets_it = doc.find("assets");
    if (assets_it != doc.end()) {
        if (!assets_it->is_object()) reject("the manifest field 'assets' is not an object");
        if (auto const torrents_it = assets_it->find("torrents"); torrents_it != assets_it->end())
            parse_torrents_container(*torrents_it, manifest);
        if (auto const direct_it = assets_it->find("direct_file"); direct_it != assets_it->end())
            parse_direct_file_container(*direct_it, manifest);

        reject_ambiguous_hashes(manifest);
    }

    // The mapping is inline in a legacy document, so every entry must resolve
    // to a published payload. A dangling mapping would silently become a
    // lookup that can never succeed, which is worse than refusing the
    // manifest: the operator would see working caches for some files and
    // permanent misses for others.
    for (auto const& item : manifest.raw_kv) {
        bool const known = manifest.torrents.find(item.second) != manifest.torrents.end()
                        || manifest.direct_files.find(item.second) != manifest.direct_files.end();
        if (!known)
            reject("nsci.raw_kv maps '" + item.first
                   + "' to a hash that assets does not describe");
    }
}

/** Parses `json_text`, converting a syntax error into a `ManifestRejected`. */
json parse_json(std::string const& json_text, std::string const& where)
{
    try {
        return json::parse(json_text);
    } catch (json::exception const& e) {
        reject(where + " is not valid JSON (" + e.what() + ")");
    }
    // Unreachable: reject() does not return, but the compiler cannot see that
    // through the catch block.
    return json{};
}

} // namespace

Manifest parse_manifest(std::string const& json_text)
{
    json doc = parse_json(json_text, "the manifest");
    if (!doc.is_object()) reject("the top level is not an object");

    Manifest manifest;

    // -- filetype ---------------------------------------------------------
    // The accepted tags come from export.h so the parser, the fetch path and
    // the test fixtures cannot drift apart.
    manifest.filetype = trim(require_string(doc, "filetype", "the manifest"));
    if (manifest.filetype == NODESTONE_NCP_FILETYPE) {
        manifest.v011 = true;
    } else if (manifest.filetype == NODESTONE_NCP_FILETYPE_LEGACY) {
        manifest.v011 = false;
    } else {
        reject("filetype is '" + manifest.filetype + "', expected '" NODESTONE_NCP_FILETYPE
               "' or the legacy '" NODESTONE_NCP_FILETYPE_LEGACY "'");
    }

    // -- identity ---------------------------------------------------------
    manifest.namespace_id = trim(require_string(doc, "namespace", "the manifest"));
    if (manifest.namespace_id.empty()) reject("the 'namespace' field is empty");
    manifest.generated_by = require_string(doc, "generatedBy", "the manifest");
    manifest.generate_date = require_string(doc, "generateDate", "the manifest");

    long long revision = -1;
    if (!read_integer(doc, "revision", "the manifest", revision))
        reject("the manifest is missing the integer field 'revision'");
    if (revision < 0) reject("revision is negative");
    manifest.revision = revision;

    // -- payload containers -----------------------------------------------
    // The two revisions differ structurally, not cosmetically: v0.11 names the
    // entry-index document by digest and splits the containers, while v0.10
    // publishes the mapping inline. Mixing them would leave the caller with a
    // manifest it cannot expand, so each shape is parsed as a whole.
    if (manifest.v011) {
        manifest.nsci = parse_nsci_reference(doc);
        parse_v011_assets(doc, manifest);
    } else {
        parse_legacy_assets(doc, manifest);
    }

    return manifest;
}

NsciDocument parse_nsci_document(std::string const& json_text)
{
    json doc = parse_json(json_text, "the entry-index document");
    if (!doc.is_object()) reject("the entry-index document is not an object");

    NsciDocument result;
    // `sha256` stays empty: the caller fills it in once it has hashed the bytes
    // it just parsed, so this parser can never bless a document the caller did
    // not verify.

    if (auto const filetype_it = doc.find("filetype"); filetype_it != doc.end()) {
        if (!filetype_it->is_string())
            reject("the entry-index document field 'filetype' is not a string");
    }

    long long revision = -1;
    if (read_integer(doc, "revision", "the entry-index document", revision)) {
        if (revision < 0)
            reject("the entry-index document field 'revision' is negative");
        result.revision = revision;
    }

    auto const raw_kv_it = doc.find("raw_kv");
    if (raw_kv_it == doc.end())
        reject("the entry-index document is missing the object field 'raw_kv'");
    parse_raw_kv(*raw_kv_it, result.raw_kv, "raw_kv");

    return result;
}

} // namespace detail
} // namespace nodestone
