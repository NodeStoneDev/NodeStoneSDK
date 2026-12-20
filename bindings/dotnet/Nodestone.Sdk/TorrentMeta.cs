/*
 * Nodestone Client SDK — .NET binding: resolved torrent metadata.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

using System;

namespace Nodestone
{
    /// <summary>
    /// Description of a torrent the SDK resolved from <c>latest.json</c>.
    /// </summary>
    /// <remarks>
    /// The torrent itself already lives in the SDK's store; the launcher never
    /// has to parse a .torrent file or build magnet links. Decoded from the
    /// <c>meta</c> object of a delivery result, including the per-file listing.
    /// </remarks>
    public sealed class TorrentMeta
    {
        /// <summary>Creates a torrent description.</summary>
        /// <param name="torrentHash">64 lowercase hex characters: the BitTorrent v2 info-hash.</param>
        /// <param name="name"><c>info["name"]</c>.</param>
        /// <param name="torrentFilePath">Local path of the .torrent file, possibly empty.</param>
        /// <param name="deliveryKind">How the torrent was obtained.</param>
        /// <param name="fileCount">Number of files in the expanded file tree.</param>
        /// <param name="realFileCount">Number of files carrying payload.</param>
        /// <param name="totalSize">Sum of all file sizes, in bytes.</param>
        /// <param name="fromCache">True when the torrent is already expanded locally.</param>
        /// <param name="files">The expanded file listing; empty when unavailable.</param>
        public TorrentMeta(
            string torrentHash,
            string name,
            string torrentFilePath,
            string deliveryKind,
            int fileCount,
            int realFileCount,
            long totalSize,
            bool fromCache,
            TorrentFile[] files)
        {
            TorrentHash = torrentHash;
            Name = name;
            TorrentFilePath = torrentFilePath;
            DeliveryKind = deliveryKind;
            FileCount = fileCount;
            RealFileCount = realFileCount;
            TotalSize = totalSize;
            FromCache = fromCache;
            Files = files ?? Array.Empty<TorrentFile>();
        }

        /// <summary>64 lowercase hex characters: the BitTorrent v2 info-hash.</summary>
        public string TorrentHash { get; }

        /// <summary><c>info["name"]</c>, e.g. <c>minecraft-1.21-full</c>.</summary>
        public string Name { get; }

        /// <summary>
        /// Local path of the .torrent file, if the delivery carried one;
        /// otherwise an empty string.
        /// </summary>
        public string TorrentFilePath { get; }

        /// <summary>
        /// How the torrent was obtained: <c>integrated</c>, <c>url</c>,
        /// <c>magnetic</c> or <c>cache</c>.
        /// </summary>
        public string DeliveryKind { get; }

        /// <summary>Number of files in the expanded file tree (including padding files).</summary>
        public int FileCount { get; }

        /// <summary>Number of files that carry payload, i.e. excluding padding files.</summary>
        public int RealFileCount { get; }

        /// <summary>Sum of all file sizes, in bytes.</summary>
        public long TotalSize { get; }

        /// <summary>True when the torrent is already present locally and expanded.</summary>
        public bool FromCache { get; }

        /// <summary>
        /// The expanded file listing. Empty when the SDK could not read the
        /// .torrent back — the listing is a convenience, and a truncated listing
        /// does not fail a lookup that otherwise succeeded.
        /// </summary>
        public TorrentFile[] Files { get; }
    }
}
