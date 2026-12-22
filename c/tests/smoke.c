/*
 * Minimal C consumer of the nodestone ABI.
 *
 * This file is deliberately built as plain C so CI catches a public
 * header that stops compiling as C or a symbol that C callers cannot link.
 * It does not touch the network: it opens a client with one unreachable
 * fixture provider, checks scalar versions, performs JSON round trips, and
 * verifies the synchronous progress callback contract on a batch with no
 * requests.
 *
 * Usage: smoke <directory>
 * The directory must already exist; the client creates its cache/store under
 * it.
 */
#include "nodestone/nodestone.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static int failures = 0;

#define CHECK(condition, message)                                             \
    do {                                                                      \
        if (!(condition)) {                                                   \
            fprintf(stderr, "FAIL: %s\n", (message));                         \
            failures++;                                                       \
        }                                                                     \
    } while (0)

/* Escape a filesystem path for embedding in a JSON string.  Windows paths
 * contain backslashes, which must be escaped; control characters get the
 * usual \u00XX form.  The input is expected to be UTF-8. */
static int json_escape(const char *in, char *out, size_t cap)
{
    size_t used = 0;

    if (!in || !out || cap == 0) {
        return 0;
    }
    for (; *in; ++in) {
        unsigned char c = (unsigned char)*in;
        char escaped[8];
        size_t len;

        if (c == '"' || c == '\\') {
            escaped[0] = '\\';
            escaped[1] = (char)c;
            len = 2;
        } else if (c < 0x20) {
            int n = snprintf(escaped, sizeof(escaped), "\\u%04x", (unsigned)c);
            if (n < 0) {
                return 0;
            }
            len = (size_t)n;
        } else {
            escaped[0] = (char)c;
            len = 1;
        }
        if (used + len >= cap) {
            return 0;
        }
        memcpy(out + used, escaped, len);
        used += len;
    }
    out[used] = '\0';
    return 1;
}

struct progress_state {
    int calls;
    int terminal_seen;
};

static void on_progress(void *user, const char *progress_json)
{
    struct progress_state *state = (struct progress_state *)user;
    if (!state || !progress_json) {
        return;
    }
    state->calls++;
    if (strstr(progress_json, "\"terminal\":true") != NULL) {
        state->terminal_seen++;
    }
}

static int call_ok(nodestone_client *client, const char *op_json, const char *expected)
{
    char *out = NULL;
    int32_t rc = nodestone_client_call(client, op_json, NULL, NULL, NULL, NULL, &out);
    if (rc != 0) {
        fprintf(stderr, "FAIL: %s returned %d: %s\n", op_json, (int)rc,
                out ? out : "(null)");
        failures++;
        nodestone_string_free(out);
        return 0;
    }
    if (!out) {
        fprintf(stderr, "FAIL: %s returned no JSON output\n", op_json);
        failures++;
        return 0;
    }
    if (expected && strstr(out, expected) == NULL) {
        fprintf(stderr, "FAIL: %s output missing %s: %s\n", op_json, expected,
                out);
        failures++;
    }
    nodestone_string_free(out);
    return 1;
}

int main(int argc, char **argv)
{
    const char *root = argc > 1 ? argv[1] : ".";
    char escaped_root[4096];
    char config[8192];
    char *error_json = NULL;
    nodestone_client *client;
    int config_len;

    if (!json_escape(root, escaped_root, sizeof(escaped_root))) {
        fprintf(stderr, "FAIL: root path is too long or invalid\n");
        return 1;
    }
    config_len = snprintf(config, sizeof(config),
                          "{\"cache_dir\":\"%s/cache\","
                          "\"download_dir\":\"%s/downloads\","
                          "\"providers\":[{\"namespace\":\"fixture\","
                          "\"urls\":[\"http://127.0.0.1:1/manifest.json\"],"
                          "\"keys\":[\"RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk\"]}]}",
                          escaped_root, escaped_root);
    if (config_len < 0 || (size_t)config_len >= sizeof(config)) {
        fprintf(stderr, "FAIL: config JSON is too long\n");
        return 1;
    }

    printf("nodestone C smoke test\n");
    CHECK(nodestone_abi_version() == NODESTONE_ABI_VERSION, "nodestone_abi_version matches header");
    CHECK(nodestone_version() != NULL && nodestone_version()[0] != '\0',
          "nodestone_version is nonempty");
    CHECK(nodestone_libtorrent_version() != NULL &&
              strcmp(nodestone_libtorrent_version(), "unknown") != 0,
          "nodestone_libtorrent_version identifies the linked engine");
    printf("  abi=%u sdk=%s libtorrent=%s\n", (unsigned)nodestone_abi_version(),
           nodestone_version(), nodestone_libtorrent_version());

    client = nodestone_client_open(config, &error_json);
    if (!client) {
        fprintf(stderr, "FAIL: open: %s\n", error_json ? error_json : "(null)");
        nodestone_string_free(error_json);
        return 1;
    }
    CHECK(error_json == NULL, "successful open clears error_json");

    call_ok(client, "{\"op\":\"local_revision\",\"args\":{}}", "\"revision\":-1");
    call_ok(client, "{\"op\":\"provider_count\",\"args\":{}}", "\"count\":1");
    call_ok(client, "{\"op\":\"network_cost\",\"args\":{}}", "\"network_cost\"");
    call_ok(client, "{\"op\":\"upload_policy\",\"args\":{}}", "\"upload_policy\"");

    {
        struct progress_state state = {0, 0};
        char *out = NULL;
        int32_t rc = nodestone_client_call(
            client,
            "{\"op\":\"download_files\",\"args\":{\"requests\":[]}}",
            on_progress, NULL, &state, NULL, &out);
        CHECK(rc == 0, "empty download_files with callback succeeds");
        CHECK(state.calls >= 1, "progress callback invoked");
        CHECK(state.terminal_seen == 1,
              "progress stream has exactly one terminal frame");
        nodestone_string_free(out);
    }

    {
        char *out = NULL;
        int32_t rc = nodestone_client_call(client, "{\"op\":\"no_such_op\",\"args\":{}}",
                                     NULL, NULL, NULL, NULL, &out);
        CHECK(rc != 0, "unknown operation returns nonzero");
        CHECK(out != NULL && strstr(out, "\"code\":") != NULL,
              "unknown operation returns JSON error object");
        nodestone_string_free(out);
    }

    nodestone_client_close(client);
    nodestone_client_close(NULL);
    nodestone_cancel_free(NULL);

    if (failures != 0) {
        fprintf(stderr, "%d C smoke check(s) failed\n", failures);
        return 1;
    }
    printf("OK\n");
    return 0;
}
