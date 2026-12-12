/*
 * Nodestone Client SDK — Minecraft version metadata.
 *
 * The two extra-verification modes (`MetadataVerification::Mojang` and
 * `::Bmclapi`) and `Client::seedVersion()` both need the same thing: a list of
 * the files one Minecraft version consists of, with the hash each one must have.
 * That list lives in the launcher's own metadata — `versions/<id>/<id>.json`
 * plus `assets/indexes/<id>.json` — not in NCP, so it is parsed here.
 *
 * Nothing in this file talks to the network or to the store: it turns documents
 * into a `VersionMetadata`, and the client decides where to get them and what to
 * do with the identities.
 *
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

#include "internal.h"

#include "nlohmann/json.hpp"

#include <algorithm>
#include <string>
#include <vector>

using json = nlohmann::json;

namespace nodestone {
namespace detail {

namespace {

[[noreturn]] void reject(std::string const& why)
{
    throw Error(ErrorCode::InvalidArgument, "version metadata: " + why);
}

/** `org.lwjgl:lwjgl:3.3.1` → `org/lwjgl/lwjgl/3.3.1/lwjgl-3.3.1.jar`. */
std::string library_path(std::string const& name)
{
    std::vector<std::string> parts;
    std::size_t start = 0;
    while (start <= name.size()) {
        std::size_t const colon = name.find(':', start);
        parts.push_back(name.substr(start, colon == std::string::npos ? std::string::npos : colon - start));
        if (colon == std::string::npos) break;
        start = colon + 1;
    }
    if (parts.size() < 3) return {};
    std::string const& group = parts[0];
    std::string const& artifact = parts[1];
    std::string const& version = parts[2];
    std::string classifier;
    if (parts.size() >= 4 && !parts[3].empty()) classifier = parts[3];

    std::string path;
    std::size_t segment = 0;
    while (segment <= group.size()) {
        std::size_t const dot = group.find('.', segment);
        path += group.substr(segment, dot == std::string::npos ? std::string::npos : dot - segment);
        path += '/';
        if (dot == std::string::npos) break;
        segment = dot + 1;
    }
    path += artifact;
    path += '/';
    path += version;
    path += '/';
    path += artifact;
    path += '-';
    path += version;
    if (!classifier.empty()) {
        path += '-';
        path += classifier;
    }
    path += ".jar";
    return path;
}

/**
 * Reads `{"sha1": .., "sha256": .., "size": .., "url": ..}` into `out`;
 * returns false when the node carries no URL.
 */
bool read_download(json const& node, MetadataFile& out)
{
    if (!node.is_object()) return false;
    std::string const url = node.value("url", std::string());
    if (!url.empty()) out.url = url;
    if (auto const sha = node.find("sha1"); sha != node.end() && sha->is_string()) {
        std::string const text = ascii_lower(sha->get<std::string>());
        if (is_hex_sha1(text)) out.sha1 = text;
    }
    // Vanilla never publishes this, but a mirror that does gets its stronger
    // digest checked; the field is optional and its absence changes nothing.
    if (auto const sha = node.find("sha256"); sha != node.end() && sha->is_string()) {
        std::string const text = ascii_lower(sha->get<std::string>());
        if (is_hex_sha256(text)) out.sha256 = text;
    }
    if (auto const size = node.find("size"); size != node.end() && size->is_number_integer()) {
        std::int64_t const value = size->get<std::int64_t>();
        if (value >= 0) out.size = value;
    }
    return !out.url.empty();
}

/**
 * Evaluates a version document's `rules` array for this platform.
 *
 * Mojang's semantics: without a rule set the entry applies everywhere; with one,
 * the last matching rule decides, and no match means "do not use it". `features`
 * describe game options the SDK never has, so they are evaluated as false —
 * which is what every launcher does for the libraries it downloads.
 */
bool rules_allow([[maybe_unused]] json const& entry)
{
    auto const rules = entry.find("rules");
    if (rules == entry.end() || !rules->is_array() || rules->empty()) return true;

    std::string const os_name = host_os_name();
    std::string const os_arch = host_os_arch();

    bool allowed = false;
    for (auto const& rule : *rules) {
        if (!rule.is_object()) continue;
        bool matches = true;
        if (auto const os = rule.find("os"); os != rule.end() && os->is_object()) {
            if (auto const name = os->find("name"); name != os->end() && name->is_string()) {
                if (ascii_lower(name->get<std::string>()) != os_name) matches = false;
            }
            if (auto const arch = os->find("arch"); arch != os->end() && arch->is_string()) {
                // Metadata spells the architecture as a regex ("^x86$").
                std::string const pattern = ascii_lower(arch->get<std::string>());
                if (pattern != os_arch && pattern != "^" + os_arch + "$") matches = false;
            }
            if (auto const version = os->find("version"); version != os->end() && version->is_string()) {
                // Version patterns are Java regexes over os.version; the SDK
                // cannot evaluate them, and none of the shipped documents needs
                // them, so a version rule never matches.
                matches = false;
            }
        }
        if (auto const features = rule.find("features"); features != rule.end() && features->is_object()) {
            // Any feature the document asks for is one the SDK does not have:
            // `features` describes game options ("has_custom_resolution",
            // "is_demo_user"), and a launcher-side download never enables them.
            for (auto const& wanted : *features) {
                if (wanted.is_boolean() && wanted.get<bool>()) matches = false;
            }
        }
        if (!matches) continue;
        std::string const action = ascii_lower(rule.value("action", std::string("allow")));
        allowed = action != "disallow" && action != "deny";
    }
    return allowed;
}

/** The native classifier a library wants on this platform, if any. */
std::string native_classifier(json const& entry, std::string const& os_name)
{
    auto const natives = entry.find("natives");
    if (natives == entry.end() || !natives->is_object()) return {};
    auto const own = natives->find(os_name);
    if (own == natives->end() || !own->is_string()) return {};
    std::string classifier = own->get<std::string>();
    // Old documents spell the classifier with a placeholder to substitute.
    for (std::string const placeholder : {"${arch}", "${arch64}"}) {
        if (auto const at = classifier.find(placeholder); at != std::string::npos)
            classifier.replace(at, placeholder.size(), host_os_arch());
    }
    return classifier;
}

} // namespace

std::string host_os_name()
{
#if defined(_WIN32)
    return "windows";
#elif defined(__APPLE__)
    return "osx";
#else
    return "linux";
#endif
}

std::string host_os_arch()
{
#if defined(__aarch64__) || defined(_M_ARM64)
    return "arm64";
#elif defined(__x86_64__) || defined(_M_X64)
    return "x86_64";
#else
    return "x86";
#endif
}

void VersionMetadata::rebuild_index()
{
    by_url.clear();
    by_basename.clear();
    for (std::size_t i = 0; i < files.size(); ++i) {
        if (!files[i].url.empty()) by_url.emplace(ascii_lower(files[i].url), i);
        by_basename[ascii_lower(file_name(files[i].path))].push_back(i);
    }
}

std::optional<MetadataFile> VersionMetadata::find_by_url(std::string const& url) const
{
    if (url.empty()) return std::nullopt;
    if (auto const hit = by_url.find(ascii_lower(url)); hit != by_url.end()) return files[hit->second];

    // Mirror tolerant fallback: compare trailing segments of the URL path.
    UrlParts parts;
    if (!split_url(url, parts)) return std::nullopt;
    std::string const want = to_posix_path(parts.path);
    if (want.empty()) return std::nullopt;
    auto const candidates = by_basename.find(ascii_lower(file_name(want)));
    if (candidates == by_basename.end()) return std::nullopt;
    for (std::size_t const index : candidates->second) {
        std::string const have = to_posix_path(files[index].path);
        if (have.empty()) continue;
        if (want == have) return files[index];
        if (ends_with(want, "/" + have)) return files[index];
    }
    return std::nullopt;
}

std::optional<MetadataFile> VersionMetadata::find_by_path(std::string const& path) const
{
    if (path.empty()) return std::nullopt;
    std::string const want = to_posix_path(path);
    auto const candidates = by_basename.find(ascii_lower(file_name(want)));
    if (candidates == by_basename.end()) return std::nullopt;
    for (std::size_t const index : candidates->second) {
        if (to_posix_path(files[index].path) == want) return files[index];
    }
    return std::nullopt;
}

VersionMetadata parse_version_document(std::string const& text)
{
    json doc;
    try {
        doc = json::parse(text);
    }
    catch (std::exception const& e) {
        reject(std::string("not valid JSON (") + e.what() + ")");
    }
    if (!doc.is_object()) reject("the version document is not a JSON object");

    VersionMetadata metadata;
    metadata.id = doc.value("id", std::string());
    if (metadata.id.empty()) reject("the version document has no \"id\"");

    auto const downloads = doc.find("downloads");
    if (downloads != doc.end() && downloads->is_object()) {
        MetadataFile client;
        client.kind = "client";
        if (read_download(downloads->value("client", json()), client)) {
            client.path = "versions/" + metadata.id + "/" + metadata.id + ".jar";
            metadata.files.push_back(client);
        }
        MetadataFile assets;
        assets.kind = "asset_index";
        if (read_download(downloads->value("assetIndex", json()), assets)) {
            metadata.asset_index_url = assets.url;
            // The launcher writes the index under its id, which is not always
            // the version id ("1.21" uses "17"), so keep both.
            std::string const index_id =
                downloads->value("assetIndex", json()).value("id", metadata.id);
            assets.path = "assets/indexes/" + index_id + ".json";
            metadata.files.push_back(assets);
        }
    }

    std::string const os_name = host_os_name();
    std::string const os_arch = host_os_arch();
    if (auto const libraries = doc.find("libraries"); libraries != doc.end() && libraries->is_array()) {
        for (auto const& entry : *libraries) {
            if (!entry.is_object()) continue;
            if (!rules_allow(entry)) continue;

            std::string const name = entry.value("name", std::string());
            std::string const base = entry.value(
                "url", std::string("https://") + defaults::kMojangLibrariesHost + "/");

            auto const lib_downloads = entry.find("downloads");
            MetadataFile artifact;
            artifact.kind = "library";
            bool have_artifact = false;
            if (lib_downloads != entry.end() && lib_downloads->is_object()) {
                have_artifact = read_download(lib_downloads->value("artifact", json()), artifact);
                if (have_artifact) {
                    std::string const declared = lib_downloads->value("artifact", json()).value("path", std::string());
                    artifact.path = "libraries/" + (declared.empty() ? library_path(name) : declared);
                    if (!artifact.sha1.empty() || artifact.size >= 0) metadata.files.push_back(artifact);
                    have_artifact = true;
                }
            }
            if (!have_artifact) {
                // Pre-1.6 documents carry no `downloads`: the path is derivable
                // from the Maven coordinates and there is no hash to check, so
                // the entry only contributes a path, never an identity.
                std::string const path = library_path(name);
                if (path.empty()) continue;
                artifact.url = base;
                if (!artifact.url.empty() && artifact.url.back() != '/') artifact.url += '/';
                artifact.url += path;
                artifact.path = "libraries/" + path;
                metadata.files.push_back(artifact);
            }

            // Natives: the platform classifier jar, extracted next to the game.
            std::string const classifier = native_classifier(entry, os_name);
            if (classifier.empty()) continue;
            MetadataFile native;
            native.kind = "native";
            if (lib_downloads != entry.end() && lib_downloads->is_object()) {
                if (read_download(lib_downloads->value("classifiers", json()).value(classifier, json()), native)) {
                    std::string const declared =
                        lib_downloads->value("classifiers", json()).value(classifier, json()).value("path", std::string());
                    native.path = "natives/" + (declared.empty() ? library_path(name + ":" + classifier) : declared);
                    (void)os_arch;
                    metadata.files.push_back(native);
                }
            }
        }
    }

    metadata.rebuild_index();
    return metadata;
}

void apply_asset_index(VersionMetadata& metadata, std::string const& text){
    json doc;
    try {
        doc = json::parse(text);
    }
    catch (std::exception const& e) {
        reject(std::string("asset index is not valid JSON (") + e.what() + ")");
    }
    if (!doc.is_object()) reject("the asset index is not a JSON object");
    auto const objects = doc.find("objects");
    if (objects == doc.end()) return;
    if (!objects->is_object()) reject("\"objects\" is not an object");

    for (auto const& [key, value] : objects->items()) {
        (void)key;
        if (!value.is_object()) continue;
        std::string hash = ascii_lower(value.value("hash", std::string()));
        if (!is_hex_sha1(hash)) continue;
        MetadataFile file;
        file.kind = "asset";
        file.sha1 = hash;
        file.path = "assets/objects/" + hash.substr(0, 2) + "/" + hash;
        file.url = std::string("https://") + defaults::kMojangResourcesHost + "/" + hash.substr(0, 2) + "/" + hash;
        if (auto const size = value.find("size"); size != value.end() && size->is_number_integer())
            file.size = size->get<std::int64_t>();
        metadata.files.push_back(std::move(file));
    }
    metadata.rebuild_index();
}

std::map<std::string, std::string> parse_version_manifest(std::string const& text)
{
    json doc;
    try {
        doc = json::parse(text);
    }
    catch (std::exception const& e) {
        throw Error(ErrorCode::ManifestRejected,
                    std::string("version manifest is not valid JSON (") + e.what() + ")");
    }
    if (!doc.is_object())
        throw Error(ErrorCode::ManifestRejected, "version manifest is not a JSON object");

    auto const versions = doc.find("versions");
    if (versions == doc.end() || !versions->is_array())
        throw Error(ErrorCode::ManifestRejected, "version manifest has no \"versions\" array");

    std::map<std::string, std::string> out;
    for (auto const& entry : *versions) {
        if (!entry.is_object()) continue;
        std::string const id = entry.value("id", std::string());
        std::string const url = entry.value("url", std::string());
        if (id.empty() || url.empty()) continue;
        // A manifest sometimes lists one id twice (release plus snapshot); the
        // first entry wins, which is how the launcher's own resolver behaves.
        out.emplace(id, url);
    }
    return out;
}

} // namespace detail
} // namespace nodestone
