/*
 * Nodestone Client SDK — .NET binding: one entry of a manifest listing.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

namespace Nodestone
{
    /// <summary>
    /// One torrent the current manifest publishes, as
    /// <see cref="NodestoneClient.ListTorrents"/> reports it.
    /// </summary>
    /// <remarks>
    /// <para>
    /// Mirrors the C ABI's <c>NodestoneTorrentListing</c>. The C struct's strings
    /// are owned by the enclosing listing and freed as a whole by
    /// <c>nodestone_torrent_listing_free()</c>; here they have been copied into
    /// managed strings before that free ran, so this object keeps working after
    /// the call returns and can be handed to another thread.
    /// </para>
    /// <para>
    /// <b>There is nothing to release.</b> Unlike <see cref="SeedVersionResult"/>,
    /// which mirrors a C struct that a ported launcher may still be calling
    /// <c>nodestone_seed_version_result_free()</c> on, this type follows
    /// <see cref="FileResult"/> and <see cref="BatchResult"/>: the native listing
    /// is released inside <see cref="NodestoneClient.ListTorrents"/> on every
    /// path, so no <c>Free()</c> exists to call twice.
    /// </para>
    /// <para>
    /// A listing is a description, not a download: it says what the manifest
    /// carries, and <see cref="TotalSize"/> stays <c>-1</c> for a torrent the SDK
    /// has not expanded yet. Resolve the torrent itself through
    /// <see cref="NodestoneClient.GetTorrent"/> when the size matters, since that
    /// call expands it and reports the real file array.
    /// </para>
    /// </remarks>
    public sealed class TorrentListing
    {
        /// <summary>Creates a listing entry.</summary>
        /// <param name="torrentHash">The torrent's info-hash, 64 lowercase hex characters.</param>
        /// <param name="name">The display name (the magnet <c>dn</c>), or an empty string.</param>
        /// <param name="deliveryKind">
        /// How the manifest delivers this torrent: <c>integrated</c>, <c>url</c>,
        /// <c>magnetic</c> or <c>raw_file</c>.
        /// </param>
        /// <param name="torrentUrl">The first <c>.torrent</c> URL, or an empty string.</param>
        /// <param name="magnet">The magnet link, or an empty string.</param>
        /// <param name="totalSize">
        /// Payload size in bytes, or <c>-1</c> when the torrent has not been
        /// expanded yet.
        /// </param>
        public TorrentListing(string torrentHash, string name, string deliveryKind,
            string torrentUrl, string magnet, long totalSize)
        {
            TorrentHash = torrentHash;
            Name = name;
            DeliveryKind = deliveryKind;
            TorrentUrl = torrentUrl;
            Magnet = magnet;
            TotalSize = totalSize;
        }

        /// <summary>
        /// The torrent's info-hash: 64 lowercase hex characters, the BT v2 form the
        /// rest of the SDK uses as a key.
        /// </summary>
        public string TorrentHash { get; }

        /// <summary>The display name (the magnet <c>dn</c> field), or an empty string.</summary>
        public string Name { get; }

        /// <summary>
        /// How the manifest delivers this torrent: <c>integrated</c> (the SDK
        /// carries the <c>.torrent</c> itself), <c>url</c> (a <c>.torrent</c> is
        /// fetched from a URL), <c>magnetic</c> (only a magnet link is published)
        /// or <c>raw_file</c> (a single file, not a torrent at all).
        /// </summary>
        public string DeliveryKind { get; }

        /// <summary>The first <c>.torrent</c> URL the manifest lists, or an empty string.</summary>
        public string TorrentUrl { get; }

        /// <summary>The magnet link, or an empty string when none is published.</summary>
        public string Magnet { get; }

        /// <summary>
        /// Payload size in bytes, or <c>-1</c> when the torrent has not been expanded
        /// yet — the manifest alone does not always carry sizes, and expanding one
        /// costs a fetch.
        /// </summary>
        public long TotalSize { get; }

        /// <summary>
        /// True when <see cref="TotalSize"/> is known, i.e. the torrent has already
        /// been expanded locally.
        /// </summary>
        public bool IsSizeKnown => TotalSize >= 0;
    }
}
