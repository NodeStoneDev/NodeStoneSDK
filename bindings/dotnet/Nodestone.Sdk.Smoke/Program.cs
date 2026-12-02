/*
 * Nodestone Client SDK — .NET binding smoke test.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 *
 * Exercises everything that does not need the network:
 *
 *   1. load the native `nodestone` library and read the three version strings;
 *   2. create a client backed by a throwaway temp directory;
 *   3. read its local revision (no manifest is cached yet, so -1 or 0);
 *   4. dispose, then dispose again to prove idempotence.
 *
 * Exit codes:
 *   0  everything ran
 *   2  the managed binding is fine but the native library could not be loaded
 *      (expected when only the C# side has been built)
 *   1  a real failure
 */

using System;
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
                    RequireContains(diagnostics, "origin only", "SourceFilter");
                    Console.WriteLine("Options round-trip:         ok");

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
                    what + ": Diagnostics() lacks \"" + needle + "\"" + Environment.NewLine + haystack);
            }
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
