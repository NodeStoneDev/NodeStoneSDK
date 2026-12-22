/*
 * Nodestone Client SDK — .NET binding: delivery results.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

using System;

namespace Nodestone
{
    /// <summary>
    /// What a manifest entry resolved to: a torrent or a single raw file.
    /// </summary>
    /// <remarks>
    /// A manifest entry names either a BitTorrent v2 torrent or one raw file, so
    /// a lookup is a tagged union. Decoded from the <c>delivery</c> object of
    /// <c>get_torrent</c> / <c>get_torrent_for_url</c>, tagged by its
    /// <c>kind</c> field.
    /// </remarks>
    public sealed class DeliveryResult
    {
        private DeliveryResult(DeliveryKind kind, TorrentMeta? torrent, string? localPath)
        {
            Kind = kind;
            Torrent = torrent;
            LocalPath = localPath;
        }

        /// <summary>Which member of the union is populated.</summary>
        public DeliveryKind Kind { get; }

        /// <summary>
        /// The resolved torrent. Non-null exactly when
        /// <see cref="Kind"/> is <see cref="DeliveryKind.Torrent"/>.
        /// </summary>
        public TorrentMeta? Torrent { get; }

        /// <summary>
        /// The local path of the single delivered file. Non-null exactly when
        /// <see cref="Kind"/> is <see cref="DeliveryKind.DirectFile"/>.
        /// </summary>
        public string? LocalPath { get; }

        /// <summary>Creates a torrent-typed result.</summary>
        /// <param name="torrent">The resolved torrent.</param>
        public static DeliveryResult FromTorrent(TorrentMeta torrent)
        {
            if (torrent == null) throw new ArgumentNullException(nameof(torrent));
            return new DeliveryResult(DeliveryKind.Torrent, torrent, null);
        }

        /// <summary>Creates a direct-file-typed result.</summary>
        /// <param name="localPath">The local path of the delivered file.</param>
        public static DeliveryResult FromDirectFile(string localPath)
        {
            if (localPath == null) throw new ArgumentNullException(nameof(localPath));
            return new DeliveryResult(DeliveryKind.DirectFile, null, localPath);
        }
    }

    /// <summary>Which member of <see cref="DeliveryResult"/> is populated.</summary>
    public enum DeliveryKind
    {
        /// <summary>The entry is a torrent; use <see cref="DeliveryResult.Torrent"/>.</summary>
        Torrent = 0,

        /// <summary>The entry is a single file; <see cref="DeliveryResult.LocalPath"/> is ready to use.</summary>
        DirectFile = 1,
    }
}
