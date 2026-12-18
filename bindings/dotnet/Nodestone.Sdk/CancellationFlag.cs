/*
 * Nodestone Client SDK — .NET binding: cooperative cancellation flag.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

using System;
using System.Collections.Generic;
using System.Threading;

namespace Nodestone
{
    /// <summary>
    /// A reusable cancellation flag passed to SDK operations. When
    /// <see cref="Cancel"/> is called, in-flight calls receive a C ABI 5 cancel
    /// handle that has already been cancelled; <see cref="Reset"/> clears the
    /// flag for reuse after the call returns.
    /// </summary>
    public sealed class CancellationFlag : IDisposable
    {
        private readonly object m_gate = new object();
        private readonly List<Action> m_onCancel = new List<Action>();
        private readonly CancellationTokenSource m_source = new CancellationTokenSource();
        private bool m_cancelled;
        private bool m_disposed;

        /// <summary>Creates an uncancelled flag.</summary>
        public CancellationFlag()
        {
        }

        /// <summary>True once <see cref="Cancel"/> has been called and until <see cref="Reset"/>.</summary>
        public bool IsCancellationRequested
        {
            get { lock (m_gate) return m_cancelled; }
        }

        /// <summary>Requests cancellation of every operation currently using this flag.</summary>
        public void Cancel()
        {
            lock (m_gate)
            {
                if (m_disposed) throw new ObjectDisposedException(nameof(CancellationFlag));
                if (m_cancelled) return;
                m_cancelled = true;
                // Invoke under the lock so Unregister (and the caller freeing the
                // native cancel handle) cannot race with an in-flight cancel.
                foreach (Action callback in m_onCancel) callback();
            }
        }

        /// <summary>Clears the flag so the instance can be used for a new operation.</summary>
        public void Reset()
        {
            lock (m_gate)
            {
                if (m_disposed) throw new ObjectDisposedException(nameof(CancellationFlag));
                m_cancelled = false;
            }
        }

        /// <summary>
        /// Registers an ABI cancel handle to be cancelled when this flag is
        /// cancelled, and applies an already-requested cancellation. Returns a
        /// subscription that unregisters the handle when the call ends.
        /// </summary>
        internal IDisposable Register(IntPtr cancelHandle)
        {
            if (cancelHandle == IntPtr.Zero) return NoopDisposable.Instance;
            Action action = () => NativeMethods.ns5_cancel_cancel(cancelHandle);
            bool runNow = false;
            lock (m_gate)
            {
                if (m_disposed) throw new ObjectDisposedException(nameof(CancellationFlag));
                if (m_cancelled) runNow = true;
                else m_onCancel.Add(action);
            }
            if (runNow) action();
            return new Subscription(this, action);
        }

        /// <summary>Releases the managed flag. Does not free native handles owned by calls.</summary>
        public void Dispose()
        {
            lock (m_gate)
            {
                m_disposed = true;
                m_onCancel.Clear();
            }
            m_source.Dispose();
        }

        private void Unregister(Action action)
        {
            lock (m_gate) m_onCancel.Remove(action);
        }

        private sealed class Subscription : IDisposable
        {
            private CancellationFlag? m_owner;
            private readonly Action m_action;

            internal Subscription(CancellationFlag owner, Action action)
            {
                m_owner = owner;
                m_action = action;
            }

            public void Dispose()
            {
                CancellationFlag? owner = m_owner;
                m_owner = null;
                owner?.Unregister(m_action);
            }
        }

        internal sealed class NoopDisposable : IDisposable
        {
            internal static readonly NoopDisposable Instance = new NoopDisposable();
            public void Dispose() { }
        }
    }
}
