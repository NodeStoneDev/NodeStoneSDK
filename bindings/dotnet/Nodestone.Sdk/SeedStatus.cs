/*
 * Nodestone Client SDK — .NET binding: seeded torrent status.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

using System;

namespace Nodestone
{
    /// <summary>
    /// The live state of one seeded torrent, mirroring the C ABI's
    /// <c>NodestoneSeedStatus</c> and the C++ <c>nodestone::SeedStatus</c>.
    /// </summary>
    /// <remarks>
    /// <para>
    /// The native struct points its string fields at memory owned by the client
    /// and only guaranteed until that client's next seed-status or service call,
    /// so this type is a detached copy: every field, including the three
    /// strings, has already been copied into managed memory by the time an
    /// application sees it. A status can therefore be logged later or handed to
    /// another thread.
    /// </para>
    /// <para>
    /// <see cref="State"/> is a coarse classification, not a progress measure: a
    /// torrent can sit at <see cref="StateStalled"/> while 40% complete. Use
    /// <see cref="Fraction"/> for the byte-level view and <see cref="NumPeers"/>
    /// to decide whether anyone is even asking for pieces.
    /// </para>
    /// </remarks>
    public sealed class SeedStatus
    {
        /// <summary>Verifying what is already on disk; no pieces are served yet.</summary>
        public const string StateChecking = "checking";

        /// <summary>Still acquiring pieces (a seed that was handed an incomplete payload).</summary>
        public const string StateDownloading = "downloading";

        /// <summary>Complete and serving at least one peer.</summary>
        public const string StateSeeding = "seeding";

        /// <summary>Complete but nobody has connected yet.</summary>
        public const string StateFinished = "finished";

        /// <summary>No connected peers and no progress — the "is anything happening?" state.</summary>
        public const string StateStalled = "stalled";

        /// <summary>libtorrent reported an error; progress is not advancing.</summary>
        public const string StateError = "error";

        /// <summary>Creates a status snapshot.</summary>
        /// <param name="torrentHash">64 lowercase hex characters: the BitTorrent v2 info-hash.</param>
        /// <param name="name"><c>info["name"]</c>.</param>
        /// <param name="state">One of the <c>State*</c> constants.</param>
        /// <param name="progress">Completion in the range 0..1, as libtorrent reports it.</param>
        /// <param name="totalSize">Payload size of the whole torrent, in bytes.</param>
        /// <param name="totalDone">Bytes already verified on disk.</param>
        /// <param name="totalUpload">Bytes uploaded since the torrent was added.</param>
        /// <param name="totalDownload">Bytes downloaded since the torrent was added.</param>
        /// <param name="uploadRate">Current upload payload rate, in bytes per second.</param>
        /// <param name="downloadRate">Current download payload rate, in bytes per second.</param>
        /// <param name="numPeers">Connected peers, including seeds.</param>
        /// <param name="numSeeds">Connected peers that are themselves complete.</param>
        /// <param name="numComplete">Peers reporting that they are complete, connected or not.</param>
        public SeedStatus(
            string torrentHash,
            string name,
            string state,
            float progress,
            long totalSize,
            long totalDone,
            long totalUpload,
            long totalDownload,
            double uploadRate,
            double downloadRate,
            int numPeers,
            int numSeeds,
            int numComplete)
        {
            TorrentHash = torrentHash ?? string.Empty;
            Name = name ?? string.Empty;
            State = string.IsNullOrEmpty(state) ? "unknown" : state;
            Progress = progress;
            TotalSize = totalSize;
            TotalDone = totalDone;
            TotalUpload = totalUpload;
            TotalDownload = totalDownload;
            UploadRate = uploadRate;
            DownloadRate = downloadRate;
            NumPeers = numPeers;
            NumSeeds = numSeeds;
            NumComplete = numComplete;
        }

        /// <summary>64 lowercase hex characters: the BitTorrent v2 info-hash.</summary>
        public string TorrentHash { get; }

        /// <summary><c>info["name"]</c>, e.g. <c>minecraft-1.21-full</c>.</summary>
        public string Name { get; }

        /// <summary>One of the <c>State*</c> constants, or <c>unknown</c>.</summary>
        public string State { get; }

        /// <summary>Completion in the range 0..1, exactly as libtorrent reports it.</summary>
        public float Progress { get; }

        /// <summary>Payload size of the whole torrent, in bytes.</summary>
        public long TotalSize { get; }

        /// <summary>Bytes already verified on disk.</summary>
        public long TotalDone { get; }

        /// <summary>Bytes uploaded since the torrent was added.</summary>
        public long TotalUpload { get; }

        /// <summary>Bytes downloaded since the torrent was added.</summary>
        public long TotalDownload { get; }

        /// <summary>Current upload payload rate, in bytes per second.</summary>
        public double UploadRate { get; }

        /// <summary>Current download payload rate, in bytes per second.</summary>
        public double DownloadRate { get; }

        /// <summary>Connected peers, including seeds.</summary>
        public int NumPeers { get; }

        /// <summary>Connected peers that are themselves complete.</summary>
        public int NumSeeds { get; }

        /// <summary>Peers that report being complete, whether connected or not.</summary>
        public int NumComplete { get; }

        /// <summary>
        /// Completion clamped into 0..1. libtorrent can briefly report values
        /// outside the range while a check is running, so this is the value to
        /// bind to a progress bar.
        /// </summary>
        public double Fraction
        {
            get
            {
                double value = Progress;
                return value < 0.0 ? 0.0 : (value > 1.0 ? 1.0 : value);
            }
        }

        /// <summary>True when the payload is verified and the torrent is serving.</summary>
        public bool IsSeeding => StateSeeding.Equals(State, StringComparison.Ordinal);

        /// <inheritdoc/>
        public override string ToString()
        {
            return string.Format(
                System.Globalization.CultureInfo.InvariantCulture,
                "SeedStatus[{0} {1}, {2}, {3:F1}%, up {4:F0} B/s, {5} peers, {6} seeds]",
                Name, TorrentHash, State, Fraction * 100.0, UploadRate, NumPeers, NumSeeds);
        }
    }
}
