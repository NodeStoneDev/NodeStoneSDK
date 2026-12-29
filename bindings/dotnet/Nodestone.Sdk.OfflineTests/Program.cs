/*
 * Nodestone Client SDK — .NET binding offline consistency/stress tests.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 *
 * Deterministic, network-free tests for the managed SDK over the real
 * nodestone C ABI:
 *   - ABI/version and the offline error-code matrix shared with the Java and
 *     Rust C ABI tests;
 *   - unicode NSFIDs and a large (well above 64 KiB) batch response;
 *   - callback exception isolation, reentrancy and synchronous ordering;
 *   - concurrent calls on one client, parallel independent clients;
 *   - cross-thread cancellation against a local stalling loopback server;
 *   - shutdown racing in-flight calls.
 *
 * Every provider/metadata URL points at loopback (a refused port or a local
 * stalling TCP listener), so no test depends on external services or fragile
 * timing. Run with `dotnet run`; exit code 0 means every check passed.
 */

using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Threading.Tasks;
using System.Net;
using System.Net.Sockets;
using System.Text;
using System.Threading;
using System.Threading.Tasks;
using Nodestone;

namespace Nodestone.Sdk.OfflineTests
{
    internal static class Program
    {
        private const string UrlA = "https://example.invalid/x";
        private static readonly string ZeroHash = new string('0', 64);
        private const string MinisignKey = "RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk";
        private const string LocalCompass = "http://127.0.0.1:1/compass.json";
        private const string LocalMetadata = "http://127.0.0.1:1/metadata/";

        private static int Main(string[] args)
        {
            string root = Path.Combine(
                Path.GetTempPath(), "nodestone-dotnet-offline-" + Guid.NewGuid().ToString("N"));
            int passed = 0;
            int failed = 0;
            try
            {
                Directory.CreateDirectory(root);
                var tests = new (string Name, Action<string> Body)[]
                {
                    ("abi_and_versions", AbiAndVersions),
                    ("offline_error_matrix", OfflineErrorMatrix),
                    ("settings_and_options_matrix", SettingsAndOptionsMatrix),
                    ("unicode_nsfid_and_large_json", UnicodeNsfidAndLargeJson),
                    ("callback_isolation_and_ordering", CallbackIsolationAndOrdering),
                    ("persistent_log_and_seed_overloads", PersistentLogAndSeedOverloads),
                    ("shared_client_concurrency", SharedClientConcurrency),
                    ("multi_client_parallel", MultiClientParallel),
                    ("cross_thread_cancellation", CrossThreadCancellation),
                    ("shutdown_race", ShutdownRace),
                };
                foreach (var test in tests)
                {
                    if (args.Length > 0 && Array.IndexOf(args, test.Name) < 0)
                        continue;
                    string dir = Path.Combine(root, test.Name);
                    Directory.CreateDirectory(dir);
                    Stopwatch sw = Stopwatch.StartNew();
                    try
                    {
                        test.Body(dir);
                        Console.WriteLine($"PASS {test.Name} ({sw.ElapsedMilliseconds} ms)");
                        passed++;
                    }
                    catch (Exception ex)
                    {
                        Console.Error.WriteLine($"FAIL {test.Name} ({sw.ElapsedMilliseconds} ms): {ex}");
                        failed++;
                    }
                }
            }
            finally
            {
                try { Directory.Delete(root, true); } catch { }
            }
            Console.WriteLine($"SUMMARY passed={passed} failed={failed}");
            return failed == 0 ? 0 : 1;
        }

        // ------------------------------------------------------------------
        // Helpers
        // ------------------------------------------------------------------

        private static string ExpectedNsfid(string url)
        {
            // The core canonicalizes a URL before hashing it: non-ASCII UTF-8
            // bytes in the path are percent-encoded with uppercase hex. Build
            // the oracle here independently of NsfidForUrl so a UTF-8 bridge
            // bug cannot hide behind matching corrupted output.
            byte[] bytes = Encoding.UTF8.GetBytes(url);
            StringBuilder canonical = new StringBuilder(bytes.Length + 32);
            foreach (byte b in bytes)
            {
                if (b < 0x80) canonical.Append((char)b);
                else canonical.Append('%').Append(b.ToString("X2", CultureInfo.InvariantCulture));
            }
            return "url:" + Convert.ToBase64String(Encoding.ASCII.GetBytes(canonical.ToString()));
        }

        private static NodestoneOptions OfflineOptions()
        {
            return new NodestoneOptions
            {
                MetadataBaseUrl = LocalMetadata,
                ConnectTimeoutSeconds = 1,
                RequestTimeoutSeconds = 1,
                EnableDht = false,
                EnableLsd = false,
                MaxWebSeedConnections = 7,
            };
        }

        private static NodestoneClient CreateOffline(string dir, NodestoneOptions? options = null, string compass = LocalCompass)
        {
            string cache = Path.Combine(dir, "cache");
            string download = Path.Combine(dir, "download");
            Directory.CreateDirectory(cache);
            Directory.CreateDirectory(download);
            return NodestoneClient.Create(
                new Provider("offline", new[] { compass }, new[] { MinisignKey }),
                cache,
                download,
                options ?? OfflineOptions());
        }

        private static void Require(bool condition, string message)
        {
            if (!condition) throw new Exception("ASSERT " + message);
        }

        private static T Expect<T>(Action action, string label) where T : Exception
        {
            try
            {
                action();
            }
            catch (T ex)
            {
                return ex;
            }
            catch (Exception ex)
            {
                throw new Exception(
                    "ASSERT " + label + ": expected " + typeof(T).Name + " but got " + ex.GetType().Name + ": " + ex.Message, ex);
            }
            throw new Exception("ASSERT " + label + ": expected " + typeof(T).Name + " but no exception was thrown");
        }

        private static NodestoneException ExpectNodestone(ErrorCode expected, Action action, string label)
        {
            NodestoneException error = Expect<NodestoneException>(action, label);
            if (error.Code != expected)
            {
                throw new Exception(
                    "ASSERT " + label + ": expected " + expected + "/" + (int)expected
                    + " but got " + error.Code + "/" + (int)error.Code + " (" + error.Message + ")");
            }
            Require(!string.IsNullOrEmpty(error.Message), label + ": empty error message");
            return error;
        }

        // ------------------------------------------------------------------
        // 1. Cross-language consistency
        // ------------------------------------------------------------------

        private static void AbiAndVersions(string dir)
        {
            Require(NodestoneSdk.AbiVersion == 0u, "AbiVersion must be 0, got " + NodestoneSdk.AbiVersion);
            Require(!string.IsNullOrEmpty(NodestoneSdk.SdkVersion), "SdkVersion is empty");
            Require(!string.IsNullOrEmpty(NodestoneSdk.LibtorrentVersion), "LibtorrentVersion is empty");
            Require(!string.IsNullOrEmpty(NodestoneSdk.NcpVersion), "NcpVersion is empty");
            Require(!string.IsNullOrEmpty(NodestoneSdk.DefaultCompassUrl), "DefaultCompassUrl is empty");
            Require(!string.IsNullOrEmpty(NodestoneSdk.DefaultMetadataBaseUrl), "DefaultMetadataBaseUrl is empty");

            // Numeric error codes are the shared C ABI contract.
            Require((int)ErrorCode.Ok == 0, "ErrorCode.Ok");
            Require((int)ErrorCode.InvalidArgument == 1, "ErrorCode.InvalidArgument");
            Require((int)ErrorCode.NotInitialised == 2, "ErrorCode.NotInitialised");
            Require((int)ErrorCode.SourceUnreachable == 10, "ErrorCode.SourceUnreachable");
            Require((int)ErrorCode.NotFound == 20, "ErrorCode.NotFound");
            Require((int)ErrorCode.TorrentUnavailable == 30, "ErrorCode.TorrentUnavailable");
            Require((int)ErrorCode.Cancelled == 33, "ErrorCode.Cancelled");

            string nsfid = NodestoneSdk.NsfidForUrl(UrlA);
            Require(nsfid == ExpectedNsfid(UrlA), "NsfidForUrl mismatch: " + nsfid);

            NodestoneException bad = ExpectNodestone(
                ErrorCode.InvalidArgument, () => NodestoneSdk.NsfidForUrl("not-a-url"), "NsfidForUrl(not-a-url)");
            Require(!string.IsNullOrEmpty(bad.Phase), "invalid URL error phase is empty");

            // Unicode paths must survive the UTF-8 bridge byte-for-byte.
            string[] unicodeUrls =
            {
                "https://example.invalid/文件/αβ/😀.bin",
                "https://example.invalid/naïve-café-\u00e9.bin",
            };
            foreach (string url in unicodeUrls)
            {
                string expected = ExpectedNsfid(url);
                string actual = NodestoneSdk.NsfidForUrl(url);
                Require(actual == expected, "unicode NsfidForUrl mismatch: " + actual + " vs " + expected);
                Require(actual.IndexOf('\uFFFD') < 0, "unicode NSFID contains U+FFFD");
            }
        }

        private static NodestoneOptions FailFastOptions()
        {
            NodestoneOptions options = OfflineOptions();
            options.FailFast = true;
            return options;
        }

        private static void OfflineErrorMatrix(string dir)
        {
            using NodestoneClient client = CreateOffline(dir, FailFastOptions());

            // The loopback provider refuses immediately; the manifest cannot load.
            ExpectNodestone(ErrorCode.SourceUnreachable, () => client.RefreshManifest(), "refreshManifest(loopback)");
            ExpectNodestone(ErrorCode.SourceUnreachable, () => client.ListTorrents(), "listTorrents(loopback)");
            Require(client.LocalRevision == -1, "localRevision after failed refresh");
            Require(client.ProviderRevision("does-not-exist") == -1, "providerRevision(unknown)");

            // Empty batches complete without needing a manifest.
            BatchResult getEmpty = client.GetFiles(Array.Empty<string>());
            Require(getEmpty.Failures.Count == 0 && getEmpty.Files.Count == 0, "getFiles(empty)");
            BatchResult fetchEmpty = client.FetchFiles(Array.Empty<string>());
            Require(fetchEmpty.Failures.Count == 0, "fetchFiles(empty)");
            BatchResult downloadEmpty = client.DownloadFiles(Array.Empty<FileRequest>());
            Require(downloadEmpty.Failures.Count == 0, "downloadFiles(empty)");
            BatchResult getEmptyAsync = client.GetFilesAsync(Array.Empty<string>())
                .GetAwaiter().GetResult();
            Require(getEmptyAsync.Failures.Count == 0 && getEmptyAsync.Files.Count == 0,
                "getFilesAsync(empty)");
            try
            {
                client.RefreshManifestAsync().GetAwaiter().GetResult();
                throw new Exception("ASSERT refreshManifestAsync: expected SourceUnreachable");
            }
            catch (NodestoneException error)
            {
                Require(error.Code == ErrorCode.SourceUnreachable,
                    "refreshManifestAsync error code: " + error.Code);
            }
            BatchResult fetchEmptyAsync = client.FetchFilesAsync(Array.Empty<string>())
                .GetAwaiter().GetResult();
            Require(fetchEmptyAsync.Failures.Count == 0, "fetchFilesAsync(empty)");
            BatchResult downloadEmptyAsync = client.DownloadFilesAsync(Array.Empty<FileRequest>())
                .GetAwaiter().GetResult();
            Require(downloadEmptyAsync.Failures.Count == 0, "downloadFilesAsync(empty)");
            BatchResult urlBatchAsync = client.GetFilesAsync(new[] { UrlA })
                .GetAwaiter().GetResult();
            Require(urlBatchAsync.Failures.Count == 1, "getFilesAsync(UrlA) failure count");
            Require(urlBatchAsync.Failures.TryGetValue(ExpectedNsfid(UrlA), out ErrorCode asyncUrlCode)
                && asyncUrlCode == ErrorCode.SourceUnreachable,
                "getFilesAsync(UrlA) failure code");
            ExpectNodestone(ErrorCode.InvalidArgument,
                () => client.GetFileAsync("not-a-url").GetAwaiter().GetResult(),
                "getFileAsync(not-a-url)");
            ExpectNodestone(ErrorCode.SourceUnreachable,
                () => client.GetFileAsync(UrlA).GetAwaiter().GetResult(), "getFileAsync(UrlA)");
            ExpectNodestone(ErrorCode.SourceUnreachable,
                () => client.FetchFilesAsync(new[] { UrlA }).GetAwaiter().GetResult(),
                "fetchFilesAsync(UrlA)");
            ExpectNodestone(ErrorCode.SourceUnreachable,
                () => client.DownloadFilesAsync(new[] { new FileRequest(UrlA) })
                    .GetAwaiter().GetResult(), "downloadFilesAsync(UrlA)");
            ExpectNodestone(ErrorCode.NotFound,
                () => client.PlanSeedAsync(ZeroHash).GetAwaiter().GetResult(),
                "planSeedAsync(unknown hash)");
            ExpectNodestone(ErrorCode.NotFound,
                () => client.SeedDownloadedAsync(ZeroHash).GetAwaiter().GetResult(),
                "seedDownloadedAsync(unknown hash)");
            ExpectNodestone(ErrorCode.TorrentUnavailable,
                () => client.SeedStatusAsync(ZeroHash).GetAwaiter().GetResult(),
                "seedStatusAsync(unknown hash)");
            ExpectNodestone(ErrorCode.TorrentUnavailable,
                () => client.SeedStateAsync(ZeroHash).GetAwaiter().GetResult(),
                "seedStateAsync(unknown hash)");
            ExpectNodestone(ErrorCode.TorrentUnavailable,
                () => client.PauseSeedAsync(ZeroHash).GetAwaiter().GetResult(),
                "pauseSeedAsync(unknown hash)");
            ExpectNodestone(ErrorCode.TorrentUnavailable,
                () => client.ResumeSeedAsync(ZeroHash).GetAwaiter().GetResult(),
                "resumeSeedAsync(unknown hash)");
            ExpectNodestone(ErrorCode.TorrentUnavailable,
                () => client.StopSeedAsync(ZeroHash).GetAwaiter().GetResult(),
                "stopSeedAsync(unknown hash)");
            ExpectNodestone(ErrorCode.TorrentUnavailable,
                () => client.ServiceSeedAsync(ZeroHash, 0).GetAwaiter().GetResult(),
                "serviceSeedAsync(unknown hash)");
            ExpectNodestone(ErrorCode.TorrentUnavailable,
                () => client.SeedTorrentAsync(Path.Combine(dir, "missing.torrent"))
                    .GetAwaiter().GetResult(), "seedTorrentAsync(missing file)");
            ExpectNodestone(ErrorCode.InvalidArgument,
                () => client.SeedVersionAsync("{").GetAwaiter().GetResult(),
                "seedVersionAsync(malformed json)");

            // Non-empty non-url batches need a manifest: whole-call failure (10).
            ExpectNodestone(ErrorCode.SourceUnreachable,
                () => client.FetchFiles(new[] { UrlA }), "fetchFiles(UrlA)");
            ExpectNodestone(ErrorCode.SourceUnreachable,
                () => client.DownloadFiles(new[] { new FileRequest(UrlA) }), "downloadFiles(UrlA)");

            // getFiles reports per-input failures in the batch result.
            BatchResult urlBatch = client.GetFiles(new[] { UrlA });
            Require(urlBatch.Failures.Count == 1, "getFiles(UrlA) failure count");
            Require(urlBatch.Failures.TryGetValue(ExpectedNsfid(UrlA), out ErrorCode urlCode)
                && urlCode == ErrorCode.SourceUnreachable,
                "getFiles(UrlA) failure code");
            Require(urlBatch.HasFailures, "getFiles(UrlA) HasFailures");

            // Typed argument validation from the C ABI.
            ExpectNodestone(ErrorCode.InvalidArgument, () => client.GetFile("not-a-url"), "getFile(not-a-url)");
            ExpectNodestone(ErrorCode.InvalidArgument, () => client.GetFile(""), "getFile(empty)");
            ExpectNodestone(ErrorCode.SourceUnreachable, () => client.GetFile(UrlA), "getFile(UrlA)");
            ExpectNodestone(ErrorCode.InvalidArgument, () => client.GetTorrent("not-a-hash"), "getTorrent(not-a-hash)");
            ExpectNodestone(ErrorCode.SourceUnreachable, () => client.GetTorrent(ZeroHash), "getTorrent(zero hash)");
            ExpectNodestone(ErrorCode.InvalidArgument, () => client.GetTorrentForUrl("not-a-url"), "getTorrentForUrl(not-a-url)");
            ExpectNodestone(ErrorCode.SourceUnreachable, () => client.GetTorrentForUrl(UrlA), "getTorrentForUrl(UrlA)");

            // Seeding / version operations on unknown hashes and malformed input.
            ExpectNodestone(ErrorCode.NotFound, () => client.PlanSeed(ZeroHash), "planSeed(unknown hash)");
            ExpectNodestone(ErrorCode.NotFound, () => client.SeedDownloaded(ZeroHash), "seedDownloaded(unknown hash)");
            ExpectNodestone(ErrorCode.TorrentUnavailable, () => client.SeedStatus(ZeroHash), "seedStatus(unknown hash)");
            ExpectNodestone(ErrorCode.TorrentUnavailable, () => client.PauseSeed(ZeroHash), "pauseSeed(unknown hash)");
            ExpectNodestone(ErrorCode.TorrentUnavailable, () => client.ResumeSeed(ZeroHash), "resumeSeed(unknown hash)");
            ExpectNodestone(ErrorCode.TorrentUnavailable, () => client.StopSeed(ZeroHash), "stopSeed(unknown hash)");
            ExpectNodestone(ErrorCode.TorrentUnavailable, () => client.ServiceSeed(ZeroHash, 0), "serviceSeed(unknown hash)");
            ExpectNodestone(ErrorCode.TorrentUnavailable,
                () => client.SeedTorrent(Path.Combine(dir, "missing.torrent")), "seedTorrent(missing file)");
            ExpectNodestone(ErrorCode.InvalidArgument,
                () => client.SeedVersion("{", dir, false), "seedVersion(malformed json)");

            // addProvider: duplicate namespace rejected; a fresh namespace works.
            ExpectNodestone(ErrorCode.InvalidArgument,
                () => client.AddProvider(new Provider(
                    "offline", new[] { "http://127.0.0.1:1/other.json" }, new[] { MinisignKey })),
                "addProvider(duplicate namespace)");
            client.AddProvider(new Provider("extra", new[] { "http://127.0.0.1:1/x" }, new[] { MinisignKey }));
            IReadOnlyList<Provider> providers = client.Providers;
            Require(providers.Count == 2, "provider count after addProvider: " + providers.Count);
            Require(providers[0].NamespaceId == "offline", "provider[0] namespace");
            Require(providers[1].NamespaceId == "extra", "provider[1] namespace");

            // Shutdown is terminal for operations, but Dispose still works.
            client.Shutdown();
            NodestoneException shutDown = ExpectNodestone(
                ErrorCode.NotInitialised, () => client.ListTorrents(), "listTorrents after shutdown");
            Require(shutDown.Message.ToLowerInvariant().Contains("shut down"),
                "shutdown error message should mention shut down: " + shutDown.Message);
            Require(client.LocalRevision == -1, "localRevision after shutdown");
        }

        private static void SettingsAndOptionsMatrix(string dir)
        {
            using NodestoneClient client = CreateOffline(dir);

            string defaults = client.OptionsJson();
            Require(defaults.StartsWith("{", StringComparison.Ordinal) && defaults.EndsWith("}", StringComparison.Ordinal),
                "optionsJson shape");
            Require(defaults.Contains("\"max_web_seed_connections\":7"), "optionsJson default max_web_seed_connections=7");
            Require(client.UploadLimits == UploadLimits.Unlimited, "default upload limits");
            Require(client.UploadedToday == 0, "uploadedToday default");
            Require(client.RemainingDailyUpload == -1, "remainingDailyUpload default");
            string defaultNetworkCost = client.GetNetworkCost().Value;
            Require(defaultNetworkCost == "unknown" || defaultNetworkCost == "unmetered"
                    || defaultNetworkCost == "metered", "default network cost: " + defaultNetworkCost);
            UploadPolicy initialPolicy = client.GetUploadPolicy();
            Require(initialPolicy.SeedOnMetered == false, "default seed_on_metered");
            Require(initialPolicy.UploadWhileDownloading == true, "default upload_while_downloading");
            Require(initialPolicy.DetectNetworkCost == true, "default detect_network_cost");

            client.SetOptions(new NodestoneOptions { MaxWebSeedConnections = 3 });
            Require(client.OptionsJson().Contains("\"max_web_seed_connections\":3"),
                "optionsJson after maxWebSeedConnections=3");
            // .NET validates null at the managed boundary; the native options must not change.
            Expect<ArgumentNullException>(() => client.SetOptions(null!), "SetOptions(null)");
            Require(client.OptionsJson().Contains("\"max_web_seed_connections\":3"),
                "SetOptions(null) changed options");
            Require(client.OptionsJson().Contains("\"enable_trackers\":true"),
                "enable_trackers should default to true");
            client.SetTrackersEnabled(false);
            Require(client.OptionsJson().Contains("\"enable_trackers\":false"),
                "SetTrackersEnabled(false) did not update options");
            client.SetOptions(new NodestoneOptions { EnableTrackers = true });
            Require(client.OptionsJson().Contains("\"enable_trackers\":true"),
                "NodestoneOptions.EnableTrackers did not update options");

            client.SetNetworkCost(new NetworkCost(NetworkCost.Unmetered));
            Require(client.GetNetworkCost().Value == NetworkCost.Unmetered, "networkCost after set");
            // Invalid values are rejected by the managed NetworkCost constructor.
            Expect<ArgumentException>(() => new NetworkCost("bogus"), "new NetworkCost(bogus)");
            Require(client.GetNetworkCost().Value == NetworkCost.Unmetered, "networkCost after rejected set");

            client.SetUploadLimits(new UploadLimits(1024, 4096));
            Require(client.UploadLimits == new UploadLimits(1024, 4096), "uploadLimits after set");
            Require(client.UploadedToday == 0, "uploadedToday after limits");
            Require(client.RemainingDailyUpload == 4096, "remainingDailyUpload after limits");

            client.SetUploadPolicy(new UploadPolicy
            {
                SeedOnMetered = true,
                UploadWhileDownloading = false,
                DetectNetworkCost = false,
            });
            UploadPolicy updated = client.GetUploadPolicy();
            Require(updated.SeedOnMetered == true, "updated policy seedOnMetered");
            Require(updated.UploadWhileDownloading == false, "updated policy uploadWhileDownloading");
            Require(updated.DetectNetworkCost == false, "updated policy detectNetworkCost");
            Require(client.LocalRevision == -1, "client healthy after settings matrix");
        }

        // ------------------------------------------------------------------
        // 2. Unicode and large JSON responses
        // ------------------------------------------------------------------

        private static void UnicodeNsfidAndLargeJson(string dir)
        {
            // Disable automatic manifest refreshes: with the provider
            // unreachable each resolution would otherwise wait out the 1 s
            // connect timeout, which is unnecessary for a pure JSON/UTF-8
            // round-trip check and would make thousands of URLs take hours.
            NodestoneOptions largeOptions = OfflineOptions();
            largeOptions.ManifestTtlSeconds = -1;
            using NodestoneClient client = CreateOffline(dir, largeOptions);

            // 1,200 unicode URLs produce failure keys well above 64 KiB in one
            // response; the dictionary keys must round-trip through UTF-8 JSON.
            const int unicodeCount = 1200;
            const int plainCount = 8000;
            List<string> urls = new List<string>(unicodeCount + plainCount);
            List<string> expectedKeys = new List<string>(unicodeCount + plainCount);
            for (int i = 0; i < unicodeCount; i++)
            {
                string url = "https://example.invalid/文件-" + i + "-αβ-😀.bin";
                urls.Add(url);
                expectedKeys.Add(ExpectedNsfid(url));
            }
            for (int i = 0; i < plainCount; i++)
            {
                string url = "https://example.invalid/file-" + i + ".bin";
                urls.Add(url);
                expectedKeys.Add(ExpectedNsfid(url));
            }
            long keyChars = 0;
            foreach (string key in expectedKeys) keyChars += key.Length;
            Require(keyChars > 256L * 1024L, "test bug: batch keys should exceed 256 KiB");

            Console.WriteLine("INFO unicode_batch_urls=" + urls.Count + " key_chars=" + keyChars);
            Stopwatch sw = Stopwatch.StartNew();
            BatchResult batch = client.GetFiles(urls);
            long elapsedMs = sw.ElapsedMilliseconds;
            Console.WriteLine("INFO unicode_batch_ms=" + elapsedMs + " failures=" + batch.Failures.Count);
            Require(batch.Failures.Count == urls.Count,
                "large batch failure count: expected " + urls.Count + " got " + batch.Failures.Count);
            for (int i = 0; i < urls.Count; i++)
            {
                string key = expectedKeys[i];
                if (!batch.Failures.TryGetValue(key, out ErrorCode code) || code != ErrorCode.NotFound)
                {
                    throw new Exception("ASSERT large batch failure missing/wrong at index " + i + ": " + code);
                }
            }
            foreach (string key in batch.Failures.Keys)
            {
                Require(key.IndexOf('\uFFFD') < 0, "large batch failure key contains U+FFFD");
            }
            Require(elapsedMs < 90000, "large getFiles took too long: " + elapsedMs + " ms");

            // Sample unicode NSFIDs through the binding directly as well.
            for (int i = 0; i < unicodeCount; i += 97)
            {
                Require(NodestoneSdk.NsfidForUrl(urls[i]) == expectedKeys[i],
                    "unicode sample NSFID mismatch at index " + i);
            }

            // Many returned strings and error objects all take the free path.
            for (int i = 0; i < 300; i++)
            {
                Require(NodestoneSdk.NsfidForUrl(UrlA) == ExpectedNsfid(UrlA), "loop NsfidForUrl");
            }
            for (int i = 0; i < 120; i++)
            {
                Require(!string.IsNullOrEmpty(NodestoneSdk.SdkVersion), "loop SdkVersion");
                Require(!string.IsNullOrEmpty(NodestoneSdk.NcpVersion), "loop NcpVersion");
            }
            for (int i = 0; i < 150; i++)
            {
                string json = client.OptionsJson();
                Require(json.StartsWith("{", StringComparison.Ordinal) && json.EndsWith("}", StringComparison.Ordinal),
                    "loop OptionsJson shape");
            }
            for (int i = 0; i < 100; i++)
            {
                Require(client.Diagnostics() != null, "loop Diagnostics");
                Require(client.CacheSize >= 0, "loop CacheSize");
                Require(client.LocalRevision == -1, "loop LocalRevision");
            }
            for (int i = 0; i < 120; i++)
            {
                ExpectNodestone(ErrorCode.InvalidArgument, () => NodestoneSdk.NsfidForUrl("not-a-url"),
                    "loop NsfidForUrl(bad)");
            }
            // A few real network-failure error objects (each waits out the
            // 1-second loopback connect timeout); the bulk of the error-path
            // free checks above use NsfidForUrl so the suite stays fast.
            for (int i = 0; i < 2; i++)
            {
                NodestoneException error = ExpectNodestone(
                    ErrorCode.NotFound, () => client.GetFile(UrlA), "loop GetFile(UrlA)");
                Require(!string.IsNullOrEmpty(error.Message), "loop GetFile(UrlA) message");
            }
            Require(client.LocalRevision == -1, "client healthy after free-path loops");
        }

        // ------------------------------------------------------------------
        // 3. Callback isolation and ordering
        // ------------------------------------------------------------------

        private static void CallbackIsolationAndOrdering(string dir)
        {
            using NodestoneClient client = CreateOffline(dir);

            List<string> logs = new List<string>();
            List<Progress> events = new List<Progress>();
            string[] reentrant = { "" };

            client.SetLogCallback((level, message) =>
            {
                Require(level >= 0 && level <= 2, "unexpected log level " + level);
                Require(!string.IsNullOrEmpty(message), "empty log message");
                Require(message.IndexOf('\uFFFD') < 0, "log message contains U+FFFD: " + message);
                lock (logs) logs.Add(level + ":" + message);
            });

            client.SetOptions(new NodestoneOptions { MaxWebSeedConnections = 4 });
            BatchResult result = client.FetchFiles(Array.Empty<string>(), (sender, e) =>
            {
                Require(ReferenceEquals(sender, client), "progress sender is not the client");
                lock (events) events.Add(e.Progress);
                // Reentrant pure static helpers must not deadlock.
                reentrant[0] = NodestoneSdk.NsfidForUrl(UrlA) + "|" + NodestoneSdk.AbiVersion;
                return true;
            });
            Require(result.Failures.Count == 0, "fetchFiles(empty) failures");
            Require(events.Count > 0, "progress callback was never invoked");
            Progress terminal = events[events.Count - 1];
            Require(terminal.FilesDone == 0, "terminal filesDone");
            Require(terminal.FilesTotal == 0, "terminal filesTotal");
            Require(terminal.BytesDone == 0, "terminal bytesDone");
            Require(terminal.BytesTotal == 0, "terminal bytesTotal");
            Require(reentrant[0] == ExpectedNsfid(UrlA) + "|0", "reentrant static helpers: " + reentrant[0]);

            Require(logs.Count > 0, "log callback was never invoked");
            int optionsIndex = -1;
            int finishedIndex = -1;
            lock (logs)
            {
                for (int i = 0; i < logs.Count; i++)
                {
                    if (logs[i].Contains("options applied") && optionsIndex < 0) optionsIndex = i;
                    if (logs[i].Contains("finished") && finishedIndex < 0) finishedIndex = i;
                }
            }
            Require(optionsIndex >= 0, "missing 'options applied' log");
            Require(finishedIndex >= 0, "missing 'finished' log");
            Require(optionsIndex < finishedIndex, "log events out of call order");

            // Callbacks are synchronous: nothing fires after the call returned.
            int eventCount = events.Count;
            int logCount = logs.Count;
            Thread.Sleep(80);
            Require(events.Count == eventCount, "progress callback fired after return");
            Require(logs.Count == logCount, "log callback fired after return");
            Require(client.OptionsJson().Contains("\"max_web_seed_connections\":4"),
                "optionsJson missing max_web_seed_connections=4");

            // A throwing progress callback surfaces on the caller after the
            // native call unwinds; native state must remain usable.
            InvalidOperationException thrown = Expect<InvalidOperationException>(
                () => client.FetchFiles(Array.Empty<string>(), (sender, e) =>
                {
                    throw new InvalidOperationException("progress-boom");
                }),
                "throwing progress callback");
            Require(thrown.Message == "progress-boom", "progress exception message");
            Require(client.FetchFiles(Array.Empty<string>()).Failures.Count == 0, "fetchFiles(empty) after throw");
            Require(client.LocalRevision == -1, "client healthy after progress throw");

            // Returning false (and setting Cancel) aborts the batch as Cancelled(33).
            ExpectNodestone(ErrorCode.Cancelled,
                () => client.FetchFiles(Array.Empty<string>(), (sender, e) => false),
                "fetchFiles aborted by progress return false");
            ExpectNodestone(ErrorCode.Cancelled,
                () => client.FetchFiles(Array.Empty<string>(), (sender, e) => { e.Cancel = true; return true; }),
                "fetchFiles aborted by ProgressEventArgs.Cancel");
            Require(client.FetchFiles(Array.Empty<string>()).Failures.Count == 0, "fetchFiles(empty) after abort");
            Require(client.LocalRevision == -1, "client healthy after progress abort");

            // A throwing log callback must not corrupt native state: the call's
            // native work completes, the options are applied, and the client
            // stays usable after the callback is replaced. (The .NET binding
            // surfaces the callback exception from the call; Java swallows it.)
            client.SetLogCallback((level, message) =>
            {
                throw new InvalidOperationException("log-boom");
            });
            bool logSurfaced = false;
            try
            {
                client.SetOptions(new NodestoneOptions { MaxWebSeedConnections = 5 });
            }
            catch (InvalidOperationException ex) when (ex.Message == "log-boom")
            {
                logSurfaced = true;
            }
            client.SetLogCallback(null);
            Require(client.OptionsJson().Contains("\"max_web_seed_connections\":5"),
                "logged setOptions did not apply max_web_seed_connections=5");
            Require(client.LocalRevision == -1, "client healthy after log callback throw");
            Console.WriteLine("INFO log_callback_exception_surfaced=" + logSurfaced);

            // Reentrant static helper call from a normal log callback.
            int reentrantAbi = -1;
            List<string> reentrantLogs = new List<string>();
            client.SetLogCallback((level, message) =>
            {
                reentrantAbi = (int)NodestoneSdk.AbiVersion;
                lock (reentrantLogs) reentrantLogs.Add(message);
            });
            client.SetOptions(new NodestoneOptions { MaxWebSeedConnections = 6 });
            Require(reentrantAbi == 0, "log callback reentrant AbiVersion");
            Require(reentrantLogs.Count > 0, "normal log callback was not invoked");
            client.SetLogCallback(null);
            Require(client.OptionsJson().Contains("\"max_web_seed_connections\":6"),
                "optionsJson missing max_web_seed_connections=6");
            client.SetLogCallback(null);
        }

        // ------------------------------------------------------------------
        // 4. Concurrency and cancellation
        // ------------------------------------------------------------------

        private static void PersistentLogAndSeedOverloads(string dir)
        {
            using NodestoneClient client = CreateOffline(dir);
            client.SetNetworkCost(new NetworkCost(NetworkCost.Unmetered));

            List<string> logs = new List<string>();
            List<string> threads = new List<string>();
            client.SetLogCallback((level, message) =>
            {
                Require(level >= 0 && level <= 2, "unexpected log level " + level);
                Require(!string.IsNullOrEmpty(message), "empty log message");
                lock (logs)
                {
                    logs.Add(level + ":" + message);
                    threads.Add(Thread.CurrentThread.Name ?? string.Empty);
                }
            });

            client.SetOptions(new NodestoneOptions { MaxWebSeedConnections = 3 });
            lock (logs)
            {
                Require(logs.Exists(line => line.Contains("options applied")),
                    "persistent callback missed the first call's log event");
                Require(threads.Contains(Thread.CurrentThread.Name ?? string.Empty),
                    "persistent callback did not run on the emitting thread");
            }

            int beforeSecond;
            lock (logs) beforeSecond = logs.Count;
            client.SetOptions(new NodestoneOptions { MaxWebSeedConnections = 4 });
            int optionsApplied = 0;
            lock (logs)
            {
                Require(logs.Count > beforeSecond, "persistent callback stopped after the first call");
                foreach (string line in logs)
                {
                    if (line.Contains("options applied")) optionsApplied++;
                }
                Require(optionsApplied == 2, "expected two non-duplicated options applied events, got " + optionsApplied);
            }

            int beforeWorker;
            lock (logs) beforeWorker = logs.Count;
            lock (threads) threads.Clear();
            Thread worker = new Thread(() => client.SetOptions(new NodestoneOptions { MaxWebSeedConnections = 5 }))
            {
                Name = "nodestone-log-worker",
            };
            worker.Start();
            Require(worker.Join(10000), "worker operation did not finish");
            lock (logs) Require(logs.Count > beforeWorker, "persistent callback missed the worker thread's event");
            lock (threads) Require(threads.Contains("nodestone-log-worker"),
                "worker log event was not delivered on the emitting thread");

            // Replacing the callback stops delivery to the old one and starts
            // delivery to the new one; clearing with null stops delivery.
            List<string> replacement = new List<string>();
            client.SetLogCallback((level, message) =>
            {
                lock (replacement) replacement.Add(message);
            });
            int oldSize;
            lock (logs) oldSize = logs.Count;
            client.SetOptions(new NodestoneOptions { MaxWebSeedConnections = 6 });
            lock (replacement) Require(replacement.Count > 0, "replacement callback received no events");
            lock (logs) Require(logs.Count == oldSize, "old callback still received events after replacement");

            int replacementSize;
            lock (replacement) replacementSize = replacement.Count;
            client.SetLogCallback(null);
            client.SetOptions(new NodestoneOptions { MaxWebSeedConnections = 7 });
            lock (replacement) Require(replacement.Count == replacementSize, "cleared callback still received events");

            // A throwing callback surfaces on the call thread after native work
            // completes, and the client stays usable.
            client.SetLogCallback((level, message) =>
            {
                throw new InvalidOperationException("log-boom");
            });
            InvalidOperationException thrown = Expect<InvalidOperationException>(
                () => client.SetOptions(new NodestoneOptions { MaxWebSeedConnections = 8 }),
                "throwing persistent log callback");
            Require(thrown.Message == "log-boom", "persistent log exception message");
            Require(client.OptionsJson().Contains("\"max_web_seed_connections\":8"),
                "throwing log callback prevented setOptions from applying");
            client.SetLogCallback(null);

            ExpectNodestone(ErrorCode.TorrentUnavailable, () => client.SeedState(ZeroHash),
                "seedState unknown hash");

            string versionDir = Path.Combine(dir, "versions", "1.0");
            Directory.CreateDirectory(versionDir);
            string versionJson = Path.Combine(versionDir, "1.0.json");
            File.WriteAllText(versionJson,
                "{\"id\":\"1.0\",\"downloads\":{\"assetIndex\":{\"id\":\"1.0\","
                + "\"url\":\"https://piston-meta.mojang.com/v1/packages/idx.json\","
                + "\"sha1\":\"1111111111111111111111111111111111111111\",\"size\":5}},"
                + "\"libraries\":[{\"name\":\"fixture:lib:1.0\",\"downloads\":{\"artifact\":{"
                + "\"path\":\"fixture/lib/1.0/lib-1.0.jar\","
                + "\"url\":\"https://libraries.minecraft.net/fixture/lib/1.0/lib-1.0.jar\","
                + "\"sha1\":\"2222222222222222222222222222222222222222\",\"size\":10}}}]}");
            string seedDir = Path.Combine(dir, "seed");
            string assetsDir = Path.Combine(dir, "custom-assets");
            string librariesDir = Path.Combine(dir, "custom-libraries");
            Directory.CreateDirectory(seedDir);
            string indexDir = Path.Combine(assetsDir, "indexes");
            Directory.CreateDirectory(indexDir);
            File.WriteAllText(Path.Combine(indexDir, "1.0.json"),
                "{\"objects\":{\"sound.ogg\":{\"hash\":\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\",\"size\":1}}}");
            Directory.CreateDirectory(librariesDir);

            // With an empty offline manifest nothing can be seeded, but the
            // error reports how many version files were identified: the
            // explicit assets_dir contributes the asset index's one object,
            // while the old overload does not look at custom-assets.
            NodestoneException full = ExpectNodestone(ErrorCode.MetadataUnavailable,
                () => client.SeedVersion(versionJson, seedDir, assetsDir, librariesDir, false),
                "seedVersion with assets/libraries directories");
            Require(full.Message.Contains("2 unknown"), "explicit assets_dir was not used: " + full.Message);
            NodestoneException fourArg = ExpectNodestone(ErrorCode.MetadataUnavailable,
                () => client.SeedVersion(versionJson, seedDir, assetsDir, librariesDir),
                "four-argument seedVersion");
            Require(fourArg.Message.Contains("2 unknown"), "four-argument assets_dir was not used: " + fourArg.Message);
            NodestoneException old = ExpectNodestone(ErrorCode.MetadataUnavailable,
                () => client.SeedVersion(versionJson, seedDir),
                "old seedVersion overload");
            Require(old.Message.Contains("1 unknown"), "old overload unexpectedly used custom-assets: " + old.Message);
        }

        private static void SharedClientConcurrency(string dir)
        {
            using NodestoneClient client = CreateOffline(dir);
            const int workers = 4;
            Task[] tasks = new Task[workers];
            for (int w = 0; w < workers; w++)
            {
                int worker = w;
                tasks[w] = Task.Run(() =>
                {
                    for (int i = 0; i < 5; i++)
                    {
                        Require(client.LocalRevision == -1, "shared LocalRevision");
                        Require(client.OptionsJson().StartsWith("{", StringComparison.Ordinal), "shared OptionsJson");
                        Require(client.ProviderRevision("does-not-exist") == -1, "shared ProviderRevision");
                        Require(client.CacheSize >= 0, "shared CacheSize");
                        Require(client.Diagnostics() != null, "shared Diagnostics");
                        Require(client.UploadedToday == 0, "shared UploadedToday");
                        Require(client.RemainingDailyUpload == -1, "shared RemainingDailyUpload");
                        string sharedNetworkCost = client.GetNetworkCost().Value;
                        Require(sharedNetworkCost == "unknown" || sharedNetworkCost == "unmetered"
                                || sharedNetworkCost == "metered", "shared NetworkCost: " + sharedNetworkCost);
                        Require(client.UploadLimits == UploadLimits.Unlimited, "shared UploadLimits");
                        Require(NodestoneSdk.NsfidForUrl(UrlA) == ExpectedNsfid(UrlA), "shared static NsfidForUrl");
                    }
                    BatchResult batch = client.GetFiles(new[] { UrlA });
                    Require(batch.Failures.Count == 1, "shared GetFiles failure count worker " + worker);
                    Require(batch.Failures.TryGetValue(ExpectedNsfid(UrlA), out ErrorCode code)
                        && code == ErrorCode.SourceUnreachable,
                        "shared GetFiles failure code worker " + worker);
                });
            }
            if (!Task.WaitAll(tasks, TimeSpan.FromSeconds(20)))
                throw new Exception("ASSERT shared client concurrency timed out");
            Require(client.FetchFiles(Array.Empty<string>()).Failures.Count == 0,
                "shared client healthy after concurrent calls");
            Require(client.LocalRevision == -1, "shared client revision after concurrent calls");
        }

        private static void MultiClientParallel(string dir)
        {
            const int workers = 3;
            Task[] tasks = new Task[workers];
            for (int w = 0; w < workers; w++)
            {
                int worker = w;
                tasks[w] = Task.Run(() =>
                {
                    string clientDir = Path.Combine(dir, "client-" + worker);
                    using NodestoneClient client = CreateOffline(clientDir);
                    ExpectNodestone(ErrorCode.SourceUnreachable, () => client.RefreshManifest(),
                        "parallel refresh client " + worker);
                    BatchResult batch = client.GetFiles(new[] { UrlA });
                    Require(batch.Failures.TryGetValue(ExpectedNsfid(UrlA), out ErrorCode code)
                        && code == ErrorCode.SourceUnreachable,
                        "parallel GetFiles client " + worker);
                    Require(client.LocalRevision == -1, "parallel LocalRevision client " + worker);
                    Require(client.FetchFiles(Array.Empty<string>()).Failures.Count == 0,
                        "parallel fetchFiles(empty) client " + worker);
                    Require(client.ProviderRevision("does-not-exist") == -1,
                        "parallel ProviderRevision client " + worker);
                });
            }
            if (!Task.WaitAll(tasks, TimeSpan.FromSeconds(20)))
                throw new Exception("ASSERT multi-client parallel timed out");
        }

        private static void CrossThreadCancellation(string dir)
        {
            using StallServer server = new StallServer();
            NodestoneOptions options = new NodestoneOptions
            {
                MetadataBaseUrl = LocalMetadata,
                ConnectTimeoutSeconds = 5,
                RequestTimeoutSeconds = 5,
                MetadataTimeoutSeconds = 5,
                EnableDht = false,
                EnableLsd = false,
            };
            using NodestoneClient client = CreateOffline(dir, options, server.CompassUrl);

            using CancellationFlag flag = new CancellationFlag();
            Exception? failure = null;
            Task call = Task.Run(() =>
            {
                try
                {
                    client.FetchFiles(new[] { UrlA }, null, flag);
                }
                catch (Exception ex)
                {
                    failure = ex;
                }
            });

            // Wait until the native HTTP request actually reaches the stalling
            // loopback listener, proving cancellation hits an in-flight call.
            Stopwatch wait = Stopwatch.StartNew();
            while (server.Accepted < 1 && wait.ElapsedMilliseconds < 4000)
                Thread.Sleep(5);
            Require(server.Accepted >= 1, "native request never reached the stalling loopback server");

            Stopwatch cancelClock = Stopwatch.StartNew();
            flag.Cancel();
            bool finished = call.Wait(TimeSpan.FromSeconds(5));
            Require(finished, "cancelled FetchFiles did not return promptly");
            Require(cancelClock.ElapsedMilliseconds < 4500, "cancelled FetchFiles was slow: " + cancelClock.ElapsedMilliseconds + " ms");
            Require(failure != null, "cancelled FetchFiles unexpectedly succeeded");
            if (failure == null)
                throw new Exception("cancelled FetchFiles threw no exception");
            NodestoneException cancelled = failure as NodestoneException
                ?? throw new Exception("cancelled FetchFiles threw " + failure.GetType().Name + ": " + failure.Message, failure);
            Require(cancelled.Code == ErrorCode.Cancelled,
                "cancelled FetchFiles code: expected Cancelled/33 got " + cancelled.Code + "/" + (int)cancelled.Code + " (" + cancelled.Message + ")");
            Require(client.LocalRevision == -1, "client healthy after cross-thread cancellation");

            // A pre-cancelled handle aborts before dispatch, and Reset makes the
            // flag reusable for later calls.
            flag.Reset();
            flag.Cancel();
            ExpectNodestone(ErrorCode.Cancelled,
                () => client.FetchFiles(Array.Empty<string>(), null, flag), "pre-cancelled FetchFiles(empty)");
            Require(client.FetchFiles(Array.Empty<string>()).Failures.Count == 0,
                "client healthy after pre-cancelled call");
        }

        private static void ShutdownRace(string dir)
        {
            using NodestoneClient client = CreateOffline(dir);
            ManualResetEventSlim started = new ManualResetEventSlim(false);
            long completed = 0;
            int stop = 0;
            bool sawShutdown = false;
            Exception? workerError = null;
            Task worker = Task.Run(() =>
            {
                started.Set();
                try
                {
                    for (int i = 0; i < 200000; i++)
                    {
                        if (Volatile.Read(ref stop) != 0) break;
                        try
                        {
                            switch (i & 3)
                            {
                                case 0:
                                    Require(client.LocalRevision == -1, "race LocalRevision");
                                    break;
                                case 1:
                                    Require(client.OptionsJson().StartsWith("{", StringComparison.Ordinal), "race OptionsJson");
                                    break;
                                case 2:
                                    Require(client.ProviderRevision("does-not-exist") == -1, "race ProviderRevision");
                                    break;
                                default:
                                    Require(client.CacheSize >= 0, "race CacheSize");
                                    break;
                            }
                            Interlocked.Increment(ref completed);
                        }
                        catch (NodestoneException ex) when (ex.Code == ErrorCode.NotInitialised)
                        {
                            sawShutdown = true;
                            break;
                        }
                    }
                    // Session operations must reject calls after shutdown.
                    if (!sawShutdown)
                    {
                        try
                        {
                            client.ListTorrents();
                            throw new Exception("listTorrents after shutdown unexpectedly succeeded");
                        }
                        catch (NodestoneException ex) when (ex.Code == ErrorCode.NotInitialised)
                        {
                            sawShutdown = true;
                        }
                    }
                }
                catch (Exception ex)
                {
                    workerError = ex;
                }
            });

            Require(started.Wait(TimeSpan.FromSeconds(5)), "shutdown race worker did not start");
            Thread.Sleep(15);
            client.Shutdown();
            Volatile.Write(ref stop, 1);
            Require(worker.Wait(TimeSpan.FromSeconds(5)), "shutdown race worker did not finish");
            if (workerError != null)
                throw new Exception("ASSERT shutdown race worker failed: " + workerError.Message, workerError);
            Require(sawShutdown, "worker never observed shutdown");
            Require(completed >= 1, "worker completed no calls before shutdown");

            ExpectNodestone(ErrorCode.NotInitialised, () => client.ListTorrents(), "listTorrents after shutdown");
            Require(client.LocalRevision == -1, "localRevision after shutdown");
            client.Dispose();
            Expect<ObjectDisposedException>(() => client.OptionsJson(), "OptionsJson after dispose");
        }

        // ------------------------------------------------------------------
        // Local stalling TCP server (loopback only)
        // ------------------------------------------------------------------

        private sealed class StallServer : IDisposable
        {
            private readonly TcpListener m_listener;
            private readonly List<TcpClient> m_clients = new List<TcpClient>();
            private readonly CancellationTokenSource m_cts = new CancellationTokenSource();
            private int m_accepted;

            public int Port { get; }
            public int Accepted => Volatile.Read(ref m_accepted);
            public string CompassUrl => "http://127.0.0.1:" + Port + "/compass.json";

            public StallServer()
            {
                m_listener = new TcpListener(IPAddress.Loopback, 0);
                m_listener.Start();
                Port = ((IPEndPoint)m_listener.LocalEndpoint).Port;
                Task.Run(AcceptLoop);
            }

            private async Task AcceptLoop()
            {
                while (!m_cts.IsCancellationRequested)
                {
                    try
                    {
                        TcpClient client = await m_listener.AcceptTcpClientAsync(m_cts.Token).ConfigureAwait(false);
                        lock (m_clients) m_clients.Add(client);
                        Interlocked.Increment(ref m_accepted);
                        // Hold the socket open without replying so the native
                        // HTTP request stalls until cancelled.
                    }
                    catch (OperationCanceledException) { break; }
                    catch (ObjectDisposedException) { break; }
                    catch (SocketException) { break; }
                }
            }

            public void Dispose()
            {
                m_cts.Cancel();
                try { m_listener.Stop(); } catch { }
                lock (m_clients)
                {
                    foreach (TcpClient client in m_clients)
                    {
                        try { client.Close(); } catch { }
                    }
                    m_clients.Clear();
                }
                m_cts.Dispose();
            }
        }
    }
}
