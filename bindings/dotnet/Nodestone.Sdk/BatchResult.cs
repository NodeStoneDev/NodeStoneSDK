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
        {
            if (files == null) throw new ArgumentNullException(nameof(files));
            if (failures == null) throw new ArgumentNullException(nameof(failures));

            List<FileResult> list = new List<FileResult>(files);
            Dictionary<string, ErrorCode> map = new Dictionary<string, ErrorCode>();
            foreach (KeyValuePair<string, ErrorCode> entry in failures)
                map[entry.Key] = entry.Value;

            Files = list.AsReadOnly();
            Failures = map;
        }

        /// <summary>The files that were delivered, in the order the SDK reported them.</summary>
        public IReadOnlyList<FileResult> Files { get; }

        /// <summary>The NSFIDs that failed and why. Empty when everything succeeded.</summary>
        public IReadOnlyDictionary<string, ErrorCode> Failures { get; }

        /// <summary>True when at least one file failed.</summary>
        public bool HasFailures => Failures.Count > 0;
    }
}
