/*
 * Nodestone Client SDK — .NET binding: download progress.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

using System;

namespace Nodestone
{
    /// <summary>Progress of a batch download.</summary>
    /// <remarks>
    /// Mirrors the C ABI's <c>NodestoneProgress</c> and the C++ <c>Progress</c>.
    /// The native struct is only valid for the duration of one callback
    /// invocation and its <c>current_nsfid</c> points at memory the SDK owns, so
    /// this type is a detached copy: everything, including the NSFID, has already
    /// been copied into managed memory by the time an application sees it.
    /// </remarks>
    public sealed class Progress
    {
        /// <summary>Creates a progress snapshot.</summary>
        /// <param name="filesDone">Files completed so far.</param>
        /// <param name="filesTotal">The total number of files the batch asked for.</param>
        /// <param name="bytesDone">Bytes transferred so far.</param>
        /// <param name="bytesTotal">The batch's total expected payload, in bytes.</param>
        /// <param name="currentNsfid">The file currently being transferred, for a status line.</param>
        /// <param name="rate">Downloads per second, smoothed by the SDK.</param>
        public Progress(
            int filesDone,
            int filesTotal,
            long bytesDone,
            long bytesTotal,
            string currentNsfid,
            double rate)
        {
            FilesDone = filesDone;
            FilesTotal = filesTotal;
            BytesDone = bytesDone;
            BytesTotal = bytesTotal;
            CurrentNsfid = currentNsfid ?? string.Empty;
            Rate = rate;
        }

        /// <summary>Files completed so far.</summary>
        public int FilesDone { get; }

        /// <summary>The total number of files the batch asked for.</summary>
        public int FilesTotal { get; }

        /// <summary>Bytes transferred so far.</summary>
        public long BytesDone { get; }

        /// <summary>The batch's total expected payload, in bytes.</summary>
        public long BytesTotal { get; }

        /// <summary>The file currently being transferred, for a status line.</summary>
        public string CurrentNsfid { get; }

        /// <summary>Downloads per second, smoothed by the SDK.</summary>
        public double Rate { get; }

        /// <summary>
        /// Completion in the range 0..1, or 0 when <see cref="BytesTotal"/> is
        /// still unknown. Convenience only — derive fractions from the raw
        /// counters when precision matters.
        /// </summary>
        public double Fraction
        {
            get
            {
                if (BytesTotal <= 0) return 0.0;
                double fraction = (double)BytesDone / BytesTotal;
                return fraction < 0.0 ? 0.0 : (fraction > 1.0 ? 1.0 : fraction);
            }
        }
    }
}
