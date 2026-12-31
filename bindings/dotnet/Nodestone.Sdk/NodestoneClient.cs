/*
 * Nodestone Client SDK — .NET binding: session client over the C ABI.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

using System;
using System.Collections.Generic;
using System.Globalization;
using System.Runtime.ExceptionServices;
using System.Runtime.InteropServices;
using System.Threading;
using System.Threading.Tasks;

namespace Nodestone
{
    /// <summary>
    /// Managed client over the Nodestone C ABI (<c>nodestone</c>).
    /// Operations are JSON envelopes exchanged over an opaque native handle.
    /// </summary>
    public sealed class NodestoneClient : IDisposable
    {
        /// <summary>Log level 0 (<c>"level_name": "info"</c>) in log JSON.</summary>
        public const int LogInfo = 0;

        /// <summary>Log level 1 (<c>"level_name": "warn"</c>) in log JSON.</summary>
        public const int LogWarning = 1;

        /// <summary>Log level 2 (<c>"level_name": "error"</c>) in log JSON.</summary>
        public const int LogError = 2;

        private static readonly NativeMethods.ProgressCallbackNative s_progressThunk = ProgressThunk;
        private static readonly NativeMethods.LogCallbackNative s_logThunk = PersistentLogThunk;

        static NodestoneClient()
        {
            NodestoneSdk.EnsureCompatibleAbi();
        }

        [ThreadStatic]
        private static CallbackState? t_activeCall;

        private readonly object m_gate = new object();
        private IntPtr m_handle;
        private bool m_disposed;
        private int m_logActive;
        private readonly PersistentLogState m_logState = new PersistentLogState();
        private GCHandle m_logStateHandle;

        private NodestoneClient(IntPtr handle)
        {
            m_handle = handle;
            m_logStateHandle = GCHandle.Alloc(m_logState);
        }

        /// <summary>Creates a client with one provider.</summary>
        public static NodestoneClient Create(
            Provider provider,
            string cacheDir,
            string downloadDir,
            NodestoneOptions? options = null)
        {
            if (provider == null) throw new ArgumentNullException(nameof(provider));
            return Create(new[] { provider }, cacheDir, downloadDir, options);
        }

        /// <summary>Creates a client and opens its native session.</summary>
        public static NodestoneClient Create(
            IEnumerable<Provider> providers,
            string cacheDir,
            string downloadDir,
            NodestoneOptions? options = null)
        {
            if (providers == null) throw new ArgumentNullException(nameof(providers));
            if (cacheDir == null) throw new ArgumentNullException(nameof(cacheDir));
            if (downloadDir == null) throw new ArgumentNullException(nameof(downloadDir));

            List<object?> providerList = new List<object?>();
            foreach (Provider provider in providers)
            {
                if (provider == null) throw new ArgumentException("Provider list contains null.", nameof(providers));
                providerList.Add(ProviderToJson(provider));
            }

            Dictionary<string, object?> config = new Dictionary<string, object?>
            {
                ["cache_dir"] = cacheDir,
                ["download_dir"] = downloadDir,
                ["providers"] = providerList,
            };
            if (options != null) config["options"] = options.ToJsonObject();

            IntPtr configPtr = Utf8Helper.AllocString(Json.Serialize(config));
            IntPtr errorPtr = IntPtr.Zero;
            IntPtr handle;
            try
            {
                handle = NativeMethods.nodestone_client_open(configPtr, out errorPtr);
            }
            finally
            {
                Marshal.FreeHGlobal(configPtr);
            }

            if (handle == IntPtr.Zero)
            {
                string errorJson = errorPtr != IntPtr.Zero ? Utf8Helper.TakeOutputString(errorPtr) : string.Empty;
                if (string.IsNullOrEmpty(errorJson))
                    throw new NodestoneException(ErrorCode.Internal, "Failed to open the native Nodestone session.");
                throw NodestoneException.FromErrorJson(errorJson);
            }
            if (errorPtr != IntPtr.Zero) NativeMethods.nodestone_string_free(errorPtr);
            return new NodestoneClient(handle);
        }

        /// <summary>Frees the native session handle.</summary>
        public void Dispose()
        {
            IntPtr handle = IntPtr.Zero;
            GCHandle logHandle = default(GCHandle);
            lock (m_gate)
            {
                if (m_disposed) return;
                m_disposed = true;
                while (m_logActive > 0) Monitor.Wait(m_gate);
                handle = m_handle;
                m_handle = IntPtr.Zero;
            }
            if (handle != IntPtr.Zero) NativeMethods.nodestone_client_close(handle);
            m_logState.Callback = null;
            logHandle = m_logStateHandle;
            m_logStateHandle = default(GCHandle);
            if (logHandle.IsAllocated) logHandle.Free();
            GC.SuppressFinalize(this);
        }

        ~NodestoneClient()
        {
            IntPtr handle = m_handle;
            m_handle = IntPtr.Zero;
            if (handle != IntPtr.Zero) NativeMethods.nodestone_client_close(handle);
            m_logState.Callback = null;
            GCHandle logHandle = m_logStateHandle;
            m_logStateHandle = default(GCHandle);
            if (logHandle.IsAllocated) logHandle.Free();
        }

        /// <summary>Shuts down the running session.</summary>
        public void Shutdown() => CallRaw("shutdown", null, null, false, null);

        /// <summary>Refreshes the provider manifest and returns the new revision.</summary>
        public long RefreshManifest()
        {
            Dictionary<string, object?> root = Json.ParseObject(CallRaw("refresh_manifest", null, null, false, null));
            return Json.GetInt64(root, "revision");
        }

        /// <summary>The current local manifest revision, or -1 when none is loaded.</summary>
        public long LocalRevision
        {
            get
            {
                Dictionary<string, object?> root = Json.ParseObject(CallRaw("local_revision", null, null, false, null));
                return Json.GetInt64(root, "revision");
            }
        }

        /// <summary>Lists torrents from the current manifest.</summary>
        public IReadOnlyList<TorrentListing> ListTorrents()
        {
            Dictionary<string, object?> root = Json.ParseObject(CallRaw("list_torrents", null, null, false, null));
            List<object?> items = Json.ExpectArray(root.ContainsKey("torrents") ? root["torrents"] : null, "torrents");
            List<TorrentListing> result = new List<TorrentListing>(items.Count);
            foreach (object? item in items)
            {
                Dictionary<string, object?> obj = Json.ExpectObject(item, "torrent listing");
                result.Add(new TorrentListing(
                    Json.GetStringOrEmpty(obj, "namespace"),
                    Json.GetString(obj, "torrenthash"),
                    Json.GetString(obj, "name"),
                    Json.GetString(obj, "delivery_kind"),
                    Json.GetStringOrEmpty(obj, "torrent_url"),
                    Json.GetStringOrEmpty(obj, "magnet"),
                    Json.GetInt64(obj, "total_size")));
            }
            return result.AsReadOnly();
        }

        /// <summary>Updates session options, preserving unset fields.</summary>
        public void SetOptions(NodestoneOptions options)
        {
            if (options == null) throw new ArgumentNullException(nameof(options));
            CallRaw("set_options", options.ToJsonObject(), null, false, null);
        }

        /// <summary>Applies a download rate limit in bytes per second; 0 means unlimited.</summary>
        public void SetDownloadRateLimit(long bytesPerSecond)
        {
            if (bytesPerSecond < 0) throw new ArgumentOutOfRangeException(nameof(bytesPerSecond));
            CallRaw("set_download_rate_limit",
                new Dictionary<string, object?> { ["rate_limit"] = bytesPerSecond }, null, false, null);
        }

        /// <summary>Sets the per-client web-seed connection budget; 0 uses the default of 64.</summary>
        public void SetDownloadThreads(int threads)
        {
            if (threads < 0) throw new ArgumentOutOfRangeException(nameof(threads));
            CallRaw("set_download_threads",
                new Dictionary<string, object?> { ["threads"] = threads }, null, false, null);
        }

        /// <summary>Enables or disables libtorrent peer connections at runtime.</summary>
        public void SetPeersEnabled(bool enabled)
        {
            CallRaw("set_peers_enabled",
                new Dictionary<string, object?> { ["enabled"] = enabled }, null, false, null);
        }

        /// <summary>Enables or disables libtorrent web seeds at runtime.</summary>
        public void SetWebSeedsEnabled(bool enabled)
        {
            CallRaw("set_web_seeds_enabled",
                new Dictionary<string, object?> { ["enabled"] = enabled }, null, false, null);
        }

        /// <summary>Enables or disables tracker announces and scrapes at runtime.</summary>
        public void SetTrackersEnabled(bool enabled)
        {
            CallRaw("set_trackers_enabled",
                new Dictionary<string, object?> { ["enabled"] = enabled }, null, false, null);
        }

        /// <summary>Returns the effective session options as JSON.</summary>
        public string OptionsJson()
        {
            Dictionary<string, object?> root = Json.ParseObject(CallRaw("options_json", null, null, false, null));
            return Json.Serialize(Json.ExpectObject(root["options"], "options"));
        }

        /// <summary>Adds a provider to the live session.</summary>
        public void AddProvider(Provider provider)
        {
            if (provider == null) throw new ArgumentNullException(nameof(provider));
            CallRaw("add_provider", ProviderToJson(provider), null, false, null);
        }

        /// <summary>Lists the providers in the live session.</summary>
        public IReadOnlyList<Provider> Providers
        {
            get
            {
                Dictionary<string, object?> countRoot = Json.ParseObject(CallRaw("provider_count", null, null, false, null));
                int count = Json.GetInt32(countRoot, "count");
                List<Provider> providers = new List<Provider>(count);
                for (int i = 0; i < count; i++)
                {
                    Dictionary<string, object?> args = new Dictionary<string, object?> { ["index"] = i };
                    Dictionary<string, object?> root = Json.ParseObject(CallRaw("provider_at", args, null, false, null));
                    providers.Add(ParseProvider(Json.ExpectObject(root["provider"], "provider")));
                }
                return providers.AsReadOnly();
            }
        }

        /// <summary>Returns one provider's manifest revision.</summary>
        public long ProviderRevision(string namespaceId)
        {
            if (namespaceId == null) throw new ArgumentNullException(nameof(namespaceId));
            Dictionary<string, object?> args = new Dictionary<string, object?> { ["namespace"] = namespaceId };
            Dictionary<string, object?> root = Json.ParseObject(CallRaw("provider_revision", args, null, false, null));
            return Json.GetInt64(root, "revision");
        }

        /// <summary>Resolves an origin URL to its delivery result.</summary>
        public DeliveryResult GetTorrentForUrl(string origUrl)
        {
            if (origUrl == null) throw new ArgumentNullException(nameof(origUrl));
            Dictionary<string, object?> args = new Dictionary<string, object?> { ["orig_url"] = origUrl };
            Dictionary<string, object?> root = Json.ParseObject(CallRaw("get_torrent_for_url", args, null, false, null));
            return ParseDelivery(Json.ExpectObject(root["delivery"], "delivery"));
        }

        /// <summary>Resolves a torrent hash to its delivery result.</summary>
        public DeliveryResult GetTorrent(string torrentHash, string? targetPath = null)
        {
            if (torrentHash == null) throw new ArgumentNullException(nameof(torrentHash));
            Dictionary<string, object?> args = new Dictionary<string, object?> { ["torrenthash"] = torrentHash };
            if (targetPath != null) args["target_path"] = targetPath;
            Dictionary<string, object?> root = Json.ParseObject(CallRaw("get_torrent", args, null, false, null));
            return ParseDelivery(Json.ExpectObject(root["delivery"], "delivery"));
        }

        /// <summary>Resolves the local path for one input; does not download or verify bytes, and a target path only chooses the destination path.</summary>
        public string GetFile(string origUrl, string? targetPath = null)
        {
            if (origUrl == null) throw new ArgumentNullException(nameof(origUrl));
            Dictionary<string, object?> args = new Dictionary<string, object?> { ["nsfid_or_url"] = origUrl };
            if (targetPath != null) args["target_path"] = targetPath;
            Dictionary<string, object?> root = Json.ParseObject(CallRaw("get_file", args, null, false, null));
            return Json.GetString(root, "local_path");
        }

        /// <summary>Resolves multiple inputs to local paths; does not download them.</summary>
        public BatchResult GetFiles(IEnumerable<string> origUrls)
        {
            if (origUrls == null) throw new ArgumentNullException(nameof(origUrls));
            List<object?> urls = new List<object?>();
            foreach (string input in origUrls)
            {
                if (input == null) throw new ArgumentException("Input list contains null.", nameof(origUrls));
                urls.Add(input);
            }
            Dictionary<string, object?> args = new Dictionary<string, object?> { ["inputs"] = urls };
            return ParseBatch(CallRaw("get_files", args, null, true, null));
        }

        /// <summary>Downloads a batch of files.</summary>
        public BatchResult DownloadFiles(
            IEnumerable<FileRequest> requests,
            ProgressCallback? onProgress = null,
            CancellationFlag? cancel = null)
        {
            if (requests == null) throw new ArgumentNullException(nameof(requests));
            List<object?> list = new List<object?>();
            foreach (FileRequest request in requests)
            {
                if (request == null) throw new ArgumentException("Request list contains null.", nameof(requests));
                Dictionary<string, object?> item = new Dictionary<string, object?> { ["nsfid_or_url"] = request.NsfidOrUrl };
                if (request.TargetPath != null) item["target_path"] = request.TargetPath;
                list.Add(item);
            }
            Dictionary<string, object?> args = new Dictionary<string, object?> { ["requests"] = list };
            return ParseBatch(CallRaw("download_files", args, onProgress, true, cancel));
        }

        /// <summary>Fetches a batch of origin URLs.</summary>
        public BatchResult FetchFiles(
            IEnumerable<string> urls,
            ProgressCallback? onProgress = null,
            CancellationFlag? cancel = null)
        {
            if (urls == null) throw new ArgumentNullException(nameof(urls));
            List<object?> list = new List<object?>();
            foreach (string url in urls)
            {
                if (url == null) throw new ArgumentException("URL list contains null.", nameof(urls));
                list.Add(url);
            }
            Dictionary<string, object?> args = new Dictionary<string, object?> { ["urls"] = list };
            return ParseBatch(CallRaw("fetch_files", args, onProgress, true, cancel));
        }

        /// <summary>Seeds a torrent file or hash.</summary>
        public string SeedTorrent(string torrentFile, string? savePath = null, string? contentPath = null)
        {
            if (torrentFile == null) throw new ArgumentNullException(nameof(torrentFile));
            Dictionary<string, object?> args = new Dictionary<string, object?> { ["path"] = torrentFile };
            if (savePath != null) args["save_path"] = savePath;
            if (contentPath != null) args["content_path"] = contentPath;
            Dictionary<string, object?> root = Json.ParseObject(CallRaw("seed_torrent", args, null, false, null));
            return Json.GetString(root, "torrenthash");
        }

        /// <summary>Plans which local files a cached torrent would seed.</summary>
        public SeedPlan PlanSeed(string torrentHash)
        {
            if (torrentHash == null) throw new ArgumentNullException(nameof(torrentHash));
            Dictionary<string, object?> args = new Dictionary<string, object?> { ["torrenthash"] = torrentHash };
            Dictionary<string, object?> root = Json.ParseObject(CallRaw("plan_seed", args, null, false, null));
            return SeedPlan.FromJson(Json.ExpectObject(root["plan"], "plan"));
        }

        /// <summary>Seeds the downloaded files of a cached torrent.</summary>
        public string SeedDownloaded(string torrentHash)
        {
            if (torrentHash == null) throw new ArgumentNullException(nameof(torrentHash));
            Dictionary<string, object?> args = new Dictionary<string, object?> { ["torrenthash"] = torrentHash };
            Dictionary<string, object?> root = Json.ParseObject(CallRaw("seed_downloaded", args, null, false, null));
            return Json.GetString(root, "torrenthash");
        }

        /// <summary>Returns the status of one observed seed.</summary>
        public SeedStatus SeedStatus(string torrentHash)
        {
            if (torrentHash == null) throw new ArgumentNullException(nameof(torrentHash));
            Dictionary<string, object?> root = Json.ParseObject(CallRaw("seed_status", null, null, false, null));
            List<object?> items = Json.ExpectArray(root["seeds"], "seeds");
            foreach (object? item in items)
            {
                Dictionary<string, object?> obj = Json.ExpectObject(item, "seed status");
                if (string.Equals(Json.GetString(obj, "torrenthash"), torrentHash, StringComparison.OrdinalIgnoreCase))
                    return ParseSeedStatus(obj);
            }
            throw new NodestoneException(ErrorCode.TorrentUnavailable, "Torrent is not being seeded.");
        }

        /// <summary>Returns the seed state string for one torrent hash.</summary>
        public string SeedState(string torrentHash)
        {
            if (torrentHash == null) throw new ArgumentNullException(nameof(torrentHash));
            Dictionary<string, object?> args = new Dictionary<string, object?> { ["torrenthash"] = torrentHash };
            Dictionary<string, object?> root = Json.ParseObject(CallRaw("seed_state", args, null, false, null));
            return Json.GetString(root, "state");
        }

        public void PauseSeed(string torrentHash)
        {
            if (torrentHash == null) throw new ArgumentNullException(nameof(torrentHash));
            CallRaw("pause_seed", new Dictionary<string, object?> { ["torrenthash"] = torrentHash }, null, false, null);
        }

        public void ResumeSeed(string torrentHash)
        {
            if (torrentHash == null) throw new ArgumentNullException(nameof(torrentHash));
            CallRaw("resume_seed", new Dictionary<string, object?> { ["torrenthash"] = torrentHash }, null, false, null);
        }

        /// <summary>Serves a seed for up to <paramref name="runForMs"/> milliseconds and returns its status.</summary>
        public SeedStatus ServiceSeed(string torrentHash, int runForMs = 1000)
        {
            if (torrentHash == null) throw new ArgumentNullException(nameof(torrentHash));
            Dictionary<string, object?> args = new Dictionary<string, object?>
            {
                ["torrenthash"] = torrentHash,
                ["run_for_ms"] = runForMs,
            };
            Dictionary<string, object?> root = Json.ParseObject(CallRaw("service_seed", args, null, true, null));
            return ParseSeedStatus(Json.ExpectObject(root["status"], "status"));
        }

        public void StopSeed(string torrentHash)
        {
            if (torrentHash == null) throw new ArgumentNullException(nameof(torrentHash));
            CallRaw("stop_seed", new Dictionary<string, object?> { ["torrenthash"] = torrentHash }, null, false, null);
        }

        // -- async -------------------------------------------------------------
        //
        // The *Async methods run the matching synchronous operation on a
        // thread-pool thread and complete with the same result or exception.
        // Pass a CancellationFlag to cancel the native work; a
        // CancellationToken only prevents an operation from starting.

        /// <summary>Async wrapper for <see cref="RefreshManifest"/>.</summary>
        public Task<long> RefreshManifestAsync(CancellationToken cancellationToken = default)
        {
            return Task.Run(() => RefreshManifest(), cancellationToken);
        }

        /// <summary>Async wrapper for <see cref="GetFile(string, string?)"/>.</summary>
        public Task<string> GetFileAsync(string origUrl, string? targetPath = null,
            CancellationToken cancellationToken = default)
        {
            return Task.Run(() => GetFile(origUrl, targetPath), cancellationToken);
        }

        /// <summary>Async wrapper for <see cref="GetFiles"/>.</summary>
        public Task<BatchResult> GetFilesAsync(IEnumerable<string> origUrls,
            CancellationToken cancellationToken = default)
        {
            return Task.Run(() => GetFiles(origUrls), cancellationToken);
        }

        /// <summary>Async wrapper for <see cref="DownloadFiles"/>.</summary>
        public Task<BatchResult> DownloadFilesAsync(
            IEnumerable<FileRequest> requests,
            ProgressCallback? onProgress = null,
            CancellationFlag? cancel = null,
            CancellationToken cancellationToken = default)
        {
            return Task.Run(() => DownloadFiles(requests, onProgress, cancel), cancellationToken);
        }

        /// <summary>Async wrapper for <see cref="FetchFiles"/>.</summary>
        public Task<BatchResult> FetchFilesAsync(
            IEnumerable<string> urls,
            ProgressCallback? onProgress = null,
            CancellationFlag? cancel = null,
            CancellationToken cancellationToken = default)
        {
            return Task.Run(() => FetchFiles(urls, onProgress, cancel), cancellationToken);
        }

        /// <summary>Async wrapper for <see cref="SeedTorrent"/>.</summary>
        public Task<string> SeedTorrentAsync(string torrentFile, string? savePath = null,
            string? contentPath = null, CancellationToken cancellationToken = default)
        {
            return Task.Run(() => SeedTorrent(torrentFile, savePath, contentPath), cancellationToken);
        }

        /// <summary>Async wrapper for <see cref="SeedDownloaded"/>.</summary>
        public Task<string> SeedDownloadedAsync(string torrentHash,
            CancellationToken cancellationToken = default)
        {
            return Task.Run(() => SeedDownloaded(torrentHash), cancellationToken);
        }

        /// <summary>Async wrapper for <see cref="PlanSeed"/>.</summary>
        public Task<SeedPlan> PlanSeedAsync(string torrentHash,
            CancellationToken cancellationToken = default)
        {
            return Task.Run(() => PlanSeed(torrentHash), cancellationToken);
        }

        /// <summary>Async wrapper for <see cref="SeedStatus"/>.</summary>
        public Task<SeedStatus> SeedStatusAsync(string torrentHash,
            CancellationToken cancellationToken = default)
        {
            return Task.Run(() => SeedStatus(torrentHash), cancellationToken);
        }

        /// <summary>Async wrapper for <see cref="SeedState"/>.</summary>
        public Task<string> SeedStateAsync(string torrentHash,
            CancellationToken cancellationToken = default)
        {
            return Task.Run(() => SeedState(torrentHash), cancellationToken);
        }

        /// <summary>Async wrapper for <see cref="PauseSeed"/>.</summary>
        public Task PauseSeedAsync(string torrentHash, CancellationToken cancellationToken = default)
        {
            return Task.Run(() => PauseSeed(torrentHash), cancellationToken);
        }

        /// <summary>Async wrapper for <see cref="ResumeSeed"/>.</summary>
        public Task ResumeSeedAsync(string torrentHash, CancellationToken cancellationToken = default)
        {
            return Task.Run(() => ResumeSeed(torrentHash), cancellationToken);
        }

        /// <summary>Async wrapper for <see cref="StopSeed"/>.</summary>
        public Task StopSeedAsync(string torrentHash, CancellationToken cancellationToken = default)
        {
            return Task.Run(() => StopSeed(torrentHash), cancellationToken);
        }

        /// <summary>Async wrapper for <see cref="ServiceSeed"/>.</summary>
        public Task<SeedStatus> ServiceSeedAsync(string torrentHash, int runForMs = 1000,
            CancellationToken cancellationToken = default)
        {
            return Task.Run(() => ServiceSeed(torrentHash, runForMs), cancellationToken);
        }

        /// <summary>Async wrapper for <see cref="SeedVersion(string, string?, bool)"/>.</summary>
        public Task<SeedVersionResult> SeedVersionAsync(string versionJson, string? seedDir = null,
            bool fetchMissingMetadata = false, CancellationToken cancellationToken = default)
        {
            return Task.Run(() => SeedVersion(versionJson, seedDir, fetchMissingMetadata),
                cancellationToken);
        }

        /// <summary>
        /// Seeds every file of a Minecraft version. This overload keeps the
        /// historical defaults: <paramref name="fetchMissingMetadata"/> is
        /// <c>false</c> and the core chooses the assets/libraries directories.
        /// </summary>
        public SeedVersionResult SeedVersion(string versionJson, string? seedDir = null, bool fetchMissingMetadata = false)
        {
            return SeedVersion(versionJson, seedDir, null, null, fetchMissingMetadata);
        }

        /// <summary>
        /// Seeds every file of a Minecraft version with explicit asset and
        /// library directories. A null directory leaves that choice to the core.
        /// </summary>
        public SeedVersionResult SeedVersion(
            string versionJson,
            string? seedDir,
            string? assetsDir,
            string? librariesDir,
            bool fetchMissingMetadata = false)
        {
            if (versionJson == null) throw new ArgumentNullException(nameof(versionJson));
            Dictionary<string, object?> args = new Dictionary<string, object?>
            {
                ["version_json"] = versionJson,
                ["fetch_missing_metadata"] = fetchMissingMetadata,
            };
            if (seedDir != null) args["seed_dir"] = seedDir;
            if (assetsDir != null) args["assets_dir"] = assetsDir;
            if (librariesDir != null) args["libraries_dir"] = librariesDir;
            Dictionary<string, object?> root = Json.ParseObject(CallRaw("seed_version", args, null, false, null));
            return new SeedVersionResult(
                Json.GetString(root, "version_id"),
                Json.GetInt32(root, "torrents_added"),
                Json.GetInt32(root, "files_seeded"),
                Json.GetInt32(root, "files_missing"),
                Json.GetInt32(root, "files_unknown"),
                ReadStringArray(root, "torrent_hashes"),
                ReadStringArray(root, "missing"),
                ReadStringArray(root, "unknown"));
        }

        /// <summary>Prunes expired cache entries.</summary>
        public void Prune() => CallRaw("prune", null, null, false, null);

        /// <summary>Returns the cache size in bytes.</summary>
        public long CacheSize
        {
            get
            {
                Dictionary<string, object?> root = Json.ParseObject(CallRaw("cache_size", null, null, false, null));
                return Json.GetInt64(root, "bytes");
            }
        }

        /// <summary>Returns a human-readable diagnostic snapshot.</summary>
        public string Diagnostics()
        {
            Dictionary<string, object?> root = Json.ParseObject(CallRaw("diagnostics", null, null, false, null));
            object? value;
            if (!root.TryGetValue("diagnostics", out value))
                throw new FormatException("Missing JSON field 'diagnostics'.");
            string? text = value as string;
            return text ?? Json.Serialize(value);
        }

        /// <summary>Sets the upload rate and daily quota limits; zero means unlimited.</summary>
        public void SetUploadLimits(UploadLimits limits)
        {
            Dictionary<string, object?> args = new Dictionary<string, object?>
            {
                ["rate_limit"] = limits.RateLimit,
                ["daily_limit"] = limits.DailyLimit,
            };
            CallRaw("set_upload_limits", args, null, false, null);
        }

        /// <summary>Current upload limits.</summary>
        public UploadLimits UploadLimits
        {
            get
            {
                Dictionary<string, object?> root = Json.ParseObject(CallRaw("upload_limits", null, null, false, null));
                Dictionary<string, object?> limits = Json.ExpectObject(root["upload_limits"], "upload_limits");
                return new UploadLimits(
                    Json.GetInt64(limits, "rate_limit"),
                    Json.GetInt64(limits, "daily_limit"));
            }
        }

        /// <summary>Bytes uploaded today.</summary>
        public long UploadedToday
        {
            get
            {
                Dictionary<string, object?> root = Json.ParseObject(CallRaw("uploaded_today", null, null, false, null));
                return Json.GetInt64(root, "bytes");
            }
        }

        /// <summary>Remaining daily upload allowance.</summary>
        public long RemainingDailyUpload
        {
            get
            {
                Dictionary<string, object?> root = Json.ParseObject(CallRaw("remaining_daily_upload", null, null, false, null));
                return Json.GetInt64(root, "bytes");
            }
        }

        /// <summary>Reads the current upload policy.</summary>
        public UploadPolicy GetUploadPolicy()
        {
            Dictionary<string, object?> root = Json.ParseObject(CallRaw("upload_policy", null, null, false, null));
            return UploadPolicy.FromJson(Json.ExpectObject(root["upload_policy"], "upload_policy"));
        }

        /// <summary>Updates the upload policy.</summary>
        public void SetUploadPolicy(UploadPolicy policy)
        {
            if (policy == null) throw new ArgumentNullException(nameof(policy));
            CallRaw("set_upload_policy", policy.ToJsonObject(), null, false, null);
        }

        /// <summary>Reads the detected network cost state.</summary>
        public NetworkCost GetNetworkCost()
        {
            Dictionary<string, object?> root = Json.ParseObject(CallRaw("network_cost", null, null, false, null));
            return new NetworkCost(Json.GetString(root, "network_cost"));
        }

        /// <summary>Overrides the network cost state for the session.</summary>
        public void SetNetworkCost(NetworkCost cost)
        {
            if (cost == null) throw new ArgumentNullException(nameof(cost));
            Dictionary<string, object?> args = new Dictionary<string, object?> { ["network_cost"] = cost.Value };
            CallRaw("set_network_cost", args, null, false, null);
        }

        /// <summary>Callback invoked for native core log events.</summary>
        public delegate void LogCallback(int level, string message);

        /// <summary>
        /// Installs, replaces or removes the persistent log callback. Level
        /// 0=info, 1=warn, 2=error. The callback receives every log event of
        /// this client, including events from operations on other threads, and
        /// may run on any thread that emits a log event. Passing null clears
        /// the registration. Exceptions thrown by the callback on the thread
        /// of an active operation are rethrown after the native call returns;
        /// exceptions on other threads are swallowed.
        /// </summary>
        public void SetLogCallback(LogCallback? callback)
        {
            IntPtr handle;
            lock (m_gate)
            {
                if (m_disposed) throw new ObjectDisposedException(nameof(NodestoneClient));
                handle = m_handle;
                if (handle == IntPtr.Zero)
                    throw new NodestoneException(ErrorCode.NotInitialised, "The native client handle is not initialized.");
                m_logActive++;
            }
            LogCallback? previous = m_logState.Callback;
            try
            {
                m_logState.Callback = callback;
                NativeMethods.nodestone_client_set_log_callback(
                    handle,
                    callback != null ? s_logThunk : null,
                    callback != null ? GCHandle.ToIntPtr(m_logStateHandle) : IntPtr.Zero);
            }
            catch
            {
                m_logState.Callback = previous;
                throw;
            }
            finally
            {
                lock (m_gate)
                {
                    m_logActive--;
                    Monitor.PulseAll(m_gate);
                }
            }
        }

        private string CallRaw(
            string op,
            Dictionary<string, object?>? args,
            ProgressCallback? progress,
            bool passProgress,
            CancellationFlag? cancel)
        {
            lock (m_gate)
            {
                if (m_disposed) throw new ObjectDisposedException(nameof(NodestoneClient));
                IntPtr handle = m_handle;
                if (handle == IntPtr.Zero)
                    throw new NodestoneException(ErrorCode.NotInitialised, "The native client handle is not initialized.");

                bool useProgress = passProgress && progress != null;
                bool usePersistentLog = m_logState.Callback != null;
                CallbackState? state = (useProgress || usePersistentLog)
                    ? new CallbackState { Client = this, Progress = useProgress ? progress : null }
                    : null;
                GCHandle userHandle = default(GCHandle);
                bool userHandleAllocated = false;

                IntPtr cancelHandle = IntPtr.Zero;
                IDisposable? registration = null;
                IntPtr opPtr = IntPtr.Zero;
                bool cancelUsed = cancel != null || useProgress;
                int rc = 0;
                IntPtr outPtr = IntPtr.Zero;
                Exception? callbackError = null;
                CallbackState? previousActive = t_activeCall;

                try
                {
                    if (cancelUsed)
                    {
                        cancelHandle = NativeMethods.nodestone_cancel_new();
                        if (cancelHandle == IntPtr.Zero)
                            throw new NodestoneException(ErrorCode.Internal, "Failed to allocate a cancel handle.");
                        if (state != null) state.CancelHandle = cancelHandle;
                        if (cancel != null) registration = cancel.Register(cancelHandle);
                    }

                    IntPtr user = IntPtr.Zero;
                    if (state != null)
                    {
                        userHandle = GCHandle.Alloc(state);
                        userHandleAllocated = true;
                        user = GCHandle.ToIntPtr(userHandle);
                    }

                    Dictionary<string, object?> envelope = new Dictionary<string, object?>
                    {
                        ["op"] = op,
                        ["schema_version"] = 1,
                    };
                    if (args != null) envelope["args"] = args;
                    opPtr = Utf8Helper.AllocString(Json.Serialize(envelope));

                    t_activeCall = state ?? previousActive;
                    try
                    {
                        rc = NativeMethods.nodestone_client_call(
                            handle,
                            opPtr,
                            useProgress ? s_progressThunk : null,
                            null,
                            user,
                            cancelHandle,
                            out outPtr);
                        callbackError = state?.Exception;
                    }
                    finally
                    {
                        t_activeCall = previousActive;
                    }
                }
                finally
                {
                    if (opPtr != IntPtr.Zero) Marshal.FreeHGlobal(opPtr);
                    if (userHandleAllocated) userHandle.Free();
                    registration?.Dispose();
                    if (cancelHandle != IntPtr.Zero) NativeMethods.nodestone_cancel_free(cancelHandle);
                }

                string outJson = outPtr != IntPtr.Zero ? Utf8Helper.TakeOutputString(outPtr) : string.Empty;
                if (callbackError != null) ExceptionDispatchInfo.Capture(callbackError).Throw();
                // A progress callback that returned false or set Cancel aborts
                // the batch. On short batches (for example an empty fetch) the
                // native call can finish successfully after emitting its final
                // progress frame, before it observes the cancelled handle, so
                // the documented Cancelled result must be surfaced here.
                if (rc == 0 && state != null && state.Stopped)
                    throw new NodestoneException(ErrorCode.Cancelled, "operation cancelled by progress callback");
                if (rc != 0)
                {
                    if (string.IsNullOrEmpty(outJson))
                        throw new NodestoneException((ErrorCode)rc, "Native operation failed.");
                    throw NodestoneException.FromErrorJson(outJson);
                }
                return outJson;
            }
        }

        private static void ProgressThunk(IntPtr user, IntPtr progressJson)
        {
            CallbackState? state = GCHandle.FromIntPtr(user).Target as CallbackState;
            if (state == null || state.Stopped) return;
            try
            {
                Dictionary<string, object?> obj = Json.ParseObject(Utf8Helper.ReadUtf8(progressJson));
                Progress progress = new Progress(
                    Json.GetInt32(obj, "files_done"),
                    Json.GetInt32(obj, "files_total"),
                    Json.GetInt64(obj, "bytes_done"),
                    Json.GetInt64(obj, "bytes_total"),
                    Json.GetStringOrEmpty(obj, "current_nsfid"),
                    Json.GetDouble(obj, "rate"),
                    Json.GetDouble(obj, "upload_rate"),
                    Json.GetDouble(obj, "download_rate"),
                    Json.GetInt32(obj, "num_peers"),
                    Json.GetInt32(obj, "num_seeds"),
                    Json.GetInt32(obj, "torrent_count"),
                    Json.GetInt64(obj, "total_upload"),
                    Json.GetInt64(obj, "total_download"));
                ProgressCallback? callback = state.Progress;
                if (callback == null) return;
                ProgressEventArgs args = new ProgressEventArgs(progress);
                bool keepGoing = callback(state.Client, args);
                if (!keepGoing || args.Cancel)
                {
                    state.Stopped = true;
                    if (state.CancelHandle != IntPtr.Zero) NativeMethods.nodestone_cancel_cancel(state.CancelHandle);
                }
            }
            catch (Exception ex)
            {
                if (state.Exception == null) state.Exception = ex;
                state.Stopped = true;
                if (state.CancelHandle != IntPtr.Zero) NativeMethods.nodestone_cancel_cancel(state.CancelHandle);
            }
        }

        private static void PersistentLogThunk(IntPtr user, IntPtr logJson)
        {
            try
            {
                if (user == IntPtr.Zero) return;
                PersistentLogState? state = GCHandle.FromIntPtr(user).Target as PersistentLogState;
                LogCallback? callback = state?.Callback;
                if (callback == null) return;
                Dictionary<string, object?> obj = Json.ParseObject(Utf8Helper.ReadUtf8(logJson));
                int level = Json.GetInt32(obj, "level");
                string message = Json.GetString(obj, "message");
                callback(level, message);
            }
            catch (Exception ex)
            {
                CallbackState? active = t_activeCall;
                if (active != null && active.Exception == null) active.Exception = ex;
            }
        }

        private sealed class CallbackState
        {
            internal NodestoneClient Client = null!;
            internal ProgressCallback? Progress;
            internal IntPtr CancelHandle;
            internal volatile bool Stopped;
            internal Exception? Exception;
        }

        private sealed class PersistentLogState
        {
            internal volatile LogCallback? Callback;
        }

        private static Dictionary<string, object?> ProviderToJson(Provider provider)
        {
            List<object?> urls = new List<object?>();
            foreach (string url in provider.Urls) urls.Add(url);
            List<object?> keys = new List<object?>();
            foreach (string key in provider.MinisignKeys) keys.Add(key);
            return new Dictionary<string, object?>
            {
                ["namespace"] = provider.NamespaceId,
                ["urls"] = urls,
                ["keys"] = keys,
                ["allow_legacy_signatures"] = provider.AllowLegacySignatures,
            };
        }

        private static Provider ParseProvider(Dictionary<string, object?> obj)
        {
            List<string> urls = new List<string>();
            foreach (object? item in Json.ExpectArray(obj["urls"], "urls"))
            {
                string? url = item as string;
                if (url == null) throw new FormatException("Provider URL must be a string.");
                urls.Add(url);
            }
            List<string> keys = new List<string>();
            foreach (object? item in Json.ExpectArray(obj["keys"], "keys"))
            {
                string? key = item as string;
                if (key == null) throw new FormatException("Provider key must be a string.");
                keys.Add(key);
            }
            bool legacy = obj.ContainsKey("allow_legacy_signatures") && Json.GetBool(obj, "allow_legacy_signatures");
            return new Provider(Json.GetString(obj, "namespace"), urls, keys, legacy);
        }

        private static DeliveryResult ParseDelivery(Dictionary<string, object?> obj)
        {
            string kind = Json.GetString(obj, "kind");
            if (kind == "direct_file")
                return DeliveryResult.FromDirectFile(Json.GetStringOrEmpty(obj, "local_path"));
            if (kind != "torrent")
                throw new FormatException("Unknown delivery kind '" + kind + "'.");

            Dictionary<string, object?> meta = Json.ExpectObject(obj["meta"], "meta");
            List<TorrentFile> files = new List<TorrentFile>();
            foreach (object? item in Json.ExpectArray(meta["files"], "files"))
            {
                Dictionary<string, object?> f = Json.ExpectObject(item, "torrent file");
                files.Add(new TorrentFile(
                    Json.GetInt32(f, "index"),
                    Json.GetInt64(f, "size"),
                    Json.GetBool(f, "pad_file"),
                    Json.GetString(f, "rel_path"),
                    Json.GetStringOrNull(f, "orig_url"),
                    Json.GetStringOrNull(f, "nsfid")));
            }
            TorrentMeta torrent = new TorrentMeta(
                Json.GetString(meta, "torrenthash"),
                Json.GetString(meta, "name"),
                Json.GetString(meta, "torrent_file"),
                Json.GetString(meta, "delivery_kind"),
                Json.GetInt32(meta, "file_count"),
                Json.GetInt32(meta, "real_file_count"),
                Json.GetInt64(meta, "total_size"),
                Json.GetBool(meta, "from_cache"),
                files.ToArray());
            return DeliveryResult.FromTorrent(torrent);
        }

        private static BatchResult ParseBatch(string json)
        {
            Dictionary<string, object?> root = Json.ParseObject(json);
            List<FileResult> files = new List<FileResult>();
            Dictionary<string, ErrorCode> failures = new Dictionary<string, ErrorCode>();
            foreach (object? item in Json.ExpectArray(root["results"], "results"))
            {
                Dictionary<string, object?> obj = Json.ExpectObject(item, "result");
                bool ok = Json.GetBool(obj, "ok");
                if (ok)
                {
                    files.Add(new FileResult(
                        Json.GetString(obj, "nsfid"),
                        Json.GetString(obj, "local_path"),
                        Json.GetStringOrEmpty(obj, "orig_url"),
                        Json.GetStringOrEmpty(obj, "torrenthash")));
                }
                else
                {
                    string key = Json.GetStringOrEmpty(obj, "nsfid_or_url");
                    if (string.IsNullOrEmpty(key)) key = Json.GetStringOrEmpty(obj, "input");
                    long numeric = Json.GetInt64(obj, "code");
                    failures[key] = (ErrorCode)numeric;
                }
            }
            return new BatchResult(
                files,
                failures,
                Json.GetInt32(root, "files_verified"),
                Json.GetInt32(root, "files_unverifiable"));
        }

        private static SeedStatus ParseSeedStatus(Dictionary<string, object?> obj)
        {
            return new SeedStatus(
                Json.GetString(obj, "torrenthash"),
                Json.GetString(obj, "name"),
                Json.GetString(obj, "state"),
                (float)Json.GetDouble(obj, "progress"),
                Json.GetInt64(obj, "total_size"),
                Json.GetInt64(obj, "total_done"),
                Json.GetInt64(obj, "total_upload"),
                Json.GetInt64(obj, "total_download"),
                Json.GetDouble(obj, "upload_rate"),
                Json.GetDouble(obj, "download_rate"),
                Json.GetInt32(obj, "num_peers"),
                Json.GetInt32(obj, "num_seeds"),
                Json.GetInt32(obj, "num_complete"));
        }

        private static string[] ReadStringArray(Dictionary<string, object?> obj, string key)
        {
            List<string> list = new List<string>();
            foreach (object? item in Json.ExpectArray(obj[key], key))
            {
                string? text = item as string;
                if (text == null) throw new FormatException("JSON field '" + key + "' must contain strings.");
                list.Add(text);
            }
            return list.ToArray();
        }
    }
}
