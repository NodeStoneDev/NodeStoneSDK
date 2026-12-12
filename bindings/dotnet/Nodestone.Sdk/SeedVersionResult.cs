/*
 * Nodestone Client SDK — .NET binding: the outcome of seeding a version.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

using System;

namespace Nodestone
{
    /// <summary>
    /// What <see cref="NodestoneClient.SeedVersion"/> did: how many torrents it
    /// added to the session, how many of the version's files are on disk, and
    /// which ones are missing or unknown to this client.
    /// </summary>
    /// <remarks>
    /// <para>
    /// Mirrors the C ABI's <c>NodestoneSeedVersionResult</c>. Every string is
    /// copied out of native memory before
    /// <c>nodestone_seed_version_result_free()</c> runs, so nothing here points
    /// back into a native buffer and the object is safe to keep and to hand to
    /// another thread.
    /// </para>
    /// <para>
    /// <b>Why this type also has Free().</b> The C struct needs an explicit
    /// release call, and a launcher ported from the C API will already have that
    /// call in the right place. Publishing it here — plus
    /// <see cref="IDisposable"/>, so a <c>using</c> block also works — keeps such a
    /// port compiling and correct instead of forcing the caller to learn that this
    /// binding owns the lifetime. Both are idempotent no-ops: the native result is
    /// released inside <see cref="NodestoneClient.SeedVersion"/> on every path,
    /// including the ones that throw.
    /// </para>
    /// </remarks>
    public sealed class SeedVersionResult : IDisposable
    {
        private bool m_disposed;

        /// <summary>Creates an empty result, as a failed call reports.</summary>
        public SeedVersionResult()
            : this(string.Empty, 0, 0, 0, 0, null, null, null)
        {
        }

        /// <summary>Creates a result from already-decoded data.</summary>
        /// <param name="versionId">
        /// The version id this result describes, e.g. <c>1.21.4</c>. Never null.
        /// </param>
        /// <param name="torrentsAdded">How many torrents the call added to the session.</param>
        /// <param name="filesSeeded">How many files the version has and this client seeded.</param>
        /// <param name="filesMissing">
        /// How many files the version names and this client has a torrent for, but
        /// that are not on disk.
        /// </param>
        /// <param name="filesUnknown">
        /// How many files the version names that no torrent this client knows
        /// covers, so it cannot seed them at all.
        /// </param>
        /// <param name="torrentHashes">The 64-hex v2 info-hashes of the torrents added.</param>
        /// <param name="missing">
        /// A sample of the missing files. Null is treated as empty, and the list is
        /// capped at 32 entries while <paramref name="filesMissing"/> is not.
        /// </param>
        /// <param name="unknown">A sample of the unknown files, capped the same way.</param>
        public SeedVersionResult(
            string versionId,
            int torrentsAdded,
            int filesSeeded,
            int filesMissing,
            int filesUnknown,
            string[]? torrentHashes,
            string[]? missing,
            string[]? unknown)
        {
            if (versionId == null) throw new ArgumentNullException(nameof(versionId));
            if (torrentsAdded < 0) throw new ArgumentOutOfRangeException(nameof(torrentsAdded));
            if (filesSeeded < 0) throw new ArgumentOutOfRangeException(nameof(filesSeeded));
            if (filesMissing < 0) throw new ArgumentOutOfRangeException(nameof(filesMissing));
            if (filesUnknown < 0) throw new ArgumentOutOfRangeException(nameof(filesUnknown));

            VersionId = versionId;
            TorrentsAdded = torrentsAdded;
            FilesSeeded = filesSeeded;
            FilesMissing = filesMissing;
            FilesUnknown = filesUnknown;
            TorrentHashes = torrentHashes ?? Array.Empty<string>();
            Missing = missing ?? Array.Empty<string>();
            Unknown = unknown ?? Array.Empty<string>();
        }

        /// <summary>The version id this result describes. Never null.</summary>
        public string VersionId { get; }

        /// <summary>How many torrents the call added to the session.</summary>
        public int TorrentsAdded { get; }

        /// <summary>How many of the version's files the client found and is seeding.</summary>
        public int FilesSeeded { get; }

        /// <summary>
        /// How many files the version names, that this client has a torrent for,
        /// but that are not on disk.
        /// </summary>
        public int FilesMissing { get; }

        /// <summary>
        /// How many files the version names that no torrent this client knows
        /// covers.
        /// </summary>
        public int FilesUnknown { get; }

        /// <summary>
        /// The 64-hex v2 info-hashes of the torrents this call added, in the order
        /// the SDK reported them.
        /// </summary>
        public string[] TorrentHashes { get; }

        /// <summary>
        /// A sample of the missing files — at most 32 entries, while
        /// <see cref="FilesMissing"/> counts all of them. The SDK caps the list so
        /// that a mostly-empty installation does not copy megabytes of paths.
        /// </summary>
        public string[] Missing { get; }

        /// <summary>A sample of the unknown files, capped at 32 entries as well.</summary>
        public string[] Unknown { get; }

        /// <summary>
        /// Releases the native result. Kept for callers ported from the C API;
        /// the native memory is already released by
        /// <see cref="NodestoneClient.SeedVersion"/>, so this is a no-op.
        /// </summary>
        public void Free()
        {
            m_disposed = true;
        }

        /// <summary>Same as <see cref="Free"/>, so <c>using</c> blocks work too.</summary>
        public void Dispose()
        {
            Free();
        }

        /// <summary>True once <see cref="Free"/> or <see cref="Dispose"/> ran.</summary>
        internal bool IsDisposed => m_disposed;
    }
}
