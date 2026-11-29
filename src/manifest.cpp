/*
 * Nodestone Client SDK — `latest.json` (NSCL) parsing.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 *
 * Parsing is deliberately strict about the things the protocol pins down
 * (filetype, hash shape, delivery variant) and lenient about the things it
 * leaves open (any extra fields are ignored, so a newer publisher can add
 * keys without breaking older clients).
 *
 * The namespace check is *not* done here: it needs the provider's expected
 * namespace, so it happens in the manifest fetch path, right next to the
 * signature check and the anti-rollback check.
 */

#include "internal.h"

#include "nlohmann/json.hpp"

#include <set>

namespace nodestone {
namespace detail {

namespace {

using json = nlohmann::json;

[[noreturn]] void reject(std::string const& why)
{
    throw Error(ErrorCode::ManifestRejected, "manifest rejected: " + why);
}

/** A torrent hash is a 64 character lowercase hex string (BT v2 InfoHash). */
bool is_torrent_hash(std::string const& value)
{
    if (value.size() != 64) return false;
    for (char const c : value) {
        bool const digit = c >= '0' && c <= '9';
        bool const lower_hex = c >= 'a' && c <= 'f';
        if (!digit && !lower_hex) return false;
    }
    return true;
}

/** Requires a JSON string field to be present and non-empty. */
std::string require_string(json const& object, char const* key, std::string const& where)
{
    auto const it = object.find(key);
    if (it == object.end() || !it->is_string())
        reject(where + " is missing the string field '" + key + "'");
    return it->get<std::string>();
}

Delivery parse_delivery(json const& node, std::string const& torrenthash)
{
    if (!node.is_object()) reject("delivery of " + torrenthash + " is not an object");

    Delivery delivery;
    int variants = 0;

    if (auto const integrated = node.find("integrated"); integrated != node.end()) {
        if (!integrated->is_object())
            reject("delivery.integrated of " + torrenthash + " is not an object");

        delivery.kind = Delivery::Kind::Integrated;
        // "type" defaults to "torrent" per the protocol
        auto const type_it = integrated->find("type");
        delivery.integrated_type =
            (type_it == integrated->end() || !type_it->is_string())
            ? std::string("torrent")
            : type_it->get<std::string>();

        if (delivery.integrated_type != "torrent" && delivery.integrated_type != "raw_file")
            reject("delivery.integrated.type of " + torrenthash + " is '" + delivery.integrated_type
                   + "', expected 'torrent' or 'raw_file'");

        std::string const payload = require_string(*integrated, "payload",
                                                  "delivery.integrated of " + torrenthash);
        if (!base64_decode(payload, delivery.payload))
            reject("delivery.integrated.payload of " + torrenthash + " is not valid base64");
        if (delivery.payload.empty())
            reject("delivery.integrated.payload of " + torrenthash + " is empty");
        ++variants;
    }

    if (auto const urls = node.find("url"); urls != node.end()) {
        if (!urls->is_array())
            reject("delivery.url of " + torrenthash + " is not a list");
        // The first variant encountered wins for kind/priority purposes, but
        // both url and magnetic may legitimately be published together; the
        // client prefers `url` because a magnet link cannot carry piece layers.
        if (variants == 0) delivery.kind = Delivery::Kind::Url;
        for (auto const& entry : *urls) {
            if (!entry.is_string())
                reject("delivery.url of " + torrenthash + " contains a non-string entry");
            std::string const url = trim(entry.get<std::string>());
            if (!url.empty()) delivery.urls.push_back(url);
        }
        if (delivery.urls.empty())
            reject("delivery.url of " + torrenthash + " is empty");
        ++variants;
    }

    if (auto const magnetic = node.find("magnetic"); magnetic != node.end()) {
        if (!magnetic->is_string())
            reject("delivery.magnetic of " + torrenthash + " is not a string");
        if (variants == 0) delivery.kind = Delivery::Kind::Magnetic;
        delivery.magnet = trim(magnetic->get<std::string>());
        if (!starts_with(delivery.magnet, "magnet:?"))
            reject("delivery.magnetic of " + torrenthash + " is not a magnet link");
        ++variants;
    }

    if (variants == 0)
        reject("delivery of " + torrenthash
               + " carries none of integrated, url, or magnetic");
    return delivery;
}

} // namespace

Manifest parse_manifest(std::string const& json_text)
{
    json doc;
    try {
        doc = json::parse(json_text);
    } catch (json::exception const& e) {
        reject(std::string("not valid JSON (") + e.what() + ")");
    }

    if (!doc.is_object()) reject("the top level is not an object");

    Manifest manifest;
    manifest.filetype = require_string(doc, "filetype", "the manifest");
    manifest.namespace_id = require_string(doc, "namespace", "the manifest");
    manifest.generated_by = require_string(doc, "generatedBy", "the manifest");
    manifest.generate_date = require_string(doc, "generateDate", "the manifest");

    auto const revision_it = doc.find("revision");
    if (revision_it == doc.end() || !revision_it->is_number_integer())
        reject("the manifest is missing the integer field 'revision'");
    manifest.revision = revision_it->get<long long>();
    if (manifest.revision < 0) reject("revision is negative");

    // -- nsci.raw_kv ------------------------------------------------------
    auto const nsci_it = doc.find("nsci");
    if (nsci_it == doc.end() || !nsci_it->is_object())
        reject("the manifest is missing the object field 'nsci'");
    auto const raw_kv_it = nsci_it->find("raw_kv");
    if (raw_kv_it == nsci_it->end() || !raw_kv_it->is_object())
        reject("the manifest is missing the object field 'nsci.raw_kv'");

    for (auto const& [key, value] : raw_kv_it->items()) {
        if (!starts_with(key, "url:") && !starts_with(key, "sha256:")) {
            reject("nsci.raw_kv contains the key '" + key
                   + "', which is neither a url: nor a sha256: identifier");
        }
        if (!value.is_string())
            reject("nsci.raw_kv['" + key + "'] is not a string");
        std::string const hash = value.get<std::string>();
        if (!is_torrent_hash(hash))
            reject("nsci.raw_kv['" + key + "'] is not a 64 character lowercase hex hash");
        manifest.raw_kv.emplace(key, hash);
    }

    // -- assets.torrents --------------------------------------------------
    auto const assets_it = doc.find("assets");
    if (assets_it == doc.end() || !assets_it->is_object())
        reject("the manifest is missing the object field 'assets'");
    auto const torrents_it = assets_it->find("torrents");
    if (torrents_it == assets_it->end() || !torrents_it->is_object())
        reject("the manifest is missing the object field 'assets.torrents'");

    for (auto const& [hash, entry] : torrents_it->items()) {
        if (!is_torrent_hash(hash))
            reject("assets.torrents contains '" + hash
                   + "', which is not a 64 character lowercase hex hash");
        if (!entry.is_object())
            reject("assets.torrents['" + hash + "'] is not an object");
        auto const delivery_it = entry.find("delivery");
        if (delivery_it == entry.end())
            reject("assets.torrents['" + hash + "'] has no delivery");
        TorrentEntry parsed;
        parsed.torrenthash = hash;
        parsed.delivery = parse_delivery(*delivery_it, hash);
        manifest.torrents.emplace(hash, std::move(parsed));
    }

    // Every entry in raw_kv must resolve to a torrent that is actually
    // delivered. A dangling mapping would silently become a lookup that can
    // never succeed, which is worse than refusing the manifest: the operator
    // would see working caches for some files and permanent misses for others.
    for (auto const& [nsfid, hash] : manifest.raw_kv) {
        if (manifest.torrents.find(hash) == manifest.torrents.end())
            reject("nsci.raw_kv maps '" + nsfid
                   + "' to a hash that assets.torrents does not describe");
    }

    return manifest;
}

} // namespace detail
} // namespace nodestone
