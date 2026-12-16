/*
 * Nodestone Client SDK — .NET binding: error codes.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

namespace Nodestone
{
    /// <summary>
    /// Mirror of the C ABI's <c>NodestoneErrorCode</c>.
    /// </summary>
    /// <remarks>
    /// These values are part of the ABI: launchers switch on them, so they are
    /// never renumbered — new codes are appended. Keep this enum numerically in
    /// sync with <c>ErrorCode</c> in <c>include/nodestone/types.h</c>.
    /// </remarks>
    public enum ErrorCode
    {
        /// <summary>The call succeeded.</summary>
        Ok = 0,

        /// <summary>Invalid argument supplied by the caller (null path, empty NSFID, ...).</summary>
        InvalidArgument = 1,

        /// <summary>The SDK was used before initialisation, or after shutdown.</summary>
        NotInitialised = 2,

        /// <summary>No configured manifest source could be reached.</summary>
        SourceUnreachable = 10,

        /// <summary>The fetched manifest failed one of the four verification steps.</summary>
        ManifestRejected = 11,

        /// <summary>Every source rejected the manifest; <see cref="NodestoneException.OrigUrl"/> says which was tried.</summary>
        NoUsableSource = 12,

        /// <summary>A manifest tried to roll the cache back to an older revision.</summary>
        RevisionRollback = 13,

        /// <summary>The fetched bytes did not match their expected SHA-256 / info-hash.</summary>
        IntegrityFailure = 14,

        /// <summary>
        /// The requested NSFID is not in the manifest.
        /// The protocol forbids silently falling back to plain HTTP here: the
        /// launcher must decide what to do, so this error carries the original
        /// URL, the NSFID and the manifest revision that was consulted.
        /// </summary>
        NotFound = 20,

        /// <summary>The torrent referenced by the manifest could not be obtained.</summary>
        TorrentUnavailable = 30,

        /// <summary>The torrent was obtained but is not a valid BitTorrent v2 torrent.</summary>
        TorrentInvalid = 31,

        /// <summary>The download of a file failed or did not finish in time.</summary>
        DownloadFailed = 32,

        /// <summary>The operation was cancelled through a cancellation flag or the progress callback.</summary>
        Cancelled = 33,

        /// <summary>Filesystem or SQLite failure. See the message for detail.</summary>
        StorageFailure = 40,

        /// <summary>A signature could not be verified with any configured key.</summary>
        SignatureFailure = 41,

        /// <summary>Retained for ABI compatibility; this SDK never returns it (TLS trusts the OS store).</summary>
        CaBundleMissing = 42,
        /// <summary>The upload policy forbids seeding on the current network.</summary>
        UploadDisabled = 43,

        /// <summary>The manifest publishes none of the files of the version being seeded.</summary>
        MetadataUnavailable = 44,

        /// <summary>The filesystem ran out of space or the pre-download free-space check failed.</summary>
        DiskFull = 45,

        /// <summary>Anything not covered above.</summary>
        Internal = 99,
    }
}
