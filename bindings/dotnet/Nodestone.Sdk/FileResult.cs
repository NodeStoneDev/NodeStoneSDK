/*
 * Nodestone Client SDK — .NET binding: one successfully delivered file.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

namespace Nodestone
{
    /// <summary>One successfully delivered file.</summary>
    /// <remarks>
    /// Mirrors the C ABI's <c>NodestoneFileResult</c>. The C struct's strings are
    /// owned by the enclosing batch and freed by <c>nodestone_batch_result_free()</c>;
    /// here they have been copied into managed strings before that free ran.
    /// </remarks>
    public sealed class FileResult
    {
        /// <summary>Creates a result entry.</summary>
        /// <param name="nsfid">The NSFID this file was requested under.</param>
        /// <param name="localPath">Local path holding the requested bytes.</param>
        /// <param name="origUrl">The Mojang-original URL this file was published at.</param>
        /// <param name="torrentHash">The torrent the file came from, if it came from one.</param>
        public FileResult(string nsfid, string localPath, string origUrl, string torrentHash)
        {
            Nsfid = nsfid;
            LocalPath = localPath;
            OrigUrl = origUrl;
            TorrentHash = torrentHash;
        }

        /// <summary>The NSFID this file was requested under.</summary>
        public string Nsfid { get; }

        /// <summary>Local path holding the requested bytes.</summary>
        public string LocalPath { get; }

        /// <summary>The Mojang-original URL this file was published at.</summary>
        public string OrigUrl { get; }

        /// <summary>The torrent the file came from, if it came from one.</summary>
        public string TorrentHash { get; }
    }
}
