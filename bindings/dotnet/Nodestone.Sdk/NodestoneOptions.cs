/*
 * Nodestone Client SDK — .NET binding: tuning knobs and their marshalling.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

using System;
using System.Collections.Generic;
using System.Linq;

namespace Nodestone
{
    /// <summary>
    /// Tuning knobs for a <see cref="NodestoneClient"/>. Mirrors the C ABI's
    /// <c>NodestoneOptions</c> / the C++ <c>ClientOptions</c>.
    /// </summary>
    /// <remarks>
    /// <para>
    /// The defaults are what a launcher should use; the knobs exist so tests can
    /// shrink timeouts and so a self-hosted deployment can be tuned without
    /// forking the SDK.
    /// </para>
    /// <para>
    /// <b>Null and negative semantics.</b> The C ABI treats a zero numeric field
    /// as "use the default" and -1 as "explicitly disabled" for the three
    /// boolean tri-states. This class models that directly: a
    /// <see langword="null"/> property means "not set, let the SDK decide",
    /// <see langword="true"/><see langword="false"/> mean "explicitly on/off",
    /// and a nullable int left null is marshalled as 0 (= default) while an
    /// explicit <c>false</c> on <see cref="EnableDht"/> is marshalled as -1.
    /// </para>
    /// </remarks>
    public sealed class NodestoneOptions
    {
        /// <summary>How long a fetched manifest stays authoritative, in seconds. Null or 0 = SDK default (60).</summary>
        public int? ManifestTtlSeconds { get; set; }

        /// <summary>Per-source HTTP connect timeout, in seconds. Null or 0 = SDK default (10).</summary>
        public int? ConnectTimeoutSeconds { get; set; }

        /// <summary>Per-source total request timeout, in seconds. Null or 0 = SDK default (60).</summary>
        public int? RequestTimeoutSeconds { get; set; }

        /// <summary>Largest <c>latest.json</c> accepted, in bytes. Null or 0 = SDK default (32 MiB).</summary>
        public long? MaxManifestBytes { get; set; }

        /// <summary>Largest .torrent accepted, in bytes. Null or 0 = SDK default (32 MiB).</summary>
        public long? MaxTorrentBytes { get; set; }

        /// <summary>How many manifest sources to try before giving up. Null or 0 = SDK default (4).</summary>
        public int? MaxSourcesToTry { get; set; }

        /// <summary>
        /// Directory holding the libtorrent session's own state (resume data).
        /// Null = SDK default, <c>&lt;cache_dir&gt;/.nodestone/session</c>.
        /// </summary>
        public string? SessionStatePath { get; set; }

        /// <summary>First TCP port for the BitTorrent peer listener. Null or 0 = SDK default (6881).</summary>
        public int? ListenPortStart { get; set; }

        /// <summary>Last TCP port for the BitTorrent peer listener. Null or 0 = SDK default (6891).</summary>
        public int? ListenPortEnd { get; set; }

        /// <summary>
        /// Extra trackers appended to every torrent the SDK adds. Nodestone
        /// torrents are web-seed driven and work without trackers, but peer
        /// exchange and a DHT bootstrap improve throughput.
        /// </summary>
        public IList<string>? ExtraTrackers { get; set; }

        /// <summary>
        /// Whether the BitTorrent DHT may be used to find peers.
        /// Null = SDK default (enabled); false = explicitly disabled.
        /// </summary>
        public bool? EnableDht { get; set; }

        /// <summary>
        /// Whether LSD (local peer discovery) may be used.
        /// Null = SDK default (disabled); false = explicitly disabled.
        /// </summary>
        public bool? EnableLsd { get; set; }

        /// <summary>
        /// Max concurrent HTTP web-seed connections per torrent. Null or 0 = SDK
        /// default (32). Nodestone torrents are pure-HTTP and expose many URL
        /// seeds, so this is the main lever on download throughput.
        /// </summary>
        public int? MaxWebSeedConnections { get; set; }

        /// <summary>
        /// Which HTTP sources a torrent may use as web seeds: null or
        /// <see cref="SourceFilterMode.All"/> (the default) for origin and
        /// mirrors, otherwise an explicit restriction.
        /// </summary>
        public SourceFilterMode? SourceFilter { get; set; }

        /// <summary>
        /// Deprecated alias for <see cref="UploadLimits"/>, kept so existing
        /// callers keep working. Aggregate upload cap in bytes per second;
        /// null or 0 = unlimited. When both are set, <see cref="UploadLimits"/>
        /// wins.
        /// </summary>
        public int? UploadRateLimit { get; set; }

        /// <summary>
        /// The upload budget applied when the client starts. Null = the SDK
        /// default (unlimited). A launcher normally leaves this null and calls
        /// <see cref="NodestoneClient.SetUploadLimits"/> once the user's settings
        /// are known.
        /// </summary>
        public UploadLimits? UploadLimits { get; set; }

        /// <summary>
        /// When true, a failed file download fails the whole download call. When
        /// false, per-file failures are collected in the <see cref="BatchResult"/>
        /// instead. Null = SDK default (enabled).
        /// </summary>
        public bool? FailFast { get; set; }

        /// <summary>User agent for manifest and .torrent fetches. Null = SDK default (<c>NodestoneSDK/&lt;version&gt;</c>).</summary>
        public string? UserAgent { get; set; }

        /// <summary>Overrides the SDK version string reported in diagnostics. Null = SDK default.</summary>
        public string? ClientId { get; set; }

        // =====================================================================
        // Marshalling
        // =====================================================================

        /// <summary>
        /// A native options block plus the unmanaged buffers it points at.
        /// </summary>
        /// <remarks>
        /// <para>
        /// <b>Why this exists.</b> <c>NodestoneOptions</c> holds four
        /// <c>const char*</c> and one <c>const char**</c>. If those were declared
        /// as <c>string</c> / <c>string[]</c> in the struct with
        /// <c>[MarshalAs(UnmanagedType.LPStr)]</c>, the serializer would allocate
        /// the buffers, copy into them, call the function and free them again —
        /// which happens to be correct for this ABI (the SDK only borrows them
        /// for the duration of <c>nodestone_client_create()</c>), but it would
        /// rely on an implicit code page and give no control over encoding.
        /// </para>
        /// <para>
        /// Instead every string is marshalled by hand with
        /// <see cref="System.Runtime.InteropServices.Marshal.StringToHGlobalAnsi"/>-style
        /// UTF-8 allocation and held in this object's fields, so the buffers
        /// provably outlive the call (the classic P/Invoke bug is a managed string
        /// being collected or freed before the native call returns). The arrays
        /// are allocated with <c>AllocHGlobal</c> too and are tracked individually
        /// because a <c>char**</c> needs one pointer-sized slot per element plus
        /// one slot per string.
        /// </para>
        /// <para>
        /// Disposal is idempotent and is driven by a <c>try/finally</c> in
        /// NodestoneClient, so a throw from the native call still frees
        /// everything.
        /// </para>
        /// </remarks>
        internal sealed class Marshalled : IDisposable
        {
            private readonly List<IntPtr> m_allocations = new List<IntPtr>();
            private bool m_disposed;

            private Marshalled()
            {
            }

            /// <summary>The native struct, pointing into this object's buffers.</summary>
            internal NativeMethods.NativeOptions Native { get; private set; }

            /// <summary>
            /// Marshals <paramref name="options"/>. Never returns null: a null
            /// options argument yields a struct filled by
            /// <c>nodestone_options_init()</c>, which is the documented default.
            /// </summary>
            internal static Marshalled Create(NodestoneOptions? options)
            {
                Marshalled marshalled = new Marshalled();

                // Start from the SDK's own defaults rather than from zeroes. The
                // C ABI documents "0 = default" for numerics, so zeroes would also
                // work, but calling nodestone_options_init() keeps this binding
                // forward-compatible if the SDK ever adds a field whose zero is
                // *not* the default.
                NativeMethods.NativeOptions native = default;
                NativeMethods.nodestone_options_init(ref native);

                if (options != null)
                {
                    if (options.ManifestTtlSeconds.HasValue)
                        native.ManifestTtlSeconds = options.ManifestTtlSeconds.Value;
                    if (options.ConnectTimeoutSeconds.HasValue)
                        native.ConnectTimeoutSeconds = options.ConnectTimeoutSeconds.Value;
                    if (options.RequestTimeoutSeconds.HasValue)
                        native.RequestTimeoutSeconds = options.RequestTimeoutSeconds.Value;
                    if (options.MaxManifestBytes.HasValue)
                        native.MaxManifestBytes = options.MaxManifestBytes.Value;
                    if (options.MaxTorrentBytes.HasValue)
                        native.MaxTorrentBytes = options.MaxTorrentBytes.Value;
                    if (options.MaxSourcesToTry.HasValue)
                        native.MaxSourcesToTry = options.MaxSourcesToTry.Value;
                    if (options.ListenPortStart.HasValue)
                        native.ListenPortStart = options.ListenPortStart.Value;
                    if (options.ListenPortEnd.HasValue)
                        native.ListenPortEnd = options.ListenPortEnd.Value;

                    // Tri-states: null keeps the initialised default, otherwise
                    // 1/-1 as the header specifies (-1 = explicitly disabled).
                    if (options.EnableDht.HasValue)
                        native.EnableDht = options.EnableDht.Value ? 1 : -1;
                    if (options.EnableLsd.HasValue)
                        native.EnableLsd = options.EnableLsd.Value ? 1 : -1;
                    if (options.MaxWebSeedConnections.HasValue)
                        native.MaxWebSeedConnections = options.MaxWebSeedConnections.Value;
                    if (options.SourceFilter.HasValue)
                        native.SourceFilter = (int)options.SourceFilter.Value;
                    if (options.UploadRateLimit.HasValue)
                        native.UploadRateLimit = options.UploadRateLimit.Value;
                    if (options.UploadLimits.HasValue)
                    {
                        native.UploadLimits.RateLimit = options.UploadLimits.Value.RateLimit;
                        native.UploadLimits.DailyLimit = options.UploadLimits.Value.DailyLimit;
                    }
                    if (options.FailFast.HasValue)
                        native.FailFast = options.FailFast.Value ? 1 : -1;

                    if (options.SessionStatePath != null)
                        native.SessionStatePath = marshalled.AllocUtf8(options.SessionStatePath);
                    if (options.UserAgent != null)
                        native.UserAgent = marshalled.AllocUtf8(options.UserAgent);
                    if (options.ClientId != null)
                        native.ClientId = marshalled.AllocUtf8(options.ClientId);

                    if (options.ExtraTrackers != null)
                    {
                        // Drop null/empty entries here: the SDK skips them anyway,
                        // but doing it on this side keeps the count honest.
                        List<string> trackers = options.ExtraTrackers
                            .Where(t => !string.IsNullOrEmpty(t))
                            .ToList();
                        if (trackers.Count > 0)
                        {
                            native.ExtraTrackers = marshalled.AllocStringArray(trackers);
                            native.ExtraTrackerCount = new UIntPtr((uint)trackers.Count);
                        }
                    }
                }

                marshalled.Native = native;
                return marshalled;
            }

            /// <summary>
            /// Allocates a NUL-terminated UTF-8 copy of <paramref name="text"/> and
            /// remembers it for <see cref="Dispose"/>.
            /// </summary>
            private IntPtr AllocUtf8(string text)
            {
                // The C ABI is UTF-8 on every platform, so this must NOT use the
                // ANSI entry point overloads without explicit Unicode encoding.
                IntPtr pointer = Utf8Helper.AllocString(text);
                m_allocations.Add(pointer);
                return pointer;
            }

            /// <summary>
            /// Allocates a NULL-terminated <c>const char**</c>: one pointer-sized
            /// slot per element plus a terminating null slot.
            /// </summary>
            private IntPtr AllocStringArray(IList<string> items)
            {
                int elementSize = IntPtr.Size;
                IntPtr array = System.Runtime.InteropServices.Marshal.AllocHGlobal(
                    elementSize * (items.Count + 1));
                m_allocations.Add(array);

                for (int i = 0; i < items.Count; ++i)
                {
                    IntPtr text = AllocUtf8(items[i]);
                    System.Runtime.InteropServices.Marshal.WriteIntPtr(array, i * elementSize, text);
                }

                // The header says "NULL-terminated list of extra trackers". The
                // count field is authoritative, but terminating costs one slot and
                // makes the array safe for any other consumer that scans for NULL.
                System.Runtime.InteropServices.Marshal.WriteIntPtr(
                    array, items.Count * elementSize, IntPtr.Zero);
                return array;
            }

            /// <summary>Frees every buffer. Safe to call more than once.</summary>
            public void Dispose()
            {
                if (m_disposed) return;
                m_disposed = true;

                foreach (IntPtr allocation in m_allocations)
                {
                    if (allocation != IntPtr.Zero)
                        System.Runtime.InteropServices.Marshal.FreeHGlobal(allocation);
                }
                m_allocations.Clear();
            }
        }
    }
}
