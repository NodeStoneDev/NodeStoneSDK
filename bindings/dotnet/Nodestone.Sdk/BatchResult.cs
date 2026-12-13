/*
 * Nodestone Client SDK — .NET binding: the outcome of a batch.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

using System;
using System.Collections.Generic;

namespace Nodestone
{
    /// <summary>
    /// The outcome of a batch. Files that failed appear in
    /// <see cref="Failures"/> rather than aborting the whole batch, so a launcher
    /// can still start when one optional file is missing.
    /// </summary>
    /// <remarks>
    /// <para>
    /// Mirrors the C ABI's <c>NodestoneBatchResult</c>, which is a
    /// <c>NodestoneFileResult[]</c> plus two parallel arrays holding the NSFID
    /// and the <see cref="ErrorCode"/> of each failure. Here that is exposed as
    /// an ordered list plus a dictionary, which is what a launcher actually
    /// consumes. Nothing points back into the native buffers: every string is
    /// copied out before <c>nodestone_batch_result_free()</c> runs.
    /// </para>
    /// <para>
    /// A batch call has two distinct failure styles, and they do not mix:
    /// with fail-fast enabled the C++ layer throws on the first failed file, so
    /// the native result is left zeroed and the failure arrives as a thrown
    /// <see cref="NodestoneException"/> with no partial batch; with fail-fast
    /// disabled the call succeeds and the failures are reported here, in
    /// <see cref="Failures"/>, alongside the files that did arrive.
    /// </para>
    /// </remarks>
    public sealed class BatchResult
    {
        /// <summary>Creates an empty batch result.</summary>
        public BatchResult()
            : this(Array.Empty<FileResult>(), new Dictionary<string, ErrorCode>())
        {
        }

        /// <summary>Creates a batch result from already-decoded data.</summary>
        /// <param name="files">The delivered files.</param>
        /// <param name="failures">The failed NSFIDs and their error codes.</param>
        public BatchResult(IList<FileResult> files, IDictionary<string, ErrorCode> failures)
            : this(files, failures, 0, 0)
        {
        }

        /// <summary>Creates a batch result, including the metadata-check tallies.</summary>
        /// <param name="files">The delivered files.</param>
        /// <param name="failures">The failed NSFIDs and their error codes.</param>
        /// <param name="filesVerified">
        /// How many delivered files a metadata document confirmed.
        /// </param>
        /// <param name="filesUnverifiable">
        /// How many delivered files the metadata check could not decide either way
        /// — no document covers them, or the document does not name them.
        /// </param>
        /// <remarks>
        /// The tally is an outcome, not a verdict: the SDK only counts files while
        /// metadata verification is enabled, so both stay zero when it is off. A
        /// launcher that wants to show "verified" therefore has to know whether it
        /// asked for the check, rather than inferring it from these two numbers.
        /// </remarks>
        public BatchResult(IList<FileResult> files, IDictionary<string, ErrorCode> failures,
            int filesVerified, int filesUnverifiable)
        {
            if (files == null) throw new ArgumentNullException(nameof(files));
            if (failures == null) throw new ArgumentNullException(nameof(failures));
            if (filesVerified < 0) throw new ArgumentOutOfRangeException(nameof(filesVerified));
            if (filesUnverifiable < 0)
                throw new ArgumentOutOfRangeException(nameof(filesUnverifiable));

            List<FileResult> list = new List<FileResult>(files);
            Dictionary<string, ErrorCode> map = new Dictionary<string, ErrorCode>();
            foreach (KeyValuePair<string, ErrorCode> entry in failures)
                map[entry.Key] = entry.Value;

            Files = list.AsReadOnly();
            Failures = map;
            FilesVerified = filesVerified;
            FilesUnverifiable = filesUnverifiable;
        }

        /// <summary>The files that were delivered, in the order the SDK reported them.</summary>
        public IReadOnlyList<FileResult> Files { get; }

        /// <summary>The NSFIDs that failed and why. Empty when everything succeeded.</summary>
        public IReadOnlyDictionary<string, ErrorCode> Failures { get; }

        /// <summary>
        /// How many delivered files a version metadata document confirmed.
        /// </summary>
        /// <remarks>
        /// Zero when metadata verification is disabled — the counter is only
        /// maintained by the verifier. A file whose bytes match the document is
        /// counted here; one whose document says something else never reaches the
        /// caller at all, because the SDK discards it and reports a failure.
        /// </remarks>
        public int FilesVerified { get; }

        /// <summary>
        /// How many delivered files the metadata check could not decide: either no
        /// metadata document covers them, or the document does not name them.
        /// </summary>
        /// <remarks>
        /// These files were delivered and their torrent piece hashes matched;
        /// "unverifiable" only means the extra check had nothing to compare with.
        /// Zero when metadata verification is disabled.
        /// </remarks>
        public int FilesUnverifiable { get; }

        /// <summary>True when at least one file failed.</summary>
        public bool HasFailures => Failures.Count > 0;
    }
}
