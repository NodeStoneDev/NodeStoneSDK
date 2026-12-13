/*
 * Nodestone Client SDK — .NET binding smoke test.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 *
 * Exercises everything that does not need the network:
 *
 *   1. load the native `nodestone` library and read the version strings plus the
 *      built-in Compass and metadata endpoints;
 *   2. create a client backed by a throwaway temp directory;
 *   3. read its local revision (no manifest is cached yet, so -1 or 0);
 *   4. round-trip the option surface through SetOptions() / OptionsJson();
 *   5. list the manifest's torrents — the one step that may fetch, so it is
 *      reported as skipped when the endpoint is unreachable;
 *   6. dispose, then dispose again to prove idempotence.
 *
 * Exit codes:
 *   0  everything ran
 *   2  the managed binding is fine but the native library could not be loaded
 *      (expected when only the C# side has been built)
 *   1  a real failure
 */

using System;
using System.Collections.Generic;
using System.IO;
using Nodestone;

namespace Nodestone.Sdk.Smoke
{
    internal static class Program
    {
        private const int ExitOk = 0;
        private const int ExitFailure = 1;
        private const int ExitNativeMissing = 2;

        private static int Main()
        {
            try
            {
                return Run();
            }
            catch (DllNotFoundException exception)
            {
                Console.Error.WriteLine("Native library could not be loaded: " + exception.Message);
                Console.Error.WriteLine(
                    "Place nodestone.dll next to this exe, or set NATIVE_DLL_SEARCH_DIRECTORIES. " +
                    "See bindings/dotnet/README.md.");
                return ExitNativeMissing;
            }
            catch (Exception exception)
            {
                Console.Error.WriteLine("Smoke test failed: " + exception);
                return ExitFailure;
            }
        }

        private static int Run()
        {
            Console.WriteLine("== Nodestone .NET binding smoke test ==");

            // 1. Versions. These touch the native library, so reaching this point
            //    already proves the DllImport names and calling conventions match.
            Console.WriteLine("SDK version:                " + NodestoneSdk.SdkVersion);
            Console.WriteLine("NCP version:                " + NodestoneSdk.NcpVersion);
            Console.WriteLine("libtorrent version:         " + NodestoneSdk.LibtorrentVersion);

            if (string.IsNullOrEmpty(NodestoneSdk.SdkVersion))
                throw new InvalidOperationException("nodestone_sdk_version() returned an empty string.");

            // 2. Create a client in a temp directory. No network: create() only
            //    opens the store and starts the local session.
            string root = CreateScratchDirectory();
            string cacheDir = Path.Combine(root, "cache");
            string downloadDir = Path.Combine(root, "downloads");
            Directory.CreateDirectory(cacheDir);
            Directory.CreateDirectory(downloadDir);
            Console.WriteLine("Scratch directory:          " + root);

            try
            {
                Provider provider = Provider.Minecraft();
                Console.WriteLine("Provider namespace:         " + provider.NamespaceId);
                Console.WriteLine("Provider sources:           " + string.Join(", ", provider.Urls));

                // Non-default options on purpose: each field is marshalled to
                // the native struct individually, and a field that lands in the
                // wrong slot — or is dropped — leaves every other assertion in
                // this file green. Diagnostics() prints the two knobs that
                // decide where bytes come from, so read them back.
                var options = new NodestoneOptions
                {
                    MaxWebSeedConnections = 7,
                    SourceFilter = SourceFilterMode.OriginOnly,
                };

                using (NodestoneClient client = NodestoneClient.Create(provider, cacheDir, downloadDir, options))
                {
                    Console.WriteLine("Local revision (cold):      " + client.LocalRevision);
                    Console.WriteLine("Cache size (bytes):         " + client.CacheSize);

                    // The log sink path: install, then remove. This is the code
                    // path that pins a delegate for native code, so it is worth
                    // exercising even though no diagnostic may be emitted yet.
                    client.SetLogCallback((level, message) =>
                        Console.WriteLine("  [" + level + "] " + message));
                    client.SetLogCallback(null);

                    string diagnostics = client.Diagnostics();
                    Console.WriteLine("Diagnostics length:         " + diagnostics.Length + " chars");

                    RequireContains(diagnostics, "7 connection(s) per torrent", "MaxWebSeedConnections");
                    // OriginOnly is 3 on the wire, and OptionsJson reports the same
                    // numbering, so the document is an independent second opinion on
                    // what the struct actually carried. Asserting the number as well
                    // as the diagnostic text catches a marshaller that sends the C++
                    // enum value 2 instead: that lands on the C side's MirrorOnly,
                    // where the diagnostics would say "mirrors only" — a different
                    // string from the one below.
                    RequireContains(client.OptionsJson(), "\"source_filter\":3",
                        "SourceFilter in OptionsJson");
                    RequireContains(diagnostics, "origin only", "SourceFilter");
                    Console.WriteLine("Options round-trip:         ok");

                    // SetOptions / OptionsJson. The ABI's older knobs have no
                    // "leave it alone" spelling, so this only asserts what the new
                    // ones promise: a property left null keeps the live value
                    // instead of re-applying init()'s default. Two steps are what
                    // makes that visible — install a value, then send an options
                    // object that does not mention it — because a marshaller that
                    // shipped init() defaults instead of the ABI's "unset"
                    // spelling would silently undo the first call.
                    //
                    // MetadataVerification takes the NODESTONE_VERIFY_* values
                    // (1..4), not the C++ enum's 0..3, because 0 is the ABI's
                    // "keep". OptionsJson reports the same numbering, so
                    // VerifyMojang reads back as 2 and VerifyDisabled as 1.
                    client.SetOptions(new NodestoneOptions
                    {
                        MaxWebSeedConnections = 5,
                        MetadataVerification = NodestoneOptions.VerifyMojang,
                        MetadataTimeoutSeconds = 7,
                        WebSeedStallLimit = 11,
                    });
                    string liveOptions = client.OptionsJson();
                    RequireContains(liveOptions, "\"max_web_seed_connections\":5", "SetOptions");
                    RequireContains(liveOptions, "\"metadata_verification\":2", "SetOptions");
                    RequireContains(liveOptions, "\"metadata_timeout_seconds\":7", "SetOptions");
                    RequireContains(liveOptions, "\"web_seed_stall_limit\":11", "SetOptions");
                    Console.WriteLine("OptionsJson:                " + liveOptions.Length + " chars");

                    client.SetOptions(new NodestoneOptions { MaxWebSeedConnections = 6 });
                    string keptOptions = client.OptionsJson();
                    RequireContains(keptOptions, "\"max_web_seed_connections\":6", "SetOptions second call");
                    RequireContains(keptOptions, "\"metadata_verification\":2",
                        "SetOptions keeping MetadataVerification");
                    RequireContains(keptOptions, "\"metadata_timeout_seconds\":7",
                        "SetOptions keeping MetadataTimeoutSeconds");
                    RequireContains(keptOptions, "\"web_seed_stall_limit\":11",
                        "SetOptions keeping WebSeedStallLimit");

                    // VerifyDisabled is 1 on the wire and 1 in the document: it is a
                    // value, not "keep", so the call has to reach the struct as an
                    // explicit 1 — a marshaller that sent 0 would leave the check
                    // running and the rest of the run would be misread.
                    client.SetOptions(new NodestoneOptions
                    {
                        MetadataVerification = NodestoneOptions.VerifyDisabled,
                    });
                    RequireContains(client.OptionsJson(), "\"metadata_verification\":1",
                        "SetOptions disabling MetadataVerification");

                    // metadata_base_url is the one string where "" is meaningful:
                    // NULL keeps, "" resets to each backend's built-in base. Both
                    // spellings are assertions here because a marshaller that
                    // collapsed them would look correct on every other field.
                    client.SetOptions(new NodestoneOptions
                    {
                        MetadataBaseUrl = "https://example.invalid/meta",
                    });
                    RequireContains(client.OptionsJson(), "https://example.invalid/meta",
                        "SetOptions MetadataBaseUrl");
                    client.SetOptions(new NodestoneOptions { MetadataBaseUrl = string.Empty });
                    RequireContains(client.OptionsJson(), "\"metadata_base_url\":\"\"",
                        "SetOptions resetting MetadataBaseUrl");

                    // Array field: null keeps, an empty array clears, a non-empty
                    // one replaces. "Clear" is the case a plain pointer-is-null
                    // marshaller would get wrong in the other direction.
                    client.SetOptions(new NodestoneOptions { VersionMetadataIds = new[] { "1.21.4" } });
                    RequireContains(client.OptionsJson(), "[\"1.21.4\"]", "SetOptions VersionMetadataIds");
                    client.SetOptions(new NodestoneOptions { VersionMetadataIds = new string[0] });
                    RequireContains(client.OptionsJson(), "\"version_metadata_ids\":[]",
                        "SetOptions clearing VersionMetadataIds");

                    // Booleans: false has to reach the struct as NODESTONE_OFF (2),
                    // not 0, because 0 is the "leave it alone" spelling. Mapping
                    // false to 0 would accept the call and silently change nothing.
                    client.SetOptions(new NodestoneOptions { EnableDht = false });
                    RequireContains(client.OptionsJson(), "\"enable_dht\":false",
                        "SetOptions EnableDht = false");
                    client.SetOptions(new NodestoneOptions { EnableDht = true });
                    RequireContains(client.OptionsJson(), "\"enable_dht\":true",
                        "SetOptions EnableDht = true");
                    Console.WriteLine("SetOptions tri-state:       ok");

                    // The older knobs spell "unset" the same way, so setting one of
                    // *those* must leave everything else exactly where it was —
                    // including the values the calls above installed. This is the
                    // case a marshaller that filled the struct from
                    // nodestone_options_init() would fail: each unset knob would
                    // come back as an explicit SDK default instead of "leave alone".
                    string beforeOldKnob = client.OptionsJson();
                    client.SetOptions(new NodestoneOptions { ManifestTtlSeconds = 120 });
                    string afterOldKnob = client.OptionsJson();
                    Require(JsonField(afterOldKnob, "manifest_ttl_seconds") == "120",
                        "SetOptions ManifestTtlSeconds did not take (was "
                        + JsonField(beforeOldKnob, "manifest_ttl_seconds") + ")");
                    foreach (string knob in new[]
                             {
                                 "connect_timeout_seconds", "request_timeout_seconds",
                                 "max_manifest_bytes", "max_torrent_bytes",
                                 "max_sources_to_try", "listen_port_start", "listen_port_end",
                                 "enable_dht", "enable_lsd", "fail_fast", "source_filter",
                                 "max_web_seed_connections", "max_parallel_torrents",
                                 "metadata_verification", "metadata_timeout_seconds",
                                 "web_seed_stall_limit",
                             })
                    {
                        string was = JsonField(beforeOldKnob, knob);
                        string now = JsonField(afterOldKnob, knob);
                        Require(was == now,
                            "SetOptions changed " + knob + " while only ManifestTtlSeconds"
                            + " was set (" + was + " -> " + now + ")");
                    }
                    Console.WriteLine("SetOptions one-knob:        ok");

                    // The two static-storage getters, and the listing that uses
                    // them. DefaultCompassUrl is what Provider.Minecraft() points
                    // at, so a mismatch here means the helper and the getter drifted
                    // apart — which is exactly what the getter exists to prevent.
                    Require(NodestoneSdk.DefaultCompassUrl.StartsWith("http", StringComparison.Ordinal),
                        "DefaultCompassUrl is not an absolute URL ("
                        + NodestoneSdk.DefaultCompassUrl + ")");
                    Require(NodestoneSdk.DefaultMetadataBaseUrl.StartsWith("http",
                            StringComparison.Ordinal),
                        "DefaultMetadataBaseUrl is not an absolute URL ("
                        + NodestoneSdk.DefaultMetadataBaseUrl + ")");
                    Require(provider.Urls.Count > 0 && provider.Urls[0] == NodestoneSdk.DefaultCompassUrl,
                        "Provider.Minecraft() does not use DefaultCompassUrl ("
                        + string.Join(", ", provider.Urls) + ")");
                    Console.WriteLine("Default endpoints:          "
                        + NodestoneSdk.DefaultCompassUrl + " / "
                        + NodestoneSdk.DefaultMetadataBaseUrl);

                    // ListTorrents() reads the manifest, which on a cold cache means
                    // a real fetch: the smoke test must not turn a network hiccup
                    // into a failure, so a rejected fetch is reported as skipped.
                    // What is checked regardless is the shape of each entry, and
                    // that check runs only on entries the manifest actually
                    // produced.
                    try
                    {
                        IReadOnlyList<TorrentListing> listing = client.ListTorrents();
                        foreach (TorrentListing torrent in listing)
                        {
                            Require(torrent.TorrentHash.Length == 64,
                                "ListTorrents: info-hash is not 64 characters ("
                                + torrent.TorrentHash + ")");
                            Require(torrent.TorrentHash.ToLowerInvariant() == torrent.TorrentHash,
                                "ListTorrents: info-hash is not lowercase ("
                                + torrent.TorrentHash + ")");
                            Require(torrent.TotalSize >= -1,
                                "ListTorrents: total size below -1 (" + torrent.TotalSize + ")");
                        }
                        Console.WriteLine("ListTorrents:               "
                            + listing.Count + " torrent(s)");
                    }
                    catch (NodestoneException exception)
                    {
                        // Offline, or the endpoint is unreachable right now. The
                        // call itself is what is on trial here, not the network.
                        Console.WriteLine("ListTorrents:               skipped ("
                            + exception.Code + ")");
                    }

                    // SeedVersion needs a real .minecraft version directory, so
                    // only its argument contract is checked here: rejecting a null
                    // path in managed code is what keeps a launcher bug from
                    // becoming a native NULL dereference.
                    bool refused = false;
                    try
                    {
                        client.SeedVersion(null!);
                    }
                    catch (ArgumentNullException)
                    {
                        refused = true;
                    }
                    Require(refused, "SeedVersion(null) should throw ArgumentNullException");
                    Console.WriteLine("SeedVersion arity:          guarded");

                    client.Shutdown();
                    client.Dispose();
                    // Idempotence: a second dispose must be a no-op, not a
                    // use-after-free.
                    client.Dispose();
                }

                Console.WriteLine("Dispose is idempotent:      ok");
                Console.WriteLine("== smoke test passed ==");
                return ExitOk;
            }
            finally
            {
                TryDelete(root);
            }
        }

        private static void RequireContains(string haystack, string needle, string what)
        {
            if (haystack.IndexOf(needle, StringComparison.Ordinal) < 0)
            {
                throw new InvalidOperationException(
                    what + ": output lacks \"" + needle + "\"" + Environment.NewLine + haystack);
            }
        }

        /// <summary>
        /// Reads one top-level field of the OptionsJson() document as raw text, so
        /// two snapshots can be compared without a JSON parser (the SDK ships no
        /// dependencies, and this test only needs scalars).
        /// </summary>
        private static string JsonField(string json, string key)
        {
            string needle = "\"" + key + "\":";
            int at = json.IndexOf(needle, StringComparison.Ordinal);
            if (at < 0)
            {
                throw new InvalidOperationException(
                    "OptionsJson() lacks \"" + key + "\"" + Environment.NewLine + json);
            }

            int start = at + needle.Length;
            if (start < json.Length && json[start] == '"')
            {
                int close = json.IndexOf('"', start + 1);
                if (close < 0) throw new InvalidOperationException("unterminated string for " + key);
                return json.Substring(start, close - start + 1);
            }

            int end = start;
            while (end < json.Length && json[end] != ',' && json[end] != '}') ++end;
            return json.Substring(start, end - start);
        }

        private static void Require(bool condition, string what)
        {
            if (!condition) throw new InvalidOperationException(what);
        }

        private static void TryDelete(string path)
        {
            try
            {
                if (Directory.Exists(path)) Directory.Delete(path, recursive: true);
            }
            catch (IOException)
            {
                // The session may still hold a file for a moment; leaving a temp
                // directory behind must not fail the test.
            }
            catch (UnauthorizedAccessException)
            {
            }
        }

        /// <summary>
        /// Picks a directory this process can actually write to.
        /// </summary>
        /// <remarks>
        /// <see cref="Path.GetTempPath"/> is normally the right answer, but some
        /// locked-down environments (for example a machine where executables run
        /// from one drive are denied write access to the system temp on another
        /// drive) reject it with <see cref="UnauthorizedAccessException"/>. Rather
        /// than fail the smoke test over local policy, fall back to the directory
        /// the test is already running from, then to the temp root the OS hands
        /// back. The first candidate that accepts a probe directory wins.
        /// </remarks>
        private static string CreateScratchDirectory()
        {
            string candidate = Path.Combine(
                Path.GetTempPath(),
                "nodestone-smoke-" + Guid.NewGuid().ToString("N"));

            string[] bases =
            {
                Path.GetTempPath(),
                AppContext.BaseDirectory,
                Directory.GetCurrentDirectory(),
            };

            for (int i = 0; i < bases.Length; ++i)
            {
                string root = Path.Combine(bases[i], "nodestone-smoke-" + Guid.NewGuid().ToString("N"));
                try
                {
                    Directory.CreateDirectory(root);
                    return root;
                }
                catch (UnauthorizedAccessException)
                {
                    // Try the next base.
                }
                catch (IOException)
                {
                    // Try the next base.
                }
            }

            // Nothing worked: surface the original temp-path exception with the
            // path that failed, which is what a developer needs to see.
            Directory.CreateDirectory(candidate);
            return candidate;
        }
    }
}
