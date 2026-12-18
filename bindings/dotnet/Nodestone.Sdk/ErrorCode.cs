/*
 * Nodestone Client SDK — .NET binding: stable error codes.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

namespace Nodestone
{
    /// <summary>Stable numeric error codes shared with the Nodestone C ABI.</summary>
    public enum ErrorCode
    {
        Ok = 0,
        InvalidArgument = 1,
        NotInitialised = 2,
        SourceUnreachable = 10,
        ManifestRejected = 11,
        NoUsableSource = 12,
        RevisionRollback = 13,
        IntegrityFailure = 14,
        NotFound = 20,
        TorrentUnavailable = 30,
        TorrentInvalid = 31,
        DownloadFailed = 32,
        Cancelled = 33,
        StorageFailure = 40,
        SignatureFailure = 41,
        CaBundleMissing = 42,
        UploadDisabled = 43,
        MetadataUnavailable = 44,
        DiskFull = 45,
        Internal = 99,
    }
}
