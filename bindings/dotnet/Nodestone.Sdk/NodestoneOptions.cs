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

        /// <summary>
        /// Converts the supported ABI 5 options to the JSON object embedded in
        /// the session configuration. Options that have no ABI 5 field throw
        /// <see cref="NotSupportedException"/> instead of being ignored.
        /// </summary>
        internal Dictionary<string, object?> ToJsonObject()
        {
            RejectUnsupported();
            Dictionary<string, object?> options = new Dictionary<string, object?>();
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
            if (UploadLimits.HasValue)
            {
                Dictionary<string, object?> limits = new Dictionary<string, object?>();
                limits["rate_limit"] = UploadLimits.Value.RateLimit;
                limits["daily_limit"] = UploadLimits.Value.DailyLimit;
                options["upload_limits"] = limits;
            }
            if (UploadPolicy != null) options["upload_policy"] = UploadPolicy.ToJsonObject();
            return options;
        }

        private static void Add(Dictionary<string, object?> options, string key, object? value)
        {
            if (value != null) options[key] = value;
        }

        private void RejectUnsupported()
        {
            Check(ManifestTtlSeconds, nameof(ManifestTtlSeconds));
            Check(ConnectTimeoutSeconds, nameof(ConnectTimeoutSeconds));
            Check(RequestTimeoutSeconds, nameof(RequestTimeoutSeconds));
            Check(MaxManifestBytes, nameof(MaxManifestBytes));
            Check(MaxTorrentBytes, nameof(MaxTorrentBytes));
            Check(MaxSourcesToTry, nameof(MaxSourcesToTry));
            Check(UploadRateLimit, nameof(UploadRateLimit));
            Check(MetadataVerification, nameof(MetadataVerification));
            Check(MetadataBaseUrl, nameof(MetadataBaseUrl));
            Check(MetadataTimeoutSeconds, nameof(MetadataTimeoutSeconds));
            Check(VersionMetadataIds, nameof(VersionMetadataIds));
            Check(WebSeedStallTimeoutSeconds, nameof(WebSeedStallTimeoutSeconds));
            Check(WebSeedStallRateBytes, nameof(WebSeedStallRateBytes));
            Check(WebSeedDwellSeconds, nameof(WebSeedDwellSeconds));
            Check(WebSeedStallLimit, nameof(WebSeedStallLimit));
        }

        private static void Check(object? value, string name)
        {
            if (value != null)
                throw new NotSupportedException(
                    "NodestoneOptions." + name + " has no equivalent in C ABI 5 / nodestone-core 0.5.0-pre.1.");
        }
    }
}
