/*
 * Nodestone Client SDK — .NET binding: seeding smoke test.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 *
 * The counterpart to Program.cs for the one part of the surface that can be
 * exercised without a network: seeding a torrent whose payload is already on
 * disk. The payload is re-hashed by libtorrent, so reaching "seeding" is itself
 * the proof — that state is only claimed when the bytes match the torrent's
 * own Merkle roots.
 *
 * Usage:
 *   Nodestone.Sdk.SeedingSmoke [fixture-dir]
 *
 * `fixture-dir` defaults to bindings/test-fixtures/seeding relative to the
 * working directory and must contain fixture.torrent, torrenthash.txt and
 * payload/. When it is absent the test prints SKIP and exits 0, so a checkout
 * without the fixture does not fail.
 *
 * Exit codes:
 *   0  the seeding surface behaved as documented (or the fixture was absent)
 *   2  the native library could not be loaded
 *   1  a real failure
 */

using System;
using System.Diagnostics;
using System.IO;
using System.Threading;
using Nodestone;

namespace Nodestone.Sdk.SeedingSmoke
{
    internal static class Program
    {
        private const int ExitOk = 0;
        private const int ExitFailure = 1;
        private const int ExitNativeMissing = 2;

        /// <summary>How long to keep servicing before giving up on reaching "seeding".</summary>
        private static readonly TimeSpan VerifyTimeout = TimeSpan.FromSeconds(60);

        private static int Main(string[] args)
        {
            try
            {
                return Run(args.Length > 0 ? args[0] : Path.Combine(
                    "bindings", "test-fixtures", "seeding"));
            }
            catch (DllNotFoundException exception)
            {
                Console.Error.WriteLine("Native library could not be loaded: " + exception.Message);
                Console.Error.WriteLine(
                    "Place nodestone5.dll next to this exe, or set NATIVE_DLL_SEARCH_DIRECTORIES. " +
                    "See bindings/dotnet/README.md.");
                return ExitNativeMissing;
            }
            catch (Exception exception)
            {
                Console.Error.WriteLine("Seeding smoke test failed: " + exception);
                return ExitFailure;
            }
        }

        private static int Run(string fixtureDir)
        {
            // Full path, not the raw argument: the build assembles this with a
            // ".." in it, and libtorrent's path handling on Windows does not
            // resolve that. The torrent would then load but never re-check the
            // payload, leaving the test in "downloading" until it times out.
            fixtureDir = Path.GetFullPath(fixtureDir);
            string torrentFile = Path.Combine(fixtureDir, "fixture.torrent");
            string payload = Path.Combine(fixtureDir, "payload");
            string expectedHashFile = Path.Combine(fixtureDir, "torrenthash.txt");

            if (!File.Exists(torrentFile) || !Directory.Exists(payload))
            {
                Console.WriteLine("SKIP: no seeding fixture under " + Path.GetFullPath(fixtureDir));
                return ExitOk;
            }

            Console.WriteLine("== Nodestone .NET seeding smoke test ==");
            Console.WriteLine("Fixture:                    " + Path.GetFullPath(fixtureDir));

            string root = CreateScratchDirectory();
            string cacheDir = Path.Combine(root, "cache");
            string downloadDir = Path.Combine(root, "downloads");
            Directory.CreateDirectory(cacheDir);
            Directory.CreateDirectory(downloadDir);

            try
            {
                var options = new NodestoneOptions
                {
                    // Seeding needs a listening socket, not the internet.
                    EnableDht = false,
                    EnableLsd = false,
                };

                using (NodestoneClient client = NodestoneClient.Create(
                    Provider.Minecraft(), cacheDir, downloadDir, options))
                {
                    Exercise(client, torrentFile, payload, expectedHashFile);
                }

                Console.WriteLine("== seeding smoke test passed ==");
                return ExitOk;
            }
            finally
            {
                TryDelete(root);
            }
        }

        private static void Exercise(NodestoneClient client, string torrentFile,
            string payload, string expectedHashFile)
        {
            // A missing .torrent must fail loudly rather than seeding
            // nothing. The core reports it as TorrentUnavailable (30).
            string missing = Path.Combine(Path.GetDirectoryName(torrentFile)!, "does-not-exist.torrent");
            try
            {
                client.SeedTorrent(missing);
                throw new InvalidOperationException("seeding a missing .torrent should have thrown");
            }
            catch (NodestoneException expected)
            {
                Require(
                    expected.Code == ErrorCode.TorrentUnavailable,
                    "missing .torrent should report TorrentUnavailable, got "
                        + expected.Code + ": " + expected.Message);
                Console.WriteLine("Missing .torrent:           " + expected.Code);
            }

            // The contentPath form: the payload is re-seeded from a directory
            // laid out independently of the torrent's own info["name"].
            string hash = client.SeedTorrent(torrentFile, contentPath: payload);

            if (File.Exists(expectedHashFile))
            {
                string expected = File.ReadAllText(expectedHashFile).Trim();
                if (expected.Length > 0)
                {
                    Require(expected == hash,
                        "SeedTorrent returned " + hash + ", fixture says " + expected);
                }
            }
            Console.WriteLine("Torrenthash:                " + hash);

            // serviceSeed advances the torrent and hands back its status; the
            // loop is what a dedicated seeder daemon looks like.
            SeedStatus status = null!;
            Stopwatch clock = Stopwatch.StartNew();
            while (clock.Elapsed < VerifyTimeout)
            {
                status = client.ServiceSeed(hash, 100);
                if (status.State == SeedStatus.StateSeeding
                    || status.State == SeedStatus.StateFinished) break;
            }

            Console.WriteLine("State:                      " + status.State
                + " (" + status.Fraction.ToString("0.000",
                    System.Globalization.CultureInfo.InvariantCulture) + " done)");
            Require(status.State == SeedStatus.StateSeeding
                    || status.State == SeedStatus.StateFinished,
                "the payload never verified; the last state was " + status.State);
            Require(status.TorrentHash == hash,
                "status reported " + status.TorrentHash + " for " + hash);
            Require(status.Progress >= 1.0f,
                "verified torrent reported progress " + status.Progress);
            if (status.State == SeedStatus.StateSeeding)
                Require(status.IsSeeding, "a torrent in state \"seeding\" should report IsSeeding");
            Require(status.TotalSize > 0, "verified torrent reported no size");
            Require(status.TotalDone == status.TotalSize,
                "verified torrent has " + status.TotalDone + " of " + status.TotalSize);
            Console.WriteLine("Total:                      " + status.TotalDone + "/"
                + status.TotalSize + " bytes, " + status.NumPeers + " peers");

            // A plain snapshot read must agree with the serviced one.
            SeedStatus sampled = client.SeedStatus(hash);
            Require(sampled.TorrentHash == hash, "SeedStatus returned a different hash");
            Require(sampled.TotalSize == status.TotalSize, "SeedStatus disagreed on the size");
            Console.WriteLine("SeedStatus:                 agrees with ServiceSeed");

            // The daemon's control surface: none of these may throw for a
            // torrent that is genuinely loaded.
            client.PauseSeed(hash);
            Console.WriteLine("Paused");
            client.PauseSeed(hash);
            Console.WriteLine("Paused again (idempotent)");
            client.ResumeSeed(hash);
            Console.WriteLine("Resumed");
            client.StopSeed(hash);
            Console.WriteLine("Stopped");

            try
            {
                client.SeedStatus(hash);
                throw new InvalidOperationException("SeedStatus after StopSeed should have thrown");
            }
            catch (NodestoneException expected)
            {
                Require(expected.Code == ErrorCode.TorrentUnavailable,
                    "SeedStatus after StopSeed should report TorrentUnavailable, got "
                        + expected.Code);
                Console.WriteLine("SeedStatus after stop:      " + expected.Code);
            }

            // A null argument is a programming error and must be rejected
            // before it reaches native code.
            try
            {
                client.SeedTorrent(null!);
                throw new InvalidOperationException("SeedTorrent(null) should have thrown");
            }
            catch (ArgumentNullException)
            {
                Console.WriteLine("SeedTorrent(null):          ArgumentNullException");
            }
        }

        private static void Require(bool condition, string message)
        {
            if (!condition) throw new InvalidOperationException(message);
        }

        private static void TryDelete(string path)
        {
            try
            {
                if (Directory.Exists(path)) Directory.Delete(path, recursive: true);
            }
            catch (IOException)
            {
                // The session may still hold a file for a moment.
            }
            catch (UnauthorizedAccessException)
            {
            }
        }

        private static string CreateScratchDirectory()
        {
            string[] bases =
            {
                Path.GetTempPath(),
                AppContext.BaseDirectory,
                Directory.GetCurrentDirectory(),
            };

            for (int i = 0; i < bases.Length; ++i)
            {
                string root = Path.Combine(bases[i], "nodestone-seeding-" + Guid.NewGuid().ToString("N"));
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

            // Nothing worked: surface the failure from the temp root, which is
            // the path a developer needs to see.
            string fallback = Path.Combine(
                Path.GetTempPath(), "nodestone-seeding-" + Guid.NewGuid().ToString("N"));
            Directory.CreateDirectory(fallback);
            return fallback;
        }
    }
}
