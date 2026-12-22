/*
 * Nodestone Client SDK — .NET binding: the progress callback contract.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

using System;

namespace Nodestone
{
    /// <summary>
    /// Event data for <see cref="ProgressCallback"/>.
    /// </summary>
    /// <remarks>
    /// Derives from <see cref="EventArgs"/> so the same delegate can also be
    /// raised through a normal .NET event by a launcher that wants one.
    /// </remarks>
    public sealed class ProgressEventArgs : EventArgs
    {
        /// <summary>Creates event data for one progress tick.</summary>
        /// <param name="progress">The detached progress snapshot.</param>
        public ProgressEventArgs(Progress progress)
        {
            Progress = progress ?? throw new ArgumentNullException(nameof(progress));
        }

        /// <summary>The progress snapshot for this tick.</summary>
        public Progress Progress { get; }

        /// <summary>
        /// Setting this to true aborts the download; the SDK surfaces that as
        /// <see cref="ErrorCode.Cancelled"/>. Equivalent to returning
        /// <see langword="false"/> from the callback.
        /// </summary>
        public bool Cancel { get; set; }
    }

    /// <summary>
    /// Progress callback for batch downloads.
    /// </summary>
    /// <param name="sender">The client that is downloading.</param>
    /// <param name="e">The progress snapshot, and a flag to abort the download.</param>
    /// <remarks>
    /// <para>
    /// The native contract is a C function pointer that returns non-zero to
    /// abort. This delegate keeps the .NET convention of returning
    /// <see cref="bool"/> (true = keep going) and reports cancellation through
    /// <see cref="ProgressEventArgs.Cancel"/>; NodestoneClient translates both
    /// into the native return value.
    /// </para>
    /// <para>
    /// The callback runs synchronously on the calling thread, before the batch
    /// call returns, so it must not block for long and must not call back into
    /// the same client. An exception thrown here
    /// cannot unwind through native frames: the binding catches it, aborts the
    /// download, and rethrows it from the batch call, which is the closest
    /// behaviour that preserves the caller's intent.
    /// </para>
    /// </remarks>
    public delegate bool ProgressCallback(object? sender, ProgressEventArgs e);
}
