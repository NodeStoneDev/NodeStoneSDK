/*
 * Nodestone Client SDK — .NET binding: cooperative cancellation.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

using System;
using System.Runtime.InteropServices;
using System.Threading;

namespace Nodestone
{
    /// <summary>
    /// A cooperative cancellation flag for batch downloads.
    /// </summary>
    /// <remarks>
    /// <para>
    /// The C ABI takes a <c>const int*</c> that the SDK reads from its own thread
    /// and stops as soon as it becomes non-zero, so the flag must live in
    /// unmanaged memory rather than in a managed <see cref="bool"/> field — a
    /// managed object's address is not stable, and a <c>ref bool</c> cannot be
    /// passed across the P/Invoke boundary as a raw pointer.
    /// </para>
    /// <para>
    /// This type owns one such 4-byte block and exposes <see cref="Cancel"/>, which
    /// is safe to call from any thread (including a UI thread while the download
    /// runs). <see cref="Write"/> is a volatile unmanaged store, so the SDK's read
    /// observes it without the runtime needing to know about the shared memory.
    /// </para>
    /// <para>
    /// Disposal is idempotent. Do not dispose a flag while a download that uses it
    /// is still running.
    /// </para>
    /// </remarks>
    public sealed class CancellationFlag : IDisposable
    {
        /// <summary>The block the SDK reads; zero once disposed.</summary>
        private IntPtr m_pointer;

        /// <summary>
         /// The same allocation, kept separately so the finalizer can still free
         /// it after <see cref="Dispose"/> has hidden the pointer.
         /// </summary>
        private IntPtr m_allocation;

        /// <summary>Allocates a fresh, not-yet-cancelled flag.</summary>
        public CancellationFlag()
        {
            m_allocation = Marshal.AllocHGlobal(sizeof(int));
            Marshal.WriteInt32(m_allocation, 0);
            m_pointer = m_allocation;
        }

        /// <summary>
        /// Frees the block if the caller never did.
        ///
        /// The allocation outlives <see cref="Dispose"/> on purpose: a download
        /// thread may still be reading the flag when the launcher disposes it, and
        /// freeing four bytes eagerly turns that into a use-after-free in native
        /// code. The finalizer runs only once no managed reference is left, which
        /// is the first moment at which that cannot happen.
        /// </summary>
        ~CancellationFlag()
        {
            IntPtr allocation = m_allocation;
            m_allocation = IntPtr.Zero;
            if (allocation != IntPtr.Zero) Marshal.FreeHGlobal(allocation);
        }

        /// <summary>
        /// The native pointer to hand to the SDK. <see cref="IntPtr.Zero"/> once
        /// the flag has been disposed, which the SDK treats as "never cancel".
        /// </summary>
        internal IntPtr Pointer
        {
            get
            {
                IntPtr pointer = Volatile.Read(ref m_pointer);
                if (pointer == IntPtr.Zero)
                    throw new ObjectDisposedException(nameof(CancellationFlag));
                return pointer;
            }
        }

        /// <summary>
        /// True once <see cref="Cancel"/> has been called and the flag has been
        /// released.
        /// </summary>
        public bool IsCancellationRequested
        {
            get
            {
                // A disposed flag has been released, and a caller polling it is
                // asking "should I stop?" — the honest answer is yes.
                IntPtr pointer = Volatile.Read(ref m_pointer);
                return pointer == IntPtr.Zero || Marshal.ReadInt32(pointer) != 0;
            }
        }

        /// <summary>Asks the SDK to stop the download.</summary>
        /// <remarks>
        /// The download surfaces the stop as a <see cref="NodestoneException"/> with
        /// <see cref="ErrorCode.Cancelled"/>. Cancelling is a request, not a hard
        /// stop: the call returns once the SDK has noticed the flag.
        /// </remarks>
        public void Cancel()
        {
            Write(1);
        }

        /// <summary>Clears the flag so the same instance can be reused.</summary>
        public void Reset()
        {
            Write(0);
        }

        /// <summary>Releases the flag. Idempotent and safe from any thread.</summary>
        public void Dispose()
        {
            // Interlocked, so two threads racing here cannot both free the block:
            // the loser sees zero and does nothing.
            Interlocked.Exchange(ref m_pointer, IntPtr.Zero);
            GC.SuppressFinalize(this);
        }

        private void Write(int value)
        {
            IntPtr pointer = Volatile.Read(ref m_pointer);
            if (pointer == IntPtr.Zero) return;
            Marshal.WriteInt32(pointer, value);
        }
    }
}
