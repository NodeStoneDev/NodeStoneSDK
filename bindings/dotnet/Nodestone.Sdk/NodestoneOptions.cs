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
    /// <b>Zero means "not set".</b> The C ABI reads the struct on top of a base —
    /// the documented defaults when the client is created, the running values
    /// when <see cref="NodestoneClient.SetOptions"/> is called — and treats 0 in
    /// every numeric field, and <c>NULL</c> in every string and list, as "leave
    /// this one alone". This class models that directly: a <see langword="null"/>
    /// property means "not set, leave the SDK's value alone". Strings and lists
    /// are the same rule: <see langword="null"/> keeps, an empty
    /// <see cref="VersionMetadataIds"/> array clears.
    /// </para>
    /// <para>
    /// Fields whose natural "off" would be 0 do not use 0 at all: they carry the
    /// ABI's named values (<c>NODESTONE_ON</c> / <c>NODESTONE_OFF</c>,
    /// <c>NODESTONE_SOURCE_*</c>, <c>NODESTONE_VERIFY_*</c>), mirrored here as
    /// <see cref="On"/>, <see cref="Off"/>, the <see cref="SourceFilterMode"/>
    /// values and the <c>Verify*</c> constants. The only knobs that still spell
    /// "disabled" with a negative number (<c>stall_timeout_seconds</c>,
    /// <c>max_parallel_torrents</c>, <c>web_seed_stall_timeout_seconds</c>) keep 0
    /// for "unset", so no property needs a magic negative value.
    /// </para>
    /// </remarks>
    public sealed class NodestoneOptions
    {
        /// <summary>
        /// The ABI's explicit "on" (<c>NODESTONE_ON</c>). Used by the bool knobs,
        /// whose "off" is <see cref="Off"/> and whose "leave alone" is 0.
        /// </summary>
        public const int On = 1;

        /// <summary>
        /// The ABI's explicit "off" (<c>NODESTONE_OFF</c>) — not 0, because 0 is
        /// "not set".
        /// </summary>
        public const int Off = 2;

        /// <summary>Verify nothing beyond the manifest and the torrents (<c>NODESTONE_VERIFY_DISABLED</c>).</summary>
        public const int VerifyDisabled = 1;

        /// <summary>Verify against the Mojang metadata service (<c>NODESTONE_VERIFY_MOJANG</c>).</summary>
        public const int VerifyMojang = 2;

        /// <summary>Verify against the BMCLAPI metadata service (<c>NODESTONE_VERIFY_BMCLAPI</c>).</summary>
        public const int VerifyBmclapi = 3;

        /// <summary>Try Mojang, fall back to BMCLAPI (<c>NODESTONE_VERIFY_AUTO</c>).</summary>
        public const int VerifyAuto = 4;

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
        /// Payload-byte-progress window for torrents, in seconds. Null or 0 = SDK
        /// default (30); a negative value disables the check.
        /// </summary>
        public int? StallTimeoutSeconds { get; set; }

        /// <summary>
        /// Max torrents downloaded at once within one batch call. Null or 0 = SDK
        /// default (8); a negative value means no limit.
        /// </summary>
        public int? MaxParallelTorrents { get; set; }

        /// <summary>
        /// Directory holding the libtorrent session's own state and upload counters.
        /// Null = SDK default, <c>&lt;cache_dir&gt;/.nodestone/session</c>.
        /// </summary>
        public string? SessionStatePath { get; set; }

        /// <summary>First TCP port for the BitTorrent peer listener. Null or 0 = SDK default (6881).</summary>
        public int? ListenPortStart { get; set; }

        /// <summary>
        /// Last TCP port for the BitTorrent peer listener. Null or 0 = SDK default
        /// (6891); a value below the start means only the start port is used.
        /// </summary>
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
        /// Which HTTP sources a torrent may use as web seeds:
        /// <see cref="SourceFilterMode.All"/> for origin and mirrors,
        /// <see cref="SourceFilterMode.MirrorsOnly"/> or
        /// <see cref="SourceFilterMode.OriginOnly"/> for an explicit restriction.
        /// Null = leave alone (the SDK default, <see cref="SourceFilterMode.All"/>).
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
        /// instead. Null = leave alone (the SDK default, fail-fast enabled).
        /// </summary>
        /// <remarks>
        /// "False" is marshalled as <c>NODESTONE_OFF</c>, not as 0, so it really
        /// does switch fail-fast off rather than leaving the current value.
        /// </remarks>
        public bool? FailFast { get; set; }

        /// <summary>User agent for manifest and .torrent fetches. Null = SDK default (<c>NodestoneSDK/&lt;version&gt;</c>).</summary>
        public string? UserAgent { get; set; }

        /// <summary>Overrides the SDK version string reported in diagnostics. Null = SDK default.</summary>
        public string? ClientId { get; set; }

        // =====================================================================
        // Metadata verification and web-seed switch cost
        // =====================================================================
        //
        // This tail is where the ABI is least uniform, and all of it is about
        // telling "no value" apart from a value:
        //
        //   - every numeric knob uses 0 for "unchanged", which is why a knob whose
        //     "off" really is zero-valued cannot be turned off here (see the
        //     per-property notes);
        //   - metadata_base_url uses NULL for "unchanged", so the empty string is
        //     free to mean "reset to the built-in bases";
        //   - version_metadata_ids uses NULL for "unchanged" and a non-NULL
        //     pointer with a zero count for "clear";
        //   - metadata_verification takes the NODESTONE_VERIFY_* values 1..4
        //     rather than 0..3, again so that 0 can mean "unchanged".
        //
        // Marshalled.Create passes each property through in its field's own
        // spelling, so a caller only has to think "null means leave it alone".

        /// <summary>
        /// Extra verification of the delivered bytes against a Minecraft version
        /// metadata document.
        /// </summary>
        /// <remarks>
        /// Takes the ABI's <c>NODESTONE_VERIFY_*</c> values, also available as
        /// <see cref="VerifyDisabled"/> (1), <see cref="VerifyMojang"/> (2),
        /// <see cref="VerifyBmclapi"/> (3) and <see cref="VerifyAuto"/> (4). They
        /// start at 1 because 0 is the ABI's "leave the current value alone", which
        /// is what a null property sends.
        /// <para>
        /// The torrent's own piece hashes always run; this catches a manifest that
        /// is internally consistent but publishes the wrong bytes.
        /// </para>
        /// </remarks>
        public int? MetadataVerification { get; set; }

        /// <summary>
        /// Base URL for metadata documents. Null = leave the current value
        /// alone; an empty string resets the client to each backend's built-in
        /// base, which is the only way to undo a base set earlier.
        /// </summary>
        /// <remarks>
        /// The ABI spells "keep" as a NULL pointer, so it can tell the two apart
        /// and this property passes them through unchanged. Note the asymmetry
        /// against <see cref="VersionMetadataIds"/>: there an empty array means
        /// "clear", here a null string means "keep".
        /// </remarks>
        public string? MetadataBaseUrl { get; set; }

        /// <summary>
        /// Timeout for one metadata document, in seconds. Null = leave it alone
        /// (SDK default 15).
        /// </summary>
        public int? MetadataTimeoutSeconds { get; set; }

        /// <summary>
        /// Version ids whose metadata documents describe the files being fetched.
        /// </summary>
        /// <remarks>
        /// Null = leave the list alone; an empty array = clear it. That
        /// distinction is exactly why the C ABI carries a pointer plus a count:
        /// NULL means "unchanged", a non-NULL pointer with count 0 means "and now
        /// there are none". Blank entries are dropped on the way in, as with
        /// <see cref="ExtraTrackers"/>.
        /// </remarks>
        public string[]? VersionMetadataIds { get; set; }

        /// <summary>
        /// How long a web seed may deliver nothing before its file is handed to
        /// the next source, in seconds.
        /// </summary>
        /// <remarks>
        /// Null = leave it alone (SDK default 15). A negative value disables the
        /// switch entirely, which is the only way to express "off" because zero
        /// already means "unchanged".
        /// </remarks>
        public int? WebSeedStallTimeoutSeconds { get; set; }

        /// <summary>
        /// How few bytes a web seed may deliver within one stall window and still
        /// count as stalled.
        /// </summary>
        /// <remarks>
        /// The threshold is per window, not per second. Null = leave it alone
        /// (SDK default 1); zero is not expressible because the C ABI reads zero
        /// as "unchanged".
        /// </remarks>
        public int? WebSeedStallRateBytes { get; set; }

        /// <summary>
        /// Minimum time a replacement web seed is given before it too can be
        /// judged stalled, in seconds. Null = leave it alone (SDK default 8).
        /// </summary>
        public int? WebSeedDwellSeconds { get; set; }

        /// <summary>
        /// How many web-seed switches one file tolerates before settling on the
        /// last candidate. Null = leave it alone (SDK default 24).
        /// </summary>
        public int? WebSeedStallLimit { get; set; }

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
            /// options argument yields the struct's "everything unset" spelling,
            /// which the C side reads as "use the documented defaults".
            /// </summary>
            internal static Marshalled Create(NodestoneOptions? options)
            {
                Marshalled marshalled = new Marshalled();

                NativeMethods.NativeOptions native = default;

                // A zeroed struct is exactly what the ABI calls "nothing set":
                // 0 for every numeric field, NULL for every string and list. On
                // create() that means "take the documented default", on
                // set_options() "leave the running value alone", so the same
                // marshalling serves both paths and no field needs a sentinel that
                // differs from zero.
                //
                // The knobs whose natural "off" would be 0 therefore carry named
                // values instead — NODESTONE_ON / NODESTONE_OFF, NODESTONE_SOURCE_*
                // and NODESTONE_VERIFY_*, mirrored below as the On/Off,
                // SourceFilterMode and Verify* constants — which is why a zeroed
                // struct cannot accidentally pin them. The exceptions that still
                // spell "disabled" with a negative number (stall_timeout_seconds,
                // max_parallel_torrents, web_seed_stall_timeout_seconds) keep 0 for
                // "unset", so they need nothing here either.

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
                    if (options.StallTimeoutSeconds.HasValue)
                        native.StallTimeoutSeconds = options.StallTimeoutSeconds.Value;
                    if (options.MaxParallelTorrents.HasValue)
                        native.MaxParallelTorrents = options.MaxParallelTorrents.Value;
                    if (options.ListenPortStart.HasValue)
                        native.ListenPortStart = options.ListenPortStart.Value;
                    if (options.ListenPortEnd.HasValue)
                        native.ListenPortEnd = options.ListenPortEnd.Value;

                    // Booleans travel as NODESTONE_ON / NODESTONE_OFF, neither of
                    // which is 0 — 0 is the ABI's "leave alone", so "false" has to
                    // be spelled 2 and a caller can still switch a feature off.
                    if (options.EnableDht.HasValue)
                        native.EnableDht = options.EnableDht.Value ? On : Off;
                    if (options.EnableLsd.HasValue)
                        native.EnableLsd = options.EnableLsd.Value ? On : Off;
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
                        native.FailFast = options.FailFast.Value ? On : Off;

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

                    // The appended tail. Unset is plain zero here, so only a
                    // property that has a value writes its native field.
                    if (options.MetadataVerification.HasValue)
                        native.MetadataVerification = options.MetadataVerification.Value;
                    if (options.MetadataTimeoutSeconds.HasValue)
                        native.MetadataTimeoutSeconds = options.MetadataTimeoutSeconds.Value;
                    if (options.WebSeedStallTimeoutSeconds.HasValue)
                        native.WebSeedStallTimeoutSeconds = options.WebSeedStallTimeoutSeconds.Value;
                    if (options.WebSeedStallRateBytes.HasValue)
                        native.WebSeedStallRateBytes = options.WebSeedStallRateBytes.Value;
                    if (options.WebSeedDwellSeconds.HasValue)
                        native.WebSeedDwellSeconds = options.WebSeedDwellSeconds.Value;
                    if (options.WebSeedStallLimit.HasValue)
                        native.WebSeedStallLimit = options.WebSeedStallLimit.Value;

                    // Null is the ABI's "keep"; anything else, including the
                    // empty string, is a value the C side applies as written, and
                    // an empty base there means "go back to the built-in ones".
                    // Spelled out as a null test on a local rather than
                    // string.IsNullOrEmpty() because the netstandard2.0 reference
                    // assembly carries no [NotNullWhen] on that helper, so the
                    // compiler could not prove the argument non-null.
                    string? baseUrl = options.MetadataBaseUrl;
                    if (baseUrl != null)
                        native.MetadataBaseUrl = marshalled.AllocUtf8(baseUrl);

                    if (options.VersionMetadataIds != null)
                    {
                        // A non-null list is authoritative, so it is always
                        // allocated — even when it ends up empty, because the
                        // pointer being non-NULL is what tells the C side to clear
                        // the ids instead of keeping them.
                        List<string> ids = options.VersionMetadataIds
                            .Where(id => !string.IsNullOrEmpty(id))
                            .ToList();
                        native.VersionMetadataIds = marshalled.AllocStringArray(ids);
                        native.VersionMetadataIdCount = new UIntPtr((uint)ids.Count);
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
