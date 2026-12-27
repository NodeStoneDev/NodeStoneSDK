/*
 * Nodestone Client SDK — .NET binding: session configuration options.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

using System;
using System.Collections.Generic;

namespace Nodestone
{
    /// <summary>
    /// Optional session settings passed to <see cref="NodestoneClient.Create(IEnumerable{Provider}, string, string, NodestoneOptions)"/>.
    /// Every property is nullable; null keeps the native core default.
    /// </summary>
    public sealed class NodestoneOptions
    {
        public const int On = 1;
        public const int Off = 2;
        public const int VerifyDisabled = 1;
        public const int VerifyMojang = 2;
        public const int VerifyBmclapi = 3;
        public const int VerifyAuto = 4;

        public int? ManifestTtlSeconds { get; set; }
        public int? ConnectTimeoutSeconds { get; set; }
        public int? RequestTimeoutSeconds { get; set; }
        public long? MaxManifestBytes { get; set; }
        public long? MaxTorrentBytes { get; set; }
        public int? MaxSourcesToTry { get; set; }
        public int? StallTimeoutSeconds { get; set; }
        public int? MaxParallelTorrents { get; set; }
        public string? SessionStatePath { get; set; }
        public int? ListenPortStart { get; set; }
        public int? ListenPortEnd { get; set; }
        public IList<string>? ExtraTrackers { get; set; }
        public bool? EnableDht { get; set; }
        public bool? EnableLsd { get; set; }
        public int? MaxWebSeedConnections { get; set; }
        /// <summary>Download rate limit in bytes per second for libtorrent peer/web-seed traffic; 0 is unlimited.</summary>
        public long? DownloadRateLimit { get; set; }
        /// <summary>Whether libtorrent peers may connect and be discovered; null keeps the SDK default.</summary>
        public bool? EnablePeers { get; set; }
        /// <summary>Whether libtorrent web seeds may be used; null keeps the SDK default.</summary>
        public bool? EnableWebSeeds { get; set; }
        /// <summary>Whether tracker announces and scrapes are allowed; null keeps the SDK default (enabled).</summary>
        public bool? EnableTrackers { get; set; }
        public SourceFilterMode? SourceFilter { get; set; }
        public int? UploadRateLimit { get; set; }
        public UploadLimits? UploadLimits { get; set; }
        public bool? FailFast { get; set; }
        public string? UserAgent { get; set; }
        public string? ClientId { get; set; }
        public int? MetadataVerification { get; set; }
        public string? MetadataBaseUrl { get; set; }
        public int? MetadataTimeoutSeconds { get; set; }
        public string[]? VersionMetadataIds { get; set; }
        public int? WebSeedStallTimeoutSeconds { get; set; }
        public int? WebSeedStallRateBytes { get; set; }
        public int? WebSeedDwellSeconds { get; set; }
        public int? WebSeedStallLimit { get; set; }
        public UploadPolicy? UploadPolicy { get; set; }
        /// <summary>Proxy mode: auto, disabled or explicit; null keeps the SDK default.</summary>
        public string? ProxyMode { get; set; }
        /// <summary>Explicit proxy URL for explicit mode.</summary>
        public string? ProxyUrl { get; set; }
        /// <summary>Comma-separated no-proxy exemptions, only valid with an explicit proxy.</summary>
        public string? ProxyNoProxy { get; set; }
        /// <summary>Additional PEM root certificate files trusted for HTTPS.</summary>
        public IList<string>? TlsExtraRootCertificates { get; set; }

        /// <summary>Converts options to the JSON object embedded in the session configuration.</summary>
        internal Dictionary<string, object?> ToJsonObject()
        {
            Dictionary<string, object?> options = new Dictionary<string, object?>();
            Add(options, "manifest_ttl_seconds", ManifestTtlSeconds);
            Add(options, "connect_timeout_seconds", ConnectTimeoutSeconds);
            Add(options, "request_timeout_seconds", RequestTimeoutSeconds);
            Add(options, "max_manifest_bytes", MaxManifestBytes);
            Add(options, "max_torrent_bytes", MaxTorrentBytes);
            Add(options, "max_sources_to_try", MaxSourcesToTry);
            Add(options, "enable_dht", EnableDht);
            Add(options, "enable_lsd", EnableLsd);
            Add(options, "fail_fast", FailFast);
            Add(options, "listen_port_start", ListenPortStart);
            Add(options, "listen_port_end", ListenPortEnd);
            if (ExtraTrackers != null)
            {
                List<object?> trackers = new List<object?>();
                foreach (string tracker in ExtraTrackers) trackers.Add(tracker);
                options["extra_trackers"] = trackers;
            }
            Add(options, "user_agent", UserAgent);
            Add(options, "session_state_path", SessionStatePath);
            Add(options, "client_id", ClientId);
            Add(options, "max_web_seed_connections", MaxWebSeedConnections);
            Add(options, "download_rate_limit", DownloadRateLimit);
            Add(options, "enable_peers", EnablePeers);
            Add(options, "enable_web_seeds", EnableWebSeeds);
            Add(options, "enable_trackers", EnableTrackers);
            if (SourceFilter.HasValue)
            {
                switch (SourceFilter.Value)
                {
                    case SourceFilterMode.All: options["source_filter"] = "both"; break;
                    case SourceFilterMode.MirrorsOnly: options["source_filter"] = "mirror"; break;
                    case SourceFilterMode.OriginOnly: options["source_filter"] = "origin"; break;
                    default: throw new NotSupportedException("Unknown SourceFilterMode value.");
                }
            }
            Add(options, "stall_timeout_seconds", StallTimeoutSeconds);
            Add(options, "max_parallel_torrents", MaxParallelTorrents);
            if (UploadLimits.HasValue || UploadRateLimit.HasValue)
            {
                Dictionary<string, object?> limits = new Dictionary<string, object?>();
                limits["rate_limit"] = UploadLimits.HasValue
                    ? UploadLimits.Value.RateLimit
                    : UploadRateLimit.Value;
                limits["daily_limit"] = UploadLimits.HasValue ? UploadLimits.Value.DailyLimit : 0L;
                options["upload_limits"] = limits;
            }
            if (UploadPolicy != null) options["upload_policy"] = UploadPolicy.ToJsonObject();
            Add(options, "metadata_verification", MetadataVerification);
            AddNonEmpty(options, "metadata_base_url", MetadataBaseUrl);
            Add(options, "metadata_timeout_seconds", MetadataTimeoutSeconds);
            if (VersionMetadataIds != null)
            {
                List<object?> ids = new List<object?>();
                foreach (string id in VersionMetadataIds) ids.Add(id);
                options["version_metadata_ids"] = ids;
            }
            Add(options, "web_seed_stall_timeout_seconds", WebSeedStallTimeoutSeconds);
            Add(options, "web_seed_stall_rate_bytes", WebSeedStallRateBytes);
            Add(options, "web_seed_dwell_seconds", WebSeedDwellSeconds);
            Add(options, "web_seed_stall_limit", WebSeedStallLimit);
            if (ProxyMode != null || ProxyUrl != null || ProxyNoProxy != null)
            {
                Dictionary<string, object?> proxy = new Dictionary<string, object?>();
                Add(proxy, "mode", ProxyMode);
                Add(proxy, "url", ProxyUrl);
                Add(proxy, "no_proxy", ProxyNoProxy);
                options["proxy"] = proxy;
            }
            if (TlsExtraRootCertificates != null)
            {
                List<object?> roots = new List<object?>();
                foreach (string path in TlsExtraRootCertificates) roots.Add(path);
                options["tls"] = new Dictionary<string, object?>
                {
                    ["extra_root_certificates"] = roots,
                };
            }
            return options;
        }

        private static void Add(Dictionary<string, object?> options, string key, object? value)
        {
            if (value != null) options[key] = value;
        }

        private static void AddNonEmpty(Dictionary<string, object?> options, string key, string? value)
        {
            if (!string.IsNullOrEmpty(value)) options[key] = value;
        }
    }
}
