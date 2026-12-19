/*
 * Nodestone Client SDK — .NET binding smoke test (C ABI 5 / nodestone5).
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 *
 * Exercises everything that does not need the network: load nodestone5,
 * check the ABI version, create and dispose a client, read basic state and
 * verify that operations absent from ABI 5 fail deterministically.
 */

using System;
using System.Collections.Generic;
using System.IO;

namespace Nodestone.Sdk.Smoke
{
    internal static class Program
    {
        private static int Main()
        {
            string root = Path.Combine(Path.GetTempPath(), "nodestone-sdk-smoke-" + Guid.NewGuid().ToString("N"));
            string cache = Path.Combine(root, "cache");
            string download = Path.Combine(root, "download");
            try
            {
                try
                {
                    if (NodestoneSdk.AbiVersion != 5u)
                        throw new InvalidOperationException("Expected C ABI version 5, got " + NodestoneSdk.AbiVersion);
                    if (string.IsNullOrEmpty(NodestoneSdk.SdkVersion))
                        throw new InvalidOperationException("SdkVersion is empty");
                    if (string.IsNullOrEmpty(NodestoneSdk.LibtorrentVersion))
                        throw new InvalidOperationException("LibtorrentVersion is empty");
                }
                catch (Exception ex) when (ex is DllNotFoundException || ex is EntryPointNotFoundException)
                {
                    Console.Error.WriteLine("Native nodestone5 library is not loadable: " + ex.Message);
                    return 2;
                }

                Require(!string.IsNullOrEmpty(NodestoneSdk.NcpVersion), "NcpVersion is empty");
                Require(!string.IsNullOrEmpty(NodestoneSdk.DefaultCompassUrl), "DefaultCompassUrl is empty");
                Require(!string.IsNullOrEmpty(NodestoneSdk.DefaultMetadataBaseUrl), "DefaultMetadataBaseUrl is empty");
                Require(!string.IsNullOrEmpty(
                    NodestoneSdk.NsfidForUrl("https://piston-meta.mojang.com/mc/game/version_manifest_v2.json")),
                    "NsfidForUrl is empty");
                RequireThrows<NodestoneException>(
                    () => NodestoneSdk.NsfidForUrl("not-a-url"), "invalid NsfidForUrl");

                Directory.CreateDirectory(cache);
                Directory.CreateDirectory(download);
                Provider minecraft = Provider.Minecraft();
                if (minecraft.Urls.Count == 0 || minecraft.Urls[0] != "https://compass.nodest.one")
                    throw new InvalidOperationException("Provider.Minecraft() URL changed");

                using (NodestoneClient client = NodestoneClient.Create(
                    minecraft, cache, download, new NodestoneOptions
                    {
                        MaxWebSeedConnections = 7,
                        SourceFilter = SourceFilterMode.OriginOnly,
                    }))
                {
                    Console.WriteLine("ABI version:                " + NodestoneSdk.AbiVersion);
                    Console.WriteLine("SDK version:                " + NodestoneSdk.SdkVersion);
                    Console.WriteLine("libtorrent version:         " + NodestoneSdk.LibtorrentVersion);
                    Console.WriteLine("Local revision:             " + client.LocalRevision);
                    Console.WriteLine("Cache size:                 " + client.CacheSize);
                    Console.WriteLine("Uploaded today:             " + client.UploadedToday);
                    if (client.Providers.Count != 1)
                        throw new InvalidOperationException("Expected one provider, got " + client.Providers.Count);
                    if (client.Providers[0].NamespaceId != "minecraft")
                        throw new InvalidOperationException("Unexpected provider namespace");
                    UploadPolicy policy = client.GetUploadPolicy();
                    NetworkCost cost = client.GetNetworkCost();
                    Console.WriteLine("Upload policy seedOnMetered: " + policy.SeedOnMetered);
                    Console.WriteLine("Network cost:               " + cost.Value);

                    Console.WriteLine("OptionsJson:                " + client.OptionsJson());
                    client.SetOptions(new NodestoneOptions
                    {
                        MaxWebSeedConnections = 3,
                        MaxParallelTorrents = 2,
                        SourceFilter = SourceFilterMode.OriginOnly,
                    });
                    Require(client.OptionsJson().Contains("\"max_web_seed_connections\":3"),
                        "SetOptions did not update max_web_seed_connections");
                    client.Prune();
                    Require(!string.IsNullOrEmpty(client.Diagnostics()), "Diagnostics is empty");
                    UploadLimits limits = client.UploadLimits;
                    Require(limits.RateLimit >= 0, "invalid UploadLimits");
                    client.Shutdown();
                }

                // Double dispose is idempotent; calls after dispose fail deterministically.
                NodestoneClient disposed = NodestoneClient.Create(Provider.Minecraft(), cache, download);
                disposed.Dispose();
                disposed.Dispose();
                RequireThrows<ObjectDisposedException>(() => { var _ = disposed.LocalRevision; }, "use after dispose");
                Console.WriteLine("All smoke checks passed.");
                return 0;
            }
            catch (Exception ex)
            {
                Console.Error.WriteLine("Smoke test failed: " + ex);
                return 1;
            }
            finally
            {
                try { if (Directory.Exists(root)) Directory.Delete(root, true); } catch { }
            }
        }

        private static void RequireThrows<T>(Action action, string label) where T : Exception
        {
            try
            {
                action();
            }
            catch (T)
            {
                return;
            }
            catch (Exception ex)
            {
                throw new InvalidOperationException(label + " threw " + ex.GetType().Name + " instead of " + typeof(T).Name);
            }
            throw new InvalidOperationException(label + " did not throw " + typeof(T).Name);
        }

        private static void Require(bool condition, string message)
        {
            if (!condition)
                throw new InvalidOperationException(message);
        }
    }
}
