/*
 * Nodestone Client SDK — .NET binding: cooperative cancellation.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

using System;
using System.Runtime.InteropServices;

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
        private IntPtr m_pointer;
        private bool m_disposed;

        /// <summary>Allocates a fresh, not-yet-cancelled flag.</summary>
        public CancellationFlag()
        {
            m_pointer = Marshal.AllocHGlobal(sizeof(int));
            Marshal.WriteInt32(m_pointer, 0);
        }

        /// <summary>
        /// The native pointer to hand to the SDK. <see cref="IntPtr.Zero"/> once
        /// the flag has been disposed, which the SDK treats as "never cancel".
        /// </summary>
        internal IntPtr Pointer
        {
            get
            {
                IntPtr pointer = m_pointer;
                if (pointer == IntPtr.Zero)
                    throw new ObjectDisposedException(nameof(CancellationFlag));
                return pointer;
            }
        }

        /// <summary>
        /// True once <see cref="Cancel"/> has been called and the flag has been
        /// released.
        /// </summary>
        public bool IsCancellationRequested => m_pointer != IntPtr.Zero && Read() != 0;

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

        /// <summary>Releases the unmanaged flag. Idempotent.</summary>
        public void Dispose()
        {
            if (m_disposed) return;
            m_disposed = true;

            IntPtr pointer = m_pointer;
            m_pointer = IntPtr.Zero;
            if (pointer != IntPtr.Zero) Marshal.FreeHGlobal(pointer);
        }

        private int Read()
        {
            IntPtr pointer = m_pointer;
            return pointer == IntPtr.Zero ? 0 : Marshal.ReadInt32(pointer);
        }

        private void Write(int value)
        {
            IntPtr pointer = m_pointer;
            if (pointer == IntPtr.Zero) return;
            Marshal.WriteInt32(pointer, value);
        }
    }
}
