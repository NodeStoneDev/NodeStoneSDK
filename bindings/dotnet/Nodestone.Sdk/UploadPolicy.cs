/*
 * Nodestone Client SDK — .NET binding: upload policy and network cost.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

using System;
using System.Collections.Generic;

namespace Nodestone
{
    /// <summary>Per-session upload policy. Null members keep the core default.</summary>
    public sealed class UploadPolicy
    {
        public bool? SeedOnMetered { get; set; }
        /// <summary>Whether torrents may upload while still downloading. False hard-blocks piece payload uploads on every network type during an active download on this client; explicit seeding after downloads finish is unaffected.</summary>
        public bool? UploadWhileDownloading { get; set; }
        public bool? DetectNetworkCost { get; set; }

        internal Dictionary<string, object?> ToJsonObject()
        {
            Dictionary<string, object?> obj = new Dictionary<string, object?>();
            if (SeedOnMetered.HasValue) obj["seed_on_metered"] = SeedOnMetered.Value;
            if (UploadWhileDownloading.HasValue) obj["upload_while_downloading"] = UploadWhileDownloading.Value;
            if (DetectNetworkCost.HasValue) obj["detect_network_cost"] = DetectNetworkCost.Value;
            return obj;
        }

        internal static UploadPolicy FromJson(Dictionary<string, object?> obj)
        {
            UploadPolicy policy = new UploadPolicy();
            if (obj.ContainsKey("seed_on_metered")) policy.SeedOnMetered = Json.GetBool(obj, "seed_on_metered");
            if (obj.ContainsKey("upload_while_downloading")) policy.UploadWhileDownloading = Json.GetBool(obj, "upload_while_downloading");
            if (obj.ContainsKey("detect_network_cost")) policy.DetectNetworkCost = Json.GetBool(obj, "detect_network_cost");
            return policy;
        }
    }

    /// <summary>The detected network cost state.</summary>
    public sealed class NetworkCost
    {
        public const string Unknown = "unknown";
        public const string Unmetered = "unmetered";
        public const string Metered = "metered";

        public NetworkCost(string value)
        {
            if (value != Unknown && value != Unmetered && value != Metered)
                throw new ArgumentException("Network cost must be 'unknown', 'unmetered' or 'metered'.", nameof(value));
            Value = value;
        }

        public string Value { get; }

        public override string ToString() => Value;
    }
}
