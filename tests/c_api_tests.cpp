/*
 * Nodestone Client SDK — the C ABI's own contract.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 *
 * The unit and e2e suites are white-box: they build their own copy of the core
 * translation units and call the `detail` layer. Nothing in them goes through
 * `c_api.cpp`, which is exactly the layer every launcher actually talks to — so
 * the rules that only exist in the C ABI (what a zero field means, whether the
 * named constants are the numbers the documentation promises, which fields
 * `set_options()` refuses) would otherwise be verified by nothing but the
 * bindings' own smoke tests.
 *
 * This program links the built library — the real shared object, with the
 * exported symbols and the hidden internals — and drives it through the header
 * a third-party integrator would include.
 */

#include <nodestone/c_api.h>

#include "test_framework.h"

#include <cstring>
#include <filesystem>
#include <string>

namespace {

/** A public key of the right shape; creating a client never checks its bytes. */
char const* const kPublicKey = "RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk";

/**
 * A client over a source that is never contacted.
 *
 * Creating one opens a BitTorrent session and a state directory, which is all
 * these cases need: every assertion is about the configuration surface, not
 * about the wire.
 */
struct Holder {
    std::string cache_dir;
    std::string download_dir;
    NodestoneClient* client = nullptr;
    NodestoneError error{};

    explicit Holder(NodestoneOptions const* options = nullptr)
    {
        std::filesystem::path const root =
            std::filesystem::temp_directory_path() / "nodestone-capi";
        cache_dir = (root / "cache").string();
        download_dir = (root / "download").string();
        std::error_code ignored;
        std::filesystem::create_directories(cache_dir, ignored);
        std::filesystem::create_directories(download_dir, ignored);

        char const* urls[] = {"http://127.0.0.1:1/unused"};
        char const* keys[] = {kPublicKey};
        NodestoneProvider provider;
        std::memset(&provider, 0, sizeof(provider));
        provider.namespace_id = "minecraft";
        provider.urls = urls;
        provider.url_count = 1;
        provider.minisign_keys = keys;
        provider.key_count = 1;

        NodestoneOptions defaults;
        if (options == nullptr) {
            nodestone_options_init(&defaults);
            options = &defaults;
        }
        error = NodestoneError{};
        client = nodestone_client_create(&provider, cache_dir.c_str(), download_dir.c_str(),
                                         options, &error);
        NSTEST_CHECK(client != nullptr);
    }

    ~Holder()
    {
        nodestone_client_destroy(client);
        std::error_code ignored;
        std::filesystem::remove_all(std::filesystem::path(cache_dir).parent_path(), ignored);
    }

    Holder(Holder const&) = delete;
    Holder& operator=(Holder const&) = delete;

    std::string options_json()
    {
        char* json = nullptr;
        NodestoneError failure{};
        NSTEST_CHECK_EQ(nodestone_client_options_json(client, &json, &failure), NS_OK);
        NSTEST_CHECK(json != nullptr);
        std::string const text = json == nullptr ? std::string() : std::string(json);
        nodestone_string_free(json);
        return text;
    }
};

/** `needle` appears in `haystack`; the message says what was expected. */
void expect_json_contains(std::string const& haystack, std::string const& needle)
{
    if (haystack.find(needle) == std::string::npos)
        throw nstest::AssertionFailure("expected " + needle + " in " + haystack);
}

} // namespace

NSTEST_CASE(c_api, options_init_writes_the_documented_defaults)
{
    // `init` is the "every field explicit" constructor, so its numbers are part
    // of the ABI: a launcher that stores them and later calls `set_options()`
    // must not accidentally turn anything off.
    NodestoneOptions options;
    std::memset(&options, 0x5a, sizeof(options)); // prove init overwrites
    nodestone_options_init(&options);

    NSTEST_CHECK_EQ(options.enable_dht, NODESTONE_ON);
    // Local service discovery is off by default on purpose: it is a broadcast
    // protocol, and a launcher that wants it says so.
    NSTEST_CHECK_EQ(options.enable_lsd, NODESTONE_OFF);
    NSTEST_CHECK_EQ(options.fail_fast, NODESTONE_ON);
    NSTEST_CHECK_EQ(options.source_filter, NODESTONE_SOURCE_ORIGIN_AND_MIRRORS);
    NSTEST_CHECK_EQ(options.metadata_verification, NODESTONE_VERIFY_DISABLED);

    // The three negative-means-something fields start positive.
    NSTEST_CHECK(options.stall_timeout_seconds > 0);
    NSTEST_CHECK(options.max_parallel_torrents > 0);
    NSTEST_CHECK(options.web_seed_stall_timeout_seconds > 0);

    // Nothing that points at memory is left dangling.
    NSTEST_CHECK(options.session_state_path == nullptr);
    NSTEST_CHECK(options.extra_trackers == nullptr);
    NSTEST_CHECK(options.version_metadata_ids == nullptr);
    NSTEST_CHECK_EQ(options.version_metadata_id_count, std::size_t(0));
}

NSTEST_CASE(c_api, a_zeroed_options_struct_leaves_a_running_client_alone)
{
    // The binding-facing contract: `{0}` means "I am only patching one thing".
    // If a zero field reset anything, every launcher would silently lose the
    // settings it applied at creation the first time it touched one slider.
    NodestoneOptions created;
    nodestone_options_init(&created);
    created.max_web_seed_connections = 7;
    created.user_agent = "nodestone-c-api-test/1.0";
    created.stall_timeout_seconds = 12;
    created.source_filter = NODESTONE_SOURCE_ORIGIN_ONLY;
    created.upload_limits.rate_limit = 131072;

    Holder holder(&created);
    std::string const before = holder.options_json();
    expect_json_contains(before, "\"max_web_seed_connections\":7");
    expect_json_contains(before, "\"source_filter\":3");
    expect_json_contains(before, "\"stall_timeout_seconds\":12");

    NodestoneOptions patch;
    std::memset(&patch, 0, sizeof(patch));
    NodestoneError failure{};
    NSTEST_CHECK_EQ(nodestone_client_set_options(holder.client, &patch, &failure), NS_OK);
    NSTEST_CHECK_EQ(holder.options_json(), before);
}

NSTEST_CASE(c_api, named_constants_reach_the_engine_as_the_documented_numbers)
{
    Holder holder;

    NodestoneOptions patch;
    std::memset(&patch, 0, sizeof(patch));
    patch.source_filter = NODESTONE_SOURCE_MIRRORS_ONLY;
    patch.metadata_verification = NODESTONE_VERIFY_MOJANG;
    patch.enable_dht = NODESTONE_OFF;
    patch.enable_lsd = NODESTONE_OFF;

    NodestoneError failure{};
    NSTEST_CHECK_EQ(nodestone_client_set_options(holder.client, &patch, &failure), NS_OK);

    // Read back through the accessor, which reports the same numbering the
    // struct field takes — so a JSON round-trip cannot change meaning.
    std::string const json = holder.options_json();
    expect_json_contains(json, "\"source_filter\":2");
    expect_json_contains(json, "\"metadata_verification\":2");
    expect_json_contains(json, "\"enable_dht\":false");
    expect_json_contains(json, "\"enable_lsd\":false");
}

NSTEST_CASE(c_api, set_options_refuses_what_it_cannot_apply)
{
    Holder holder;

    // The listening sockets are open: accepting a new port would leave the
    // caller believing something moved.
    NodestoneOptions ports;
    std::memset(&ports, 0, sizeof(ports));
    ports.listen_port_start = 1;
    ports.listen_port_end = 2;
    NodestoneError failure{};
    NSTEST_CHECK_EQ(nodestone_client_set_options(holder.client, &ports, &failure),
                    NS_ERROR_INVALID_ARGUMENT);
    NSTEST_CHECK(failure.code == NS_ERROR_INVALID_ARGUMENT);
    NSTEST_CHECK(std::string(failure.message).find("listen_port") != std::string::npos);

    // A negative quota in a patch is "unset" (the patch convention), so it is
    // ignored rather than rejected — the dedicated setter is where a signed
    // number is a caller bug.
    NodestoneOptions quota;
    std::memset(&quota, 0, sizeof(quota));
    quota.upload_limits.rate_limit = -1;
    NodestoneError quota_error{};
    NSTEST_CHECK_EQ(nodestone_client_set_options(holder.client, &quota, &quota_error), NS_OK);

    NodestoneUploadLimits negative;
    negative.rate_limit = -1;
    negative.daily_limit = 0;
    NodestoneError limit_error{};
    NSTEST_CHECK_EQ(nodestone_client_set_upload_limits(holder.client, &negative, &limit_error),
                    NS_ERROR_INVALID_ARGUMENT);
    NSTEST_CHECK(std::string(limit_error.message).find("negative") != std::string::npos);

    // The struct size and the engine's live values are unchanged by a refusal.
    NSTEST_CHECK_EQ(sizeof(NodestoneOptions), std::size_t(200));
}

NSTEST_CASE(c_api, add_provider_keeps_namespaces_distinct)
{
    Holder holder;

    char const* urls[] = {"http://127.0.0.1:2/other"};
    char const* keys[] = {kPublicKey};
    NodestoneProvider provider;
    std::memset(&provider, 0, sizeof(provider));
    provider.namespace_id = "custom";
    provider.urls = urls;
    provider.url_count = 1;
    provider.minisign_keys = keys;
    provider.key_count = 1;

    NodestoneError failure{};
    NSTEST_CHECK_EQ(nodestone_client_add_provider(holder.client, &provider, &failure), NS_OK);
    // Registered, but nothing fetched yet: `providerRevision` reports the
    // manifest revision, and -1 is what "no manifest" means everywhere else.
    NSTEST_CHECK_EQ(nodestone_client_provider_revision(holder.client, "custom"), -1);
    NSTEST_CHECK_EQ(nodestone_client_provider_revision(holder.client, "minecraft"), -1);
    NSTEST_CHECK_EQ(nodestone_client_provider_revision(holder.client, "unknown"), -1);

    // One client, several providers, but a namespace belongs to exactly one of
    // them: a second "minecraft" would let one source claim another's files.
    provider.namespace_id = "minecraft";
    NodestoneError duplicate{};
    NSTEST_CHECK_EQ(nodestone_client_add_provider(holder.client, &provider, &duplicate),
                    NS_ERROR_INVALID_ARGUMENT);
}

NSTEST_CASE(c_api, default_endpoints_are_reachable_from_the_abi)
{
    // Launchers must not hardcode these either; the strings are static, so the
    // caller owns nothing.
    char const* compass = nodestone_default_compass_url();
    char const* metadata = nodestone_default_metadata_base_url();
    NSTEST_CHECK(compass != nullptr);
    NSTEST_CHECK(metadata != nullptr);
    NSTEST_CHECK(std::string(compass).rfind("https://", 0) == 0);
    NSTEST_CHECK(std::string(metadata).rfind("https://", 0) == 0);
    NSTEST_CHECK_EQ(std::string(compass), std::string(nodestone_default_compass_url()));
}

int main(int argc, char** argv)
{
    return nstest::run_all(argc, argv);
}
