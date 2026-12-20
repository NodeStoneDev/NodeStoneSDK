/*
 * Nodestone Client SDK — .NET binding: one mapped file inside a torrent.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

namespace Nodestone
{
    /// <summary>One mapped file inside a torrent.</summary>
    /// <remarks>Decoded from a per-file entry in the torrent metadata JSON.</remarks>
    public sealed class TorrentFile
    {
        /// <summary>Creates a file entry.</summary>
        /// <param name="fileIndex">The file's index within the torrent's file tree.</param>
        /// <param name="size">The file's size in bytes.</param>
        /// <param name="padFile">True when this is a BEP 47 padding file.</param>
        /// <param name="relPath"><c>&lt;host&gt;/&lt;sub/path&gt;</c> as the file tree carries it.</param>
        /// <param name="origUrl">The origin URL for the torrent's first scheme, or null.</param>
        /// <param name="nsfid">The <c>url:&lt;Base64&gt;</c> NSFID for that URL, or null.</param>
        public TorrentFile(
            int fileIndex,
            long size,
            bool padFile,
            string relPath,
            string? origUrl,
            string? nsfid)
        {
            FileIndex = fileIndex;
            Size = size;
            PadFile = padFile;
            RelPath = relPath;
            OrigUrl = origUrl;
            Nsfid = nsfid;
        }

        /// <summary>The file's index within the torrent's file tree.</summary>
        public int FileIndex { get; }

        /// <summary>The file's size in bytes.</summary>
        public long Size { get; }

        /// <summary>True when this is a BEP 47 padding file carrying no payload.</summary>
        public bool PadFile { get; }

        /// <summary>
        /// <c>&lt;host&gt;/&lt;sub/path&gt;</c> exactly as the file tree carries it
        /// — this is what the SDK's <c>nsci_cache.rel_path</c> holds and what the
        /// torrent indexes.
        /// </summary>
        public string RelPath { get; }

        /// <summary>The origin URL for the torrent's first scheme, or null.</summary>
        public string? OrigUrl { get; }

        /// <summary>The <c>url:&lt;Base64&gt;</c> NSFID for that URL, or null.</summary>
        public string? Nsfid { get; }
    }
}
