/*
 * Nodestone Client SDK — .NET binding: the client handle.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

using System;
using System.Collections.Generic;
using System.Linq;
using System.Runtime.InteropServices;

namespace Nodestone
{
    /// <summary>
    /// The SDK handle: the managed wrapper around a native
    /// <c>NodestoneClient*</c>.
    /// </summary>
    /// <remarks>
    /// <para>
    /// One client per cache directory. The native object is thread-safe but its
    /// batch calls are serialised, so a launcher should use one client and one
    /// worker thread rather than a client per download.
    /// </para>
    /// <para>
    /// Lifetime: <see cref="Create"/> starts a libtorrent session that runs a
    /// background thread until the client is disposed. Call <see cref="Shutdown"/>
    /// before process exit to flush session state deterministically;
    /// <see cref="Dispose"/> calls it if it was not already called.
    /// </para>
    /// <para>
    /// <b>Ownership.</b> Every resource the SDK hands out is released on every
    /// path: managed strings are copied out of native memory before
    /// <c>nodestone_string_free</c> / <c>nodestone_torrent_meta_free</c> /
    /// <c>nodestone_delivery_result_free</c> / <c>nodestone_batch_result_free</c> /
    /// <c>nodestone_seed_version_result_free</c> runs, and each of those frees sits
    /// in a <c>finally</c> so a decoding exception cannot leak it.
    /// </para>
    /// </remarks>
    public sealed class NodestoneClient : IDisposable
    {
        /// <summary>Level 0 diagnostics, mirroring the C ABI's <c>NS_LOG_INFO</c>.</summary>
        public const int LogInfo = 0;

        /// <summary>Level 1 diagnostics, mirroring the C ABI's <c>NS_LOG_WARNING</c>.</summary>
        public const int LogWarning = 1;

        /// <summary>Level 2 diagnostics, mirroring the C ABI's <c>NS_LOG_ERROR</c>.</summary>
        public const int LogError = 2;

        private readonly object m_gate = new object();
        private IntPtr m_handle;
        private bool m_shutdownCalled;

        // --- delegates kept alive for native code ----------------------------
        //
        // A delegate passed to native code degrades to a bare function pointer.
        // If the only managed reference to it is a local variable, the GC may
        // collect it while native code still holds the pointer, and the next
        // callback jumps into freed memory. These two fields are the GC roots
        // that prevent exactly that, and neither is cleared before the native
        // handle has been destroyed.
        private NativeMethods.LogCallbackNative? m_logCallbackNative;
        private NativeMethods.ProgressCallbackNative? m_progressCallbackNative;

        private LogCallback? m_logCallback;
        private ProgressCallback? m_progressCallback;

        // Set by the progress trampoline when the managed handler threw. Read
        // after the native call returns so the exception can be rethrown on the
        // caller's thread — a managed exception must never unwind through native
        // frames.
        private Exception? m_progressException;

        private NodestoneClient(IntPtr handle)
        {
            m_handle = handle;

            // One trampoline per client, created eagerly and rooted immediately.
            m_logCallbackNative = OnNativeLog;
            m_progressCallbackNative = OnNativeProgress;
        }

        // =====================================================================
        // Creation and disposal
        // =====================================================================

        /// <summary>
        /// Creates the client and starts its BitTorrent session.
        /// </summary>
        /// <param name="provider">Namespace, sources and public keys — the trust root.</param>
        /// <param name="cacheDir">Where <c>.nodestone/</c> lives (database and torrent files).</param>
        /// <param name="downloadDir">Where resolved files are written.</param>
        /// <param name="options">Tuning, or null for the SDK defaults.</param>
        /// <returns>A live client.</returns>
        /// <exception cref="ArgumentNullException">A required argument is null.</exception>
        /// <exception cref="NodestoneException">
        /// The native call failed — <see cref="ErrorCode.InvalidArgument"/> for an
        /// unusable argument, <see cref="ErrorCode.StorageFailure"/> when the cache
        /// cannot be opened.
        /// </exception>
        public static NodestoneClient Create(
            Provider provider,
            string cacheDir,
            string downloadDir,
            NodestoneOptions? options = null)
        {
            if (provider == null) throw new ArgumentNullException(nameof(provider));

            // The multi-provider path marshals exactly this descriptor, so the
            // single-provider case is that call with one entry: one copy of the
            // allocation and error handling rather than two that can drift.
            return Create(new[] { provider }, cacheDir, downloadDir, options);
        }

        /// <summary>
        /// Creates a client that serves several providers at once.
        /// </summary>
        /// <param name="providers">
        /// The providers to serve, in resolution order. At least one; their
        /// namespaces must all be distinct.
        /// </param>
        /// <param name="cacheDir">Where <c>.nodestone/</c> lives (database and torrent files).</param>
        /// <param name="downloadDir">Where resolved files are written.</param>
        /// <param name="options">Tuning, or null for the SDK defaults.</param>
        /// <returns>A live client.</returns>
        /// <exception cref="ArgumentNullException">A required argument is null.</exception>
        /// <exception cref="ArgumentException">
        /// The sequence is empty or contains a null entry.
        /// </exception>
        /// <exception cref="NodestoneException">
        /// <see cref="ErrorCode.InvalidArgument"/> when two providers share a
        /// namespace, or <see cref="ErrorCode.StorageFailure"/> when the cache
        /// cannot be opened.
        /// </exception>
        /// <remarks>
        /// A URL published by an earlier provider is resolved against it, and only
        /// when no provider knows it does the lookup fail. Each provider keeps its
        /// own namespace, source list and trust root, so one client can serve the
        /// official Minecraft manifest alongside a self-hosted one without either
        /// being able to impersonate the other.
        /// </remarks>
        public static NodestoneClient Create(
            IEnumerable<Provider> providers,
            string cacheDir,
            string downloadDir,
            NodestoneOptions? options = null)
        {
            if (providers == null) throw new ArgumentNullException(nameof(providers));
            if (cacheDir == null) throw new ArgumentNullException(nameof(cacheDir));
            if (downloadDir == null) throw new ArgumentNullException(nameof(downloadDir));

            List<Provider> providerList = new List<Provider>();
            foreach (Provider provider in providers)
            {
                if (provider == null)
                    throw new ArgumentException(
                        "A provider sequence cannot contain null entries.", nameof(providers));
                providerList.Add(provider);
            }
            if (providerList.Count == 0)
                throw new ArgumentException("At least one provider is required.", nameof(providers));

            // Every buffer the native call borrows is allocated here and released
            // in the finally block, which runs only after the SDK has copied what
            // it needs (the header says the pointers are borrowed for the duration
            // of the call and are copied internally).
            List<IntPtr> owned = new List<IntPtr>();
            NodestoneOptions.Marshalled? marshalledOptions = null;

            try
            {
                // The native side takes an array of NodestoneProvider, which is not
                // blittable (it holds pointers), so the array is laid out by hand at
                // the native element size. Marshal.SizeOf is used rather than
                // hand-counted bytes so the stride always matches what the native
                // side will read.
                int elementSize = Marshal.SizeOf<NativeMethods.NodestoneProvider>();
                IntPtr nativeProviders = Marshal.AllocHGlobal(elementSize * providerList.Count);
                owned.Add(nativeProviders);

                for (int i = 0; i < providerList.Count; ++i)
                {
                    NativeMethods.NodestoneProvider entry =
                        ToNativeProvider(owned, providerList[i]);
                    Marshal.StructureToPtr(entry, nativeProviders + (i * elementSize), false);
                }

                marshalledOptions = NodestoneOptions.Marshalled.Create(options);
                NativeMethods.NativeOptions nativeOptions = marshalledOptions.Native;

                IntPtr cacheDirPtr = AllocUtf8(owned, cacheDir);
                IntPtr downloadDirPtr = AllocUtf8(owned, downloadDir);

                NativeMethods.NodestoneError error = NativeMethods.NewError();
                IntPtr handle = NativeMethods.nodestone_client_create_multi(
                    nativeProviders, Count(providerList.Count), cacheDirPtr, downloadDirPtr,
                    ref nativeOptions, ref error);

                if (handle == IntPtr.Zero) throw NativeMethods.DecodeError(error);

                return new NodestoneClient(handle);
            }
            finally
            {
                marshalledOptions?.Dispose();
                foreach (IntPtr block in owned)
                {
                    if (block != IntPtr.Zero) Marshal.FreeHGlobal(block);
                }
            }
        }

        /// <summary>
        /// Shuts the session down and releases the native handle. Idempotent, and
        /// safe to call on an already-disposed client.
        /// </summary>
        public void Dispose()
        {
            GC.SuppressFinalize(this);
            lock (m_gate)
            {
                if (m_handle == IntPtr.Zero) return;

                IntPtr handle = m_handle;

                // Zero the handle first: the log trampoline keys off it, so from
                // here on it is a no-op even if the session fires one more log
                // line on its own thread while shutting down. The delegate objects
                // themselves stay rooted for the whole call, which is what keeps
                // the function pointer valid.
                m_handle = IntPtr.Zero;

                try
                {
                    // Flush session state deterministically before tearing the
                    // handle down. The destructor would do it too, but doing it
                    // explicitly is what the C++ API documents as the correct
                    // shutdown path for a process that is about to exit.
                    if (!m_shutdownCalled)
                    {
                        try
                        {
                            NativeMethods.nodestone_client_shutdown(handle);
                        }
                        catch
                        {
                            // Shutdown is best-effort by definition.
                        }
                        m_shutdownCalled = true;
                    }

                    NativeMethods.nodestone_client_destroy(handle);
                }
                finally
                {
                    // Only now can the native side no longer reach into this
                    // object, so the roots can be dropped.
                    m_logCallbackNative = null;
                    m_progressCallbackNative = null;
                    m_logCallback = null;
                    m_progressCallback = null;
                    m_progressException = null;
                    m_shutdownCalled = true;
                }
            }
        }

        /// <summary>
        /// Releases the native handle if the caller forgot to.
        ///
        /// A client owns a libtorrent session, its threads and a cache directory;
        /// leaving that to process exit means a launcher that drops its last
        /// reference leaks the session and never flushes its state. The finalizer
        /// runs the same path Dispose does, which is safe because everything it
        /// touches is native state the handle owns.
        /// </summary>
        ~NodestoneClient() { Dispose(); }

        /// <summary>
        /// Stops the libtorrent session and flushes resume data, without releasing
        /// the handle. Safe to call more than once; <see cref="Dispose"/> calls it
        /// if needed.
        /// </summary>
        /// <remarks>
        /// After this call the client is unusable for further downloads, but the
        /// handle remains valid until <see cref="Dispose"/>.
        /// </remarks>
        public void Shutdown()
        {
            lock (m_gate)
            {
                if (m_handle == IntPtr.Zero || m_shutdownCalled) return;
                NativeMethods.nodestone_client_shutdown(m_handle);
                m_shutdownCalled = true;
            }
        }

        // =====================================================================
        // Manifest
        // =====================================================================

        /// <summary>
        /// Fetches and verifies <c>latest.json</c>, replacing the cached state.
        /// </summary>
        /// <returns>The revision that is now in effect.</returns>
        /// <exception cref="NodestoneException">
        /// Every configured source failed one of the four protocol checks
        /// (<see cref="ErrorCode.NoUsableSource"/>); the manifest was rejected
        /// (<see cref="ErrorCode.ManifestRejected"/>); or it tried to roll the cache
        /// back (<see cref="ErrorCode.RevisionRollback"/>).
        /// </exception>
        /// <remarks>
        /// Applies all four protocol checks — signature, filetype, namespace and
        /// the anti-rollback revision comparison — against every configured source
        /// until one passes. A source that fails any check is abandoned and the
        /// next is tried.
        /// </remarks>
        public long RefreshManifest()
        {
            IntPtr handle = Handle;
            NativeMethods.NodestoneError error = NativeMethods.NewError();
            int status = NativeMethods.nodestone_client_refresh_manifest(handle, out long revision,
                                                                        ref error);
            if (status != (int)ErrorCode.Ok) throw NativeMethods.DecodeError(error);
            return revision;
        }

        /// <summary>
        /// The revision currently cached locally, or -1 when nothing is cached.
        /// Does not throw and does not report errors.
        /// </summary>
        public long LocalRevision => NativeMethods.nodestone_client_local_revision(Handle);

        /// <summary>
        /// Lists every torrent the current manifest publishes.
        /// </summary>
        /// <returns>
        /// One entry per torrent, in the order the manifest carries them.
        /// </returns>
        /// <exception cref="NodestoneException">
        /// The manifest could not be fetched or verified
        /// (<see cref="ErrorCode.NoUsableSource"/>, <see cref="ErrorCode.ManifestRejected"/>,
        /// <see cref="ErrorCode.RevisionRollback"/>), or the SDK ran out of memory
        /// building the listing (<see cref="ErrorCode.Internal"/>).
        /// </exception>
        /// <remarks>
        /// <para>
        /// The listing is derived from the signature-verified manifest, so this
        /// fetches and verifies <c>latest.json</c> first if the cache is cold — the
        /// same work <see cref="RefreshManifest"/> does, but without changing
        /// anything the caller can observe. There is no network cost once the
        /// manifest is cached.
        /// </para>
        /// <para>
        /// Everything is copied out before <c>nodestone_torrent_listing_free()</c>
        /// runs, and that free happens in a <c>finally</c>, so a decode that throws
        /// cannot leak the native array. The entries are plain managed objects and
        /// nothing has to be released afterwards.
        /// </para>
        /// </remarks>
        public IReadOnlyList<TorrentListing> ListTorrents()
        {
            IntPtr handle = Handle;
            NativeMethods.NodestoneError error = NativeMethods.NewError();
            NativeMethods.NodestoneTorrentListingResult native = default;

            try
            {
                int status = NativeMethods.nodestone_client_list_torrents(handle, ref native,
                                                                          ref error);
                if (status != (int)ErrorCode.Ok) throw NativeMethods.DecodeError(error);

                return ReadTorrentListings(ref native);
            }
            finally
            {
                // Safe on the zeroed struct a failed call leaves behind, which is
                // why the default-initialised value needs no special case here.
                NativeMethods.nodestone_torrent_listing_free(ref native);
            }
        }

        // =====================================================================
        // Options
        // =====================================================================

        /// <summary>
        /// Applies <paramref name="options"/> to the live client.
        /// </summary>
        /// <param name="options">The knobs to change.</param>
        /// <exception cref="ArgumentNullException"><paramref name="options"/> is null.</exception>
        /// <exception cref="NodestoneException">
        /// <see cref="ErrorCode.InvalidArgument"/> when the call tries to change a
        /// knob that is fixed once the client exists (the session state path, the
        /// listen port range, the extra trackers), or when a value is out of range.
        /// </exception>
        /// <remarks>
        /// <para>
        /// This is a knob change, not a reset: a property left null is marshalled
        /// as the ABI's "leave this alone" value — 0 for every numeric field,
        /// <c>NULL</c> for every string and list — so the client keeps whatever it
        /// is running with, including values a previous call or the create call
        /// installed. Only the properties that are set move.
        /// </para>
        /// <para>
        /// The knobs that can change at runtime take effect immediately — HTTP
        /// timeouts, the tracker and DHT/LSD switches, the web-seed limits and
        /// switch cost, the parallel-torrent cap, metadata verification and the
        /// upload budget.
        /// </para>
        /// <para>
        /// It is deliberately <em>not</em> a restart: the libtorrent session is not
        /// torn down, so a knob the session consumed at construction keeps its old
        /// value until the client is recreated. Use
        /// <see cref="OptionsJson"/> to see what is actually in force rather than
        /// assuming the call took.
        /// </para>
        /// </remarks>
        public void SetOptions(NodestoneOptions options)
        {
            if (options == null) throw new ArgumentNullException(nameof(options));

            IntPtr handle = Handle;
            NativeMethods.NodestoneError error = NativeMethods.NewError();
            using (NodestoneOptions.Marshalled marshalled =
                NodestoneOptions.Marshalled.Create(options))
            {
                NativeMethods.NativeOptions native = marshalled.Native;
                int status = NativeMethods.nodestone_client_set_options(
                    handle, ref native, ref error);
                if (status != (int)ErrorCode.Ok) throw NativeMethods.DecodeError(error);
            }
        }

        /// <summary>
        /// The options the client is actually running with, as a JSON object.
        /// </summary>
        /// <exception cref="NodestoneException">The SDK could not build the document.</exception>
        /// <remarks>
        /// <para>
        /// JSON rather than a struct because the option strings would each need a
        /// documented owner. The counterpart to <see cref="SetOptions"/>: a
        /// launcher persists this to tell the user what is in force, and it is what
        /// makes "the knob was accepted but the session already consumed the old
        /// value" visible instead of silent.
        /// </para>
        /// <para>
        /// The document is the SDK's own serialisation, not a re-encoding by this
        /// binding, but it uses the same numbering that
        /// <see cref="SetOptions"/> accepts: <c>source_filter</c> appears as
        /// 1..3 and <c>metadata_verification</c> as 1..4, the ABI values rather
        /// than the C++ enum's 0-based ones, so the document round-trips through
        /// <see cref="NodestoneOptions.SourceFilter"/> and
        /// <see cref="NodestoneOptions.MetadataVerification"/> unchanged.
        /// Booleans are reported as JSON <c>true</c> / <c>false</c>.
        /// </para>
        /// </remarks>
        public string OptionsJson()
        {
            IntPtr handle = Handle;
            NativeMethods.NodestoneError error = NativeMethods.NewError();
            IntPtr outJson = IntPtr.Zero;
            try
            {
                int status = NativeMethods.nodestone_client_options_json(
                    handle, out outJson, ref error);
                if (status != (int)ErrorCode.Ok) throw NativeMethods.DecodeError(error);
                return NativeMethods.ReadUtf8(outJson);
            }
            finally
            {
                // "The text is owned by the caller; release it with
                // nodestone_string_free()."
                if (outJson != IntPtr.Zero) NativeMethods.nodestone_string_free(outJson);
            }
        }

        // =====================================================================
        // Providers
        // =====================================================================

        /// <summary>
        /// Registers one more provider on this client.
        /// </summary>
        /// <param name="provider">The provider to add.</param>
        /// <exception cref="ArgumentNullException"><paramref name="provider"/> is null.</exception>
        /// <exception cref="NodestoneException">
        /// <see cref="ErrorCode.InvalidArgument"/> when a provider with the same
        /// namespace is already registered.
        /// </exception>
        /// <remarks>
        /// The new provider's manifest is not fetched until the next
        /// <see cref="RefreshManifest"/>; its cached state, if any, is usable at
        /// once.
        /// </remarks>
        public void AddProvider(Provider provider)
        {
            if (provider == null) throw new ArgumentNullException(nameof(provider));

            IntPtr handle = Handle;
            List<IntPtr> owned = new List<IntPtr>();
            try
            {
                NativeMethods.NodestoneProvider nativeProvider =
                    ToNativeProvider(owned, provider);
                NativeMethods.NodestoneError error = NativeMethods.NewError();
                int status = NativeMethods.nodestone_client_add_provider(
                    handle, ref nativeProvider, ref error);
                if (status != (int)ErrorCode.Ok) throw NativeMethods.DecodeError(error);
            }
            finally
            {
                foreach (IntPtr block in owned)
                {
                    if (block != IntPtr.Zero) Marshal.FreeHGlobal(block);
                }
            }
        }

        /// <summary>
        /// The providers this client serves, in resolution order.
        /// </summary>
        /// <remarks>
        /// A snapshot: each call walks the native provider table and copies every
        /// descriptor out, so the returned list does not change when
        /// <see cref="AddProvider"/> runs later.
        /// </remarks>
        public IReadOnlyList<Provider> Providers
        {
            get
            {
                IntPtr handle = Handle;
                int count = ToInt(NativeMethods.nodestone_client_provider_count(handle));
                List<Provider> providers = new List<Provider>(count);

                for (int i = 0; i < count; ++i)
                {
                    NativeMethods.NodestoneProviderInfo info = default;
                    NativeMethods.NodestoneError error = NativeMethods.NewError();
                    int status = NativeMethods.nodestone_client_provider_at(
                        handle, Count(i), ref info, ref error);

                    try
                    {
                        if (status != (int)ErrorCode.Ok) throw NativeMethods.DecodeError(error);

                        providers.Add(new Provider(
                            NativeMethods.ReadUtf8(info.NamespaceId),
                            ReadStringArray(info.Urls, info.UrlCount),
                            ReadStringArray(info.MinisignKeys, info.KeyCount),
                            info.AllowLegacySignatures != 0));
                    }
                    finally
                    {
                        // Documented safe on a zeroed descriptor, so this runs on the
                        // failure path too and the ownership rule stays in one place.
                        NativeMethods.nodestone_provider_info_free(ref info);
                    }
                }

                return providers.AsReadOnly();
            }
        }

        /// <summary>
        /// The manifest revision cached for one namespace, or -1 when nothing is
        /// cached. Does not throw and does not report errors.
        /// </summary>
        /// <param name="namespaceId">The namespace to look up, e.g. <c>minecraft</c>.</param>
        /// <exception cref="ArgumentNullException"><paramref name="namespaceId"/> is null.</exception>
        public long ProviderRevision(string namespaceId)
        {
            if (namespaceId == null) throw new ArgumentNullException(nameof(namespaceId));

            IntPtr handle = Handle;
            IntPtr name = Utf8Helper.AllocString(namespaceId);
            try
            {
                return NativeMethods.nodestone_client_provider_revision(handle, name);
            }
            finally
            {
                Marshal.FreeHGlobal(name);
            }
        }

        // =====================================================================
        // Resolution
        // =====================================================================

        /// <summary>
        /// Resolves one Mojang-original URL to a torrent entry, or to a single
        /// inline file.
        /// </summary>
        /// <param name="origUrl">An official URL, e.g.
        /// <c>https://piston-meta.mojang.com/v1/packages/....json</c>.</param>
        /// <returns>The tagged result; check <see cref="DeliveryResult.Kind"/>.</returns>
        /// <exception cref="NodestoneException">
        /// <see cref="ErrorCode.NotFound"/> when the URL is not in the manifest; the
        /// exception carries <see cref="NodestoneException.OrigUrl"/>,
        /// <see cref="NodestoneException.Nsfid"/> and
        /// <see cref="NodestoneException.LocalRevision"/>.
        /// </exception>
        /// <remarks>
        /// This does not download the file. It is the call to use when a launcher
        /// only wants the torrent — for example to pre-fetch a whole game version.
        /// </remarks>
        public DeliveryResult GetTorrentForUrl(string origUrl)
        {
            if (origUrl == null) throw new ArgumentNullException(nameof(origUrl));

            IntPtr handle = Handle;
            IntPtr url = Utf8Helper.AllocString(origUrl);
            try
            {
                NativeMethods.NodestoneDeliveryResult native = default;
                NativeMethods.NodestoneError error = NativeMethods.NewError();
                int status = NativeMethods.nodestone_client_get_torrent_for_url(
                    handle, url, ref native, ref error);

                // The native side zeroes the result before the call and fills it
                // only on success, so a failure leaves nothing to free — but the
                // free is unconditional anyway: it is documented safe on a zeroed
                // struct and that keeps the ownership rule in one place.
                try
                {
                    if (status != (int)ErrorCode.Ok) throw NativeMethods.DecodeError(error);
                    return ReadDeliveryResult(ref native);
                }
                finally
                {
                    NativeMethods.nodestone_delivery_result_free(ref native);
                }
            }
            finally
            {
                Marshal.FreeHGlobal(url);
            }
        }

        /// <summary>
        /// Resolves a 64-hex Target Hash from the current manifest.
        /// </summary>
        /// <param name="torrentHash">The BitTorrent v2 info-hash.</param>
        /// <param name="targetPath">
        /// Destination for the case where the entry turns out to be a raw file, or
        /// null to derive it.
        /// </param>
        /// <returns>The tagged result; check <see cref="DeliveryResult.Kind"/>.</returns>
        /// <exception cref="NodestoneException">
        /// <see cref="ErrorCode.NotFound"/>, <see cref="ErrorCode.TorrentUnavailable"/>
        /// or <see cref="ErrorCode.TorrentInvalid"/>.
        /// </exception>
        public DeliveryResult GetTorrent(string torrentHash, string? targetPath = null)
        {
            if (torrentHash == null) throw new ArgumentNullException(nameof(torrentHash));

            IntPtr handle = Handle;
            IntPtr hash = Utf8Helper.AllocString(torrentHash);
            IntPtr target = Utf8Helper.AllocString(targetPath);
            try
            {
                NativeMethods.NodestoneDeliveryResult native = default;
                NativeMethods.NodestoneError error = NativeMethods.NewError();
                int status = NativeMethods.nodestone_client_get_torrent(
                    handle, hash, target, ref native, ref error);

                try
                {
                    if (status != (int)ErrorCode.Ok) throw NativeMethods.DecodeError(error);
                    return ReadDeliveryResult(ref native);
                }
                finally
                {
                    NativeMethods.nodestone_delivery_result_free(ref native);
                }
            }
            finally
            {
                Marshal.FreeHGlobal(hash);
                if (target != IntPtr.Zero) Marshal.FreeHGlobal(target);
            }
        }

        /// <summary>
        /// Resolves one origin URL to the local path it occupies.
        /// </summary>
        /// <param name="origUrl">An official URL.</param>
        /// <param name="targetPath">Destination, or null to derive it from the URL path.</param>
        /// <returns>The path the file occupies or will occupy.</returns>
        /// <exception cref="NodestoneException">
        /// <see cref="ErrorCode.NotFound"/> when the URL is not in the manifest.
        /// </exception>
        /// <remarks>
        /// The file is <em>not</em> necessarily downloaded; use
        /// <see cref="DownloadFiles"/> for that. This is the cheap call a launcher
        /// makes for every entry of an asset index to decide whether the file
        /// already exists.
        /// </remarks>
        public string GetFile(string origUrl, string? targetPath = null)
        {
            if (origUrl == null) throw new ArgumentNullException(nameof(origUrl));

            IntPtr handle = Handle;
            IntPtr url = Utf8Helper.AllocString(origUrl);
            IntPtr target = Utf8Helper.AllocString(targetPath);
            try
            {
                NativeMethods.NodestoneError error = NativeMethods.NewError();
                IntPtr outPath = IntPtr.Zero;
                try
                {
                    int status = NativeMethods.nodestone_client_get_file(
                        handle, url, target, out outPath, ref error);
                    if (status != (int)ErrorCode.Ok) throw NativeMethods.DecodeError(error);
                    return NativeMethods.ReadUtf8(outPath);
                }
                finally
                {
                    // Header: "The returned string is owned by the caller
                    // (release with nodestone_string_free)."
                    if (outPath != IntPtr.Zero) NativeMethods.nodestone_string_free(outPath);
                }
            }
            finally
            {
                Marshal.FreeHGlobal(url);
                if (target != IntPtr.Zero) Marshal.FreeHGlobal(target);
            }
        }

        /// <summary>
        /// Batch form of <see cref="GetFile"/>: resolves every URL and returns the
        /// mapping, with unresolvable URLs reported as failures.
        /// </summary>
        /// <param name="origUrls">The official URLs to resolve.</param>
        /// <returns>
        /// The mapping, with one entry per URL that resolved and a
        /// <see cref="BatchResult.Failures"/> entry per URL that did not. The call
        /// itself only throws for SDK-level problems.
        /// </returns>
        /// <exception cref="NodestoneException">A client-level failure.</exception>
        public BatchResult GetFiles(IEnumerable<string> origUrls)
        {
            if (origUrls == null) throw new ArgumentNullException(nameof(origUrls));

            List<string> urls = NormalizeUrls(origUrls);
            IntPtr handle = Handle;

            List<IntPtr> owned = new List<IntPtr>();
            try
            {
                IntPtr array = AllocStringArray(owned, urls);

                NativeMethods.NodestoneBatchResult native = default;
                NativeMethods.NodestoneError error = NativeMethods.NewError();
                int status = NativeMethods.nodestone_client_get_files(
                    handle, array, Count(urls.Count), ref native, ref error);

                try
                {
                    if (status != (int)ErrorCode.Ok) throw NativeMethods.DecodeError(error);
                    return ReadBatchResult(ref native);
                }
                finally
                {
                    NativeMethods.nodestone_batch_result_free(ref native);
                }
            }
            finally
            {
                foreach (IntPtr block in owned)
                {
                    if (block != IntPtr.Zero) Marshal.FreeHGlobal(block);
                }
            }
        }

        // =====================================================================
        // Download
        // =====================================================================

        /// <summary>
        /// Downloads a set of resolved files, grouped by torrent internally.
        /// </summary>
        /// <param name="requests">What to download and where to put it.</param>
        /// <param name="onProgress">Optional progress sink; see <see cref="ProgressCallback"/>.</param>
        /// <param name="cancel">
        /// Optional cooperative cancellation flag, polled by the SDK from its own
        /// thread. Pass null when no cancellation is needed.
        /// </param>
        /// <returns>The batch outcome.</returns>
        /// <exception cref="NodestoneException">
        /// <see cref="ErrorCode.Cancelled"/> when <paramref name="cancel"/> trips or
        /// the progress callback asks to stop; <see cref="ErrorCode.DownloadFailed"/>
        /// when fail-fast is on and any file fails.
        /// </exception>
        /// <remarks>
        /// Pieces come from the torrent's HTTP web seeds (the origin plus any
        /// mirrors declared in the torrent) and, when available, from BitTorrent
        /// peers. Both the <c>.json</c> prerequisites and the asset payloads can be
        /// passed in one call; the SDK orders them internally.
        /// </remarks>
        public BatchResult DownloadFiles(
            IEnumerable<FileRequest> requests,
            ProgressCallback? onProgress = null,
            CancellationFlag? cancel = null)
        {
            if (requests == null) throw new ArgumentNullException(nameof(requests));

            List<FileRequest> list = new List<FileRequest>(requests);
            List<IntPtr> owned = new List<IntPtr>();
            IntPtr structs = IntPtr.Zero;
            IntPtr handle = Handle;

            try
            {
                int elementSize = Marshal.SizeOf<NativeMethods.NodestoneFileRequest>();
                if (list.Count > 0)
                {
                    structs = Marshal.AllocHGlobal(elementSize * list.Count);
                    owned.Add(structs);

                    for (int i = 0; i < list.Count; ++i)
                    {
                        NativeMethods.NodestoneFileRequest native =
                            new NativeMethods.NodestoneFileRequest
                            {
                                NsfidOrUrl = AllocUtf8(owned, list[i].NsfidOrUrl),
                                TargetPath = list[i].TargetPath == null
                                    ? IntPtr.Zero
                                    : AllocUtf8(owned, list[i].TargetPath),
                            };
                        Marshal.StructureToPtr(native, structs + (i * elementSize), false);
                    }
                }

                return RunBatchWithProgress(
                    (IntPtr cancelFlag,
                     ref NativeMethods.NodestoneBatchResult outResult,
                     ref NativeMethods.NodestoneError outError) =>
                        NativeMethods.nodestone_client_download_files(
                            handle, structs, Count(list.Count), m_progressCallbackNative,
                            IntPtr.Zero, cancelFlag, ref outResult, ref outError),
                    onProgress,
                    cancel);
            }
            finally
            {
                foreach (IntPtr block in owned)
                {
                    if (block != IntPtr.Zero) Marshal.FreeHGlobal(block);
                }
            }
        }

        /// <summary>
        /// Convenience wrapper: resolve and download every URL in one call.
        /// </summary>
        /// <param name="origUrls">The official URLs to fetch.</param>
        /// <param name="onProgress">Optional progress sink.</param>
        /// <param name="cancel">Optional cooperative cancellation flag.</param>
        /// <returns>The batch outcome.</returns>
        /// <exception cref="NodestoneException">As <see cref="DownloadFiles"/>.</exception>
        /// <remarks>
        /// Use this for the "download the whole game" path. Use the two-step
        /// <see cref="GetFiles"/> + <see cref="DownloadFiles"/> form when the
        /// launcher wants to show progress per manifest section.
        /// </remarks>
        public BatchResult FetchFiles(
            IEnumerable<string> origUrls,
            ProgressCallback? onProgress = null,
            CancellationFlag? cancel = null)
        {
            if (origUrls == null) throw new ArgumentNullException(nameof(origUrls));

            List<string> urls = NormalizeUrls(origUrls);
            List<IntPtr> owned = new List<IntPtr>();
            IntPtr handle = Handle;

            try
            {
                IntPtr array = AllocStringArray(owned, urls);

                return RunBatchWithProgress(
                    (IntPtr cancelFlag,
                     ref NativeMethods.NodestoneBatchResult outResult,
                     ref NativeMethods.NodestoneError outError) =>
                        NativeMethods.nodestone_client_fetch_files(
                            handle, array, Count(urls.Count), m_progressCallbackNative,
                            IntPtr.Zero, cancelFlag, ref outResult, ref outError),
                    onProgress,
                    cancel);
            }
            finally
            {
                foreach (IntPtr block in owned)
                {
                    if (block != IntPtr.Zero) Marshal.FreeHGlobal(block);
                }
            }
        }

        // =====================================================================
        // Seeding
        // =====================================================================

        /// <summary>
        /// Seeds a torrent whose payload is already on disk and returns its v2
        /// info-hash.
        /// </summary>
        /// <param name="torrentFile">
        /// The .torrent to serve. As a convenience a bare 64-hex Target Hash is
        /// also accepted, in which case the SDK's own cached copy is used.
        /// </param>
        /// <param name="savePath">
        /// The directory the payload paths are relative to, or null to let the
        /// SDK use the download directory.
        /// </param>
        /// <param name="contentPath">
        /// The payload itself — the file for a single-file torrent, the root
        /// directory for a multi-file one — or null. When given it overrides
        /// <paramref name="savePath"/>.
        /// </param>
        /// <returns>The 64-hex v2 info-hash of the torrent now being seeded.</returns>
        /// <exception cref="ArgumentNullException"><paramref name="torrentFile"/> is null.</exception>
        /// <exception cref="NodestoneException">
        /// <see cref="ErrorCode.InvalidArgument"/> for an empty or unusable
        /// payload path, <see cref="ErrorCode.StorageFailure"/> when the
        /// .torrent cannot be read, or <see cref="ErrorCode.TorrentInvalid"/>
        /// when it does not parse or carries no BitTorrent v2 info-hash.
        /// </exception>
        /// <remarks>
        /// This is the mirror image of <see cref="DownloadFiles"/>: the client
        /// keeps a torrent loaded so other nodes can pull pieces from it. Adding
        /// one is cheap — libtorrent re-checks the payload on its own thread — so
        /// the interesting state lives in <see cref="SeedStatus(string)"/>, not
        /// in this call's result. The payload is verified against the .torrent,
        /// never trusted: a file that does not match simply never reaches a
        /// complete state.
        /// </remarks>
        public string SeedTorrent(string torrentFile, string? savePath = null, string? contentPath = null)
        {
            if (torrentFile == null) throw new ArgumentNullException(nameof(torrentFile));

            IntPtr handle = Handle;
            IntPtr torrent = Utf8Helper.AllocString(torrentFile);
            // AllocString yields IntPtr.Zero for null, which is exactly the C
            // ABI's "derive it for me" signal for both optional paths.
            IntPtr save = Utf8Helper.AllocString(savePath);
            IntPtr content = Utf8Helper.AllocString(contentPath);
            try
            {
                NativeMethods.NodestoneError error = NativeMethods.NewError();
                IntPtr outHash = IntPtr.Zero;
                try
                {
                    int status = NativeMethods.nodestone_client_seed_torrent(
                        handle, torrent, save, content, out outHash, ref error);
                    if (status != (int)ErrorCode.Ok) throw NativeMethods.DecodeError(error);
                    return NativeMethods.ReadUtf8(outHash);
                }
                finally
                {
                    // "On success the returned string is owned by the caller and
                    // must be released with nodestone_string_free()."
                    if (outHash != IntPtr.Zero) NativeMethods.nodestone_string_free(outHash);
                }
            }
            finally
            {
                Marshal.FreeHGlobal(torrent);
                if (save != IntPtr.Zero) Marshal.FreeHGlobal(save);
                if (content != IntPtr.Zero) Marshal.FreeHGlobal(content);
            }
        }

        /// <summary>
        /// Reads the live state of a seeded torrent.
        /// </summary>
        /// <param name="torrentHash">The 64-hex v2 info-hash returned by <see cref="SeedTorrent"/>.</param>
        /// <returns>A detached snapshot, safe to keep.</returns>
        /// <exception cref="ArgumentNullException"><paramref name="torrentHash"/> is null.</exception>
        /// <exception cref="NodestoneException">
        /// <see cref="ErrorCode.TorrentUnavailable"/> when the hash is not one
        /// this client is seeding.
        /// </exception>
        /// <remarks>
        /// Cheap and non-blocking: it samples libtorrent's status, it does not
        /// advance the torrent. A daemon polls this on a timer and calls
        /// <see cref="ServiceSeed"/> when it has to give the session CPU time
        /// itself.
        /// </remarks>
        public SeedStatus SeedStatus(string torrentHash)
        {
            if (torrentHash == null) throw new ArgumentNullException(nameof(torrentHash));

            IntPtr handle = Handle;
            IntPtr hash = Utf8Helper.AllocString(torrentHash);
            try
            {
                NativeMethods.NodestoneSeedStatus native = default;
                NativeMethods.NodestoneError error = NativeMethods.NewError();
                int status = NativeMethods.nodestone_client_seed_status(
                    handle, hash, ref native, ref error);
                if (status != (int)ErrorCode.Ok) throw NativeMethods.DecodeError(error);
                return ReadSeedStatus(ref native);
            }
            finally
            {
                Marshal.FreeHGlobal(hash);
            }
        }

        /// <summary>
        /// Stops serving a seeded torrent without unloading it.
        /// </summary>
        /// <param name="torrentHash">The torrent to pause.</param>
        /// <exception cref="ArgumentNullException"><paramref name="torrentHash"/> is null.</exception>
        /// <exception cref="NodestoneException">The SDK could not pause the torrent.</exception>
        /// <remarks>
        /// Connected peers are dropped; reopening is <see cref="ResumeSeed"/> and
        /// is immediate, because the torrent and its resume data stay in the
        /// session.
        /// </remarks>
        public void PauseSeed(string torrentHash)
        {
            if (torrentHash == null) throw new ArgumentNullException(nameof(torrentHash));

            IntPtr handle = Handle;
            IntPtr hash = Utf8Helper.AllocString(torrentHash);
            try
            {
                NativeMethods.NodestoneError error = NativeMethods.NewError();
                int status = NativeMethods.nodestone_client_pause_seed(handle, hash, ref error);
                if (status != (int)ErrorCode.Ok) throw NativeMethods.DecodeError(error);
            }
            finally
            {
                Marshal.FreeHGlobal(hash);
            }
        }

        /// <summary>Resumes a seed paused by <see cref="PauseSeed"/>.</summary>
        /// <param name="torrentHash">The torrent to resume.</param>
        /// <exception cref="ArgumentNullException"><paramref name="torrentHash"/> is null.</exception>
        /// <exception cref="NodestoneException">The SDK could not resume the torrent.</exception>
        public void ResumeSeed(string torrentHash)
        {
            if (torrentHash == null) throw new ArgumentNullException(nameof(torrentHash));

            IntPtr handle = Handle;
            IntPtr hash = Utf8Helper.AllocString(torrentHash);
            try
            {
                NativeMethods.NodestoneError error = NativeMethods.NewError();
                int status = NativeMethods.nodestone_client_resume_seed(handle, hash, ref error);
                if (status != (int)ErrorCode.Ok) throw NativeMethods.DecodeError(error);
            }
            finally
            {
                Marshal.FreeHGlobal(hash);
            }
        }

        /// <summary>
        /// Advances one seeded torrent for at most <paramref name="runForMs"/>
        /// milliseconds and returns its status.
        /// </summary>
        /// <param name="torrentHash">The torrent to service.</param>
        /// <param name="runForMs">
        /// How long to spend serving; the SDK clamps it to 0..60000.
        /// </param>
        /// <returns>The torrent's state after the slice.</returns>
        /// <exception cref="ArgumentNullException"><paramref name="torrentHash"/> is null.</exception>
        /// <exception cref="NodestoneException">
        /// <see cref="ErrorCode.TorrentUnavailable"/> when the hash is not one
        /// this client is seeding.
        /// </exception>
        /// <remarks>
        /// Only useful in a process that does not otherwise give the session CPU
        /// time — a dedicated seeder daemon loops on this so every torrent makes
        /// progress without any single call blocking indefinitely. A launcher
        /// with a live session running does not need it.
        /// </remarks>
        public SeedStatus ServiceSeed(string torrentHash, int runForMs = 1000)
        {
            if (torrentHash == null) throw new ArgumentNullException(nameof(torrentHash));

            IntPtr handle = Handle;
            IntPtr hash = Utf8Helper.AllocString(torrentHash);
            try
            {
                NativeMethods.NodestoneSeedStatus native = default;
                NativeMethods.NodestoneError error = NativeMethods.NewError();
                int status = NativeMethods.nodestone_client_service_seed(
                    handle, hash, runForMs, ref native, ref error);
                if (status != (int)ErrorCode.Ok) throw NativeMethods.DecodeError(error);
                return ReadSeedStatus(ref native);
            }
            finally
            {
                Marshal.FreeHGlobal(hash);
            }
        }

        /// <summary>
        /// Stops seeding a torrent and removes it from the session.
        /// </summary>
        /// <param name="torrentHash">The torrent to stop.</param>
        /// <exception cref="ArgumentNullException"><paramref name="torrentHash"/> is null.</exception>
        /// <exception cref="NodestoneException">The SDK could not stop the torrent.</exception>
        /// <remarks>
        /// The payload on disk is kept: this is about stopping the upload, not
        /// about reclaiming space. Use <see cref="Prune"/> for the latter.
        /// </remarks>
        public void StopSeed(string torrentHash)
        {
            if (torrentHash == null) throw new ArgumentNullException(nameof(torrentHash));

            IntPtr handle = Handle;
            IntPtr hash = Utf8Helper.AllocString(torrentHash);
            try
            {
                NativeMethods.NodestoneError error = NativeMethods.NewError();
                int status = NativeMethods.nodestone_client_stop_seed(handle, hash, ref error);
                if (status != (int)ErrorCode.Ok) throw NativeMethods.DecodeError(error);
            }
            finally
            {
                Marshal.FreeHGlobal(hash);
            }
        }

        /// <summary>
        /// Seeds every file of one installed Minecraft version, in place.
        /// </summary>
        /// <param name="versionJson">
        /// Path to the version's JSON — <c>.minecraft/versions/&lt;id&gt;/&lt;id&gt;.json</c>.
        /// </param>
        /// <param name="seedDir">
        /// The game directory <c>libraries/</c> and <c>assets/</c> are resolved
        /// against, or null to use the version JSON's own directory.
        /// </param>
        /// <param name="fetchMissingMetadata">
        /// When true, download the asset index if the launcher has not written it
        /// yet, so an installation whose assets were never indexed can still be
        /// seeded.
        /// </param>
        /// <returns>A detached snapshot; the native result is released here.</returns>
        /// <exception cref="ArgumentNullException"><paramref name="versionJson"/> is null.</exception>
        /// <exception cref="NodestoneException">
        /// <see cref="ErrorCode.InvalidArgument"/> when the JSON path is unusable or
        /// the document does not parse; <see cref="ErrorCode.StorageFailure"/> on
        /// I/O failure while locating files.
        /// </exception>
        /// <remarks>
        /// <para>
        /// Nothing is copied: the client finds each file where the launcher already
        /// keeps it and seeds it in place, so the cache only gains torrent metadata.
        /// That is what makes seeding a whole version affordable for a launcher
        /// that would never duplicate several gigabytes.
        /// </para>
        /// <para>
        /// Seeding a version the launcher has not finished installing is not an
        /// error: the files that are not on disk come back in
        /// <see cref="SeedVersionResult.FilesMissing"/> and
        /// <see cref="SeedVersionResult.Missing"/>, and the files no torrent covers
        /// come back in <see cref="SeedVersionResult.FilesUnknown"/> and
        /// <see cref="SeedVersionResult.Unknown"/>. Call it again after an install
        /// completes rather than treating the first result as final.
        /// </para>
        /// </remarks>
        public SeedVersionResult SeedVersion(
            string versionJson, string? seedDir = null, bool fetchMissingMetadata = false)
        {
            if (versionJson == null) throw new ArgumentNullException(nameof(versionJson));

            IntPtr handle = Handle;
            // AllocString yields IntPtr.Zero for null, which is the C ABI's
            // "derive the game directory from the version JSON" signal.
            List<IntPtr> owned = new List<IntPtr>();
            NativeMethods.NodestoneSeedVersionResult native = default;
            try
            {
                IntPtr json = AllocUtf8(owned, versionJson);
                IntPtr dir = AllocUtf8(owned, seedDir);
                NativeMethods.NodestoneError error = NativeMethods.NewError();
                int status = NativeMethods.nodestone_client_seed_version(
                    handle, json, dir, fetchMissingMetadata ? 1 : 0, ref native, ref error);
                if (status != (int)ErrorCode.Ok) throw NativeMethods.DecodeError(error);
                return ReadSeedVersionResult(ref native);
            }
            finally
            {
                // Safe on a zeroed struct, which is what a failed call leaves
                // behind, so this runs even when the status check above threw.
                NativeMethods.nodestone_seed_version_result_free(ref native);
                foreach (IntPtr allocation in owned)
                {
                    if (allocation != IntPtr.Zero) Marshal.FreeHGlobal(allocation);
                }
            }
        }

        // =====================================================================
        // Housekeeping
        // =====================================================================

        /// <summary>
        /// Deletes cached torrents and cache rows that the current manifest no
        /// longer references.
        /// </summary>
        /// <exception cref="NodestoneException"><see cref="ErrorCode.StorageFailure"/> on I/O failure.</exception>
        /// <remarks>
        /// The SDK prunes automatically after every manifest refresh; this exposes
        /// it for a "reclaim disk space" button.
        /// </remarks>
        public void Prune()
        {
            IntPtr handle = Handle;
            NativeMethods.NodestoneError error = NativeMethods.NewError();
            int status = NativeMethods.nodestone_client_prune(handle, ref error);
            if (status != (int)ErrorCode.Ok) throw NativeMethods.DecodeError(error);
        }

        /// <summary>
        /// Bytes currently occupied by the SDK's state directory, or -1 when the
        /// handle is unusable.
        /// </summary>
        public long CacheSize => NativeMethods.nodestone_client_cache_size(Handle);

        /// <summary>
        /// A diagnostic snapshot suitable for a bug report — manifest revision,
        /// session state, torrent store summary.
        /// </summary>
        /// <exception cref="NodestoneException">The SDK could not build the snapshot.</exception>
        public string Diagnostics()
        {
            IntPtr handle = Handle;
            NativeMethods.NodestoneError error = NativeMethods.NewError();
            IntPtr outText = IntPtr.Zero;
            try
            {
                int status = NativeMethods.nodestone_client_diagnostics(handle, out outText, ref error);
                if (status != (int)ErrorCode.Ok) throw NativeMethods.DecodeError(error);
                return NativeMethods.ReadUtf8(outText);
            }
            finally
            {
                if (outText != IntPtr.Zero) NativeMethods.nodestone_string_free(outText);
            }
        }

        // =====================================================================
        // Upload budget
        // =====================================================================

        /// <summary>
        /// Applies an upload budget to the running session.
        /// </summary>
        /// <param name="limits">The budget to put into force.</param>
        /// <exception cref="NodestoneException">
        /// <see cref="ErrorCode.InvalidArgument"/> when the client is gone or the
        /// limits are negative.
        /// </exception>
        /// <remarks>
        /// The rate cap takes effect immediately. The daily cap is checked against
        /// the persisted counter for the current UTC day, so lowering it mid-day
        /// can stop uploading at once and raising it resumes without a restart.
        /// Seeded torrents are never removed; they simply stop uploading.
        /// </remarks>
        public void SetUploadLimits(UploadLimits limits)
        {
            IntPtr handle = Handle;
            NativeMethods.NodestoneUploadLimits native = new NativeMethods.NodestoneUploadLimits
            {
                RateLimit = limits.RateLimit,
                DailyLimit = limits.DailyLimit,
            };
            NativeMethods.NodestoneError error = NativeMethods.NewError();
            int status = NativeMethods.nodestone_client_set_upload_limits(
                handle, ref native, ref error);
            if (status != (int)ErrorCode.Ok) throw NativeMethods.DecodeError(error);
        }

        /// <summary>
        /// The upload limits currently in force.
        /// </summary>
        public UploadLimits UploadLimits
        {
            get
            {
                IntPtr handle = Handle;
                NativeMethods.NodestoneError error = NativeMethods.NewError();
                int status = NativeMethods.nodestone_client_upload_limits(
                    handle, out NativeMethods.NodestoneUploadLimits native, ref error);
                if (status != (int)ErrorCode.Ok) throw NativeMethods.DecodeError(error);
                return new UploadLimits(native.RateLimit, native.DailyLimit);
            }
        }

        /// <summary>
        /// Payload bytes uploaded during the current UTC day, across all torrents.
        /// </summary>
        public long UploadedToday => NativeMethods.nodestone_client_uploaded_today(Handle);

        /// <summary>
        /// Payload bytes still allowed today, or -1 when no daily limit is set.
        /// Returns 0 once the budget is spent.
        /// </summary>
        public long RemainingDailyUpload =>
            NativeMethods.nodestone_client_remaining_daily_upload(Handle);

        // =====================================================================
        // Diagnostics sink
        // =====================================================================

        /// <summary>
        /// Sink for the SDK's human-readable diagnostics.
        /// </summary>
        /// <param name="level">One of <see cref="LogInfo"/>, <see cref="LogWarning"/>, <see cref="LogError"/>.</param>
        /// <param name="message">The diagnostic line.</param>
        /// <remarks>
        /// Invoked on whichever SDK thread produced the line, so the handler must
        /// be thread-safe. The message is a detached copy — the native string is
        /// only valid for the duration of the call.
        /// </remarks>
        public delegate void LogCallback(int level, string message);

        /// <summary>
        /// Installs a diagnostic sink, or removes the current one with null.
        /// </summary>
        /// <param name="callback">The sink, or null to remove it.</param>
        public void SetLogCallback(LogCallback? callback)
        {
            lock (m_gate)
            {
                if (m_handle == IntPtr.Zero) throw new ObjectDisposedException(nameof(NodestoneClient));

                // Root the managed sink before the native side can ever call it.
                m_logCallback = callback;

                if (callback == null)
                {
                    NativeMethods.nodestone_client_set_log_callback(m_handle, null, IntPtr.Zero);
                    return;
                }

                NativeMethods.nodestone_client_set_log_callback(
                    m_handle, m_logCallbackNative, IntPtr.Zero);
            }
        }

        // =====================================================================
        // Native callbacks
        // =====================================================================

        /// <summary>
        /// Native log trampoline. Must never throw: an exception escaping into the
        /// C++ frame would be undefined behaviour, so it is swallowed and the line
        /// is dropped.
        /// </summary>
        private void OnNativeLog(int level, IntPtr message, IntPtr user)
        {
            LogCallback? callback = m_logCallback;
            if (callback == null || m_handle == IntPtr.Zero) return;

            try
            {
                callback(level, NativeMethods.ReadUtf8(message));
            }
            catch
            {
                // A disposed or misbehaving sink must not take the SDK down.
            }
        }

        /// <summary>
        /// Native progress trampoline. Returns 0 to continue, non-zero to abort.
        /// </summary>
        private int OnNativeProgress(IntPtr progressPtr, IntPtr user)
        {
            ProgressCallback? callback = m_progressCallback;
            if (callback == null) return 0;

            // The handle is zeroed when disposal starts; aborting then is the only
            // safe answer, because the session is going away underneath us.
            if (m_handle == IntPtr.Zero) return 1;

            try
            {
                NativeMethods.NativeProgress native =
                    Marshal.PtrToStructure<NativeMethods.NativeProgress>(progressPtr);

                Progress snapshot = new Progress(
                    native.FilesDone,
                    native.FilesTotal,
                    native.BytesDone,
                    native.BytesTotal,
                    NativeMethods.ReadUtf8(native.CurrentNsfid),
                    native.Rate,
                    native.UploadRate,
                    native.DownloadRate,
                    native.NumPeers,
                    native.NumSeeds,
                    native.TorrentCount,
                    native.TotalUpload,
                    native.TotalDownload);

                ProgressEventArgs args = new ProgressEventArgs(snapshot);
                bool keepGoing = callback(this, args);

                // Both channels mean "stop": returning false, or setting the flag.
                return keepGoing && !args.Cancel ? 0 : 1;
            }
            catch (Exception exception)
            {
                // Stash it and abort; the batch call rethrows on the caller's
                // thread once native frames are off the stack.
                m_progressException = exception;
                return 1;
            }
        }

        // =====================================================================
        // Batch plumbing
        // =====================================================================

        private delegate int BatchInvoker(
            IntPtr cancelFlag,
            ref NativeMethods.NodestoneBatchResult outResult,
            ref NativeMethods.NodestoneError outError);

        /// <summary>
        /// Shared body of <see cref="DownloadFiles"/> and <see cref="FetchFiles"/>:
        /// roots the progress sink, runs the call, decodes the batch and rethrows
        /// whatever the trampoline caught.
        /// </summary>
        private BatchResult RunBatchWithProgress(
            BatchInvoker invoke, ProgressCallback? onProgress, CancellationFlag? cancel)
        {
            // Rooted for the whole call. The trampoline itself is already rooted by
            // its field; this keeps the user's handler alive too, because the
            // trampoline only reads it through a field and a field that the GC can
            // see is what matters.
            m_progressCallback = onProgress;
            m_progressException = null;

            NativeMethods.NodestoneBatchResult native = default;
            NativeMethods.NodestoneError error = NativeMethods.NewError();
            int status;

            try
            {
                status = invoke(cancel?.Pointer ?? IntPtr.Zero, ref native, ref error);
            }
            finally
            {
                // Cleared after the call: the SDK only invokes the sink during it.
                m_progressCallback = null;
            }

            try
            {
                BatchResult result;
                try
                {
                    // Decode before freeing: the strings live inside the batch.
                    result = ReadBatchResult(ref native);
                }
                finally
                {
                    NativeMethods.nodestone_batch_result_free(ref native);
                }

                // An exception from the user's handler takes precedence over the
                // Cancelled status the abort produced, because it is the cause.
                // ExceptionDispatchInfo preserves the original stack trace, which a
                // bare `throw ex` would overwrite.
                if (m_progressException != null)
                {
                    Exception propagated = m_progressException;
                    m_progressException = null;
                    System.Runtime.ExceptionServices.ExceptionDispatchInfo.Capture(propagated).Throw();
                }

                if (status != (int)ErrorCode.Ok) throw NativeMethods.DecodeError(error);
                return result;
            }
            finally
            {
                m_progressException = null;
            }
        }

        // =====================================================================
        // Decoding helpers
        // =====================================================================

        /// <summary>
        /// Copies a native delivery result into managed form. The caller owns
        /// freeing the native struct, which is why this only reads.
        /// </summary>
        private static DeliveryResult ReadDeliveryResult(
            ref NativeMethods.NodestoneDeliveryResult native)
        {
            if (native.Kind == 1)
                return DeliveryResult.FromDirectFile(NativeMethods.ReadUtf8(native.LocalPath));

            return DeliveryResult.FromTorrent(ReadTorrentMeta(ref native.Torrent));
        }

        /// <summary>
        /// Copies a native seed status out. Every field, including the three
        /// strings, is detached here: the C struct's pointers belong to the
        /// client and are only valid until its next seed-status or service call.
        /// </summary>
        private static SeedStatus ReadSeedStatus(ref NativeMethods.NodestoneSeedStatus native)
        {
            return new SeedStatus(
                NativeMethods.ReadUtf8(native.Torrenthash),
                NativeMethods.ReadUtf8(native.Name),
                NativeMethods.ReadUtf8(native.State),
                native.Progress,
                native.TotalSize,
                native.TotalDone,
                native.TotalUpload,
                native.TotalDownload,
                native.UploadRate,
                native.DownloadRate,
                native.NumPeers,
                native.NumSeeds,
                native.NumComplete);
        }

        /// <summary>Copies a native torrent meta (including its file array) out.</summary>
        private static TorrentMeta ReadTorrentMeta(ref NativeMethods.NodestoneTorrentMeta native)
        {
            int fileCount = (int)Math.Min(native.FileArraySize.ToUInt64(), int.MaxValue);
            TorrentFile[] files;

            if (native.Files == IntPtr.Zero || fileCount == 0)
            {
                files = Array.Empty<TorrentFile>();
            }
            else
            {
                int elementSize = Marshal.SizeOf<NativeMethods.NodestoneTorrentFile>();
                files = new TorrentFile[fileCount];
                for (int i = 0; i < fileCount; ++i)
                {
                    NativeMethods.NodestoneTorrentFile entry =
                        Marshal.PtrToStructure<NativeMethods.NodestoneTorrentFile>(
                            native.Files + (i * elementSize));

                    files[i] = new TorrentFile(
                        entry.FileIndex,
                        entry.Size,
                        entry.PadFile != 0,
                        NativeMethods.ReadUtf8(entry.RelPath),
                        NativeMethods.ReadUtf8OrNull(entry.OrigUrl),
                        NativeMethods.ReadUtf8OrNull(entry.Nsfid));
                }
            }

            return new TorrentMeta(
                NativeMethods.ReadUtf8(native.TorrentHash),
                NativeMethods.ReadUtf8(native.Name),
                NativeMethods.ReadUtf8(native.TorrentFile),
                NativeMethods.ReadUtf8(native.DeliveryKind),
                native.FileCount,
                native.RealFileCount,
                native.TotalSize,
                native.FromCache != 0,
                files);
        }

        /// <summary>
        /// Copies a native batch result out. Must be called before
        /// <c>nodestone_batch_result_free()</c>: the strings are owned by the batch.
        /// </summary>
        private static BatchResult ReadBatchResult(ref NativeMethods.NodestoneBatchResult native)
        {
            int fileCount = (int)Math.Min(native.FileCount.ToUInt64(), int.MaxValue);
            List<FileResult> files = new List<FileResult>(fileCount);

            if (native.Files != IntPtr.Zero && fileCount > 0)
            {
                int elementSize = Marshal.SizeOf<NativeMethods.NodestoneFileResult>();
                for (int i = 0; i < fileCount; ++i)
                {
                    NativeMethods.NodestoneFileResult entry =
                        Marshal.PtrToStructure<NativeMethods.NodestoneFileResult>(
                            native.Files + (i * elementSize));

                    files.Add(new FileResult(
                        NativeMethods.ReadUtf8(entry.Nsfid),
                        NativeMethods.ReadUtf8(entry.LocalPath),
                        NativeMethods.ReadUtf8(entry.OrigUrl),
                        NativeMethods.ReadUtf8(entry.TorrentHash)));
                }
            }

            int failureCount = (int)Math.Min(native.FailureCount.ToUInt64(), int.MaxValue);
            Dictionary<string, ErrorCode> failures = new Dictionary<string, ErrorCode>(failureCount);

            if (native.FailedNsfids != IntPtr.Zero && native.FailedCodes != IntPtr.Zero &&
                failureCount > 0)
            {
                for (int i = 0; i < failureCount; ++i)
                {
                    // Two parallel arrays, as the C struct documents.
                    IntPtr nsfid = Marshal.ReadIntPtr(native.FailedNsfids, i * IntPtr.Size);
                    int code = Marshal.ReadInt32(native.FailedCodes, i * sizeof(int));

                    string key = NativeMethods.ReadUtf8(nsfid);
                    // Duplicate NSFIDs would be a protocol violation, but a
                    // dictionary write is cheaper than an exception here.
                    failures[key] = (ErrorCode)code;
                }
            }

            return new BatchResult(
                files, failures, native.FilesVerified, native.FilesUnverifiable);
        }

        /// <summary>
        /// Copies a native manifest listing out. Must be called before
        /// <c>nodestone_torrent_listing_free()</c>: every string in the array
        /// belongs to the listing, not to the caller.
        /// </summary>
        /// <remarks>
        /// The array is one allocation of fixed-size records, so the stride is
        /// <c>Marshal.SizeOf</c> rather than a pointer table; walking it means the
        /// managed objects exist before the free runs, which is the whole point of
        /// copying first.
        /// </remarks>
        private static IReadOnlyList<TorrentListing> ReadTorrentListings(
            ref NativeMethods.NodestoneTorrentListingResult native)
        {
            int count = ToInt(native.Count);
            List<TorrentListing> torrents = new List<TorrentListing>(count);

            if (native.Torrents == IntPtr.Zero || count == 0) return torrents.AsReadOnly();

            int elementSize = Marshal.SizeOf<NativeMethods.NodestoneTorrentListing>();
            for (int i = 0; i < count; ++i)
            {
                NativeMethods.NodestoneTorrentListing entry =
                    Marshal.PtrToStructure<NativeMethods.NodestoneTorrentListing>(
                        native.Torrents + (i * elementSize));

                torrents.Add(new TorrentListing(
                    NativeMethods.ReadUtf8(entry.TorrentHash),
                    NativeMethods.ReadUtf8(entry.Name),
                    NativeMethods.ReadUtf8(entry.DeliveryKind),
                    NativeMethods.ReadUtf8(entry.TorrentUrl),
                    NativeMethods.ReadUtf8(entry.Magnet),
                    entry.TotalSize));
            }

            return torrents.AsReadOnly();
        }

        /// <summary>
        /// Copies a native seed-version result out. Must be called before
        /// <c>nodestone_seed_version_result_free()</c>: the strings belong to the
        /// result, not to the caller.
        /// </summary>
        private static SeedVersionResult ReadSeedVersionResult(
            ref NativeMethods.NodestoneSeedVersionResult native)
        {
            // The counts are the authoritative sizes; the lists are only samples
            // capped at 32 entries, so the managed arrays are expected to be
            // shorter than the counters and that is not a truncation to report.
            return new SeedVersionResult(
                NativeMethods.ReadUtf8(native.VersionId),
                ToInt(native.TorrentsAdded),
                ToInt(native.FilesSeeded),
                ToInt(native.FilesMissing),
                ToInt(native.FilesUnknown),
                ReadStringArray(native.TorrentHashes, native.TorrentHashCount).ToArray(),
                ReadStringArray(native.Missing, native.MissingCount).ToArray(),
                ReadStringArray(native.Unknown, native.UnknownCount).ToArray());
        }

        // =====================================================================
        // Allocation helpers
        // =====================================================================

        /// <summary>
        /// The native handle, or a throw when the client has been disposed.
        /// </summary>
        private IntPtr Handle
        {
            get
            {
                IntPtr handle = m_handle;
                if (handle == IntPtr.Zero) throw new ObjectDisposedException(nameof(NodestoneClient));
                return handle;
            }
        }

        /// <summary>Allocates a UTF-8 string and records it for the caller's finally.</summary>
        private static IntPtr AllocUtf8(List<IntPtr> owned, string? text)
        {
            if (text == null) return IntPtr.Zero;
            IntPtr block = Utf8Helper.AllocString(text);
            owned.Add(block);
            return block;
        }

        /// <summary>
        /// Allocates a NULL-terminated <c>const char**</c> and records every block
        /// in <paramref name="owned"/> so one loop frees them all.
        /// </summary>
        private static IntPtr AllocStringArray(List<IntPtr> owned, IReadOnlyList<string> items)
        {
            if (items.Count == 0) return IntPtr.Zero;

            // A char** is an array of pointers, so it must be sized in pointer
            // units, not in characters — the classic mistake here is to allocate
            // items.Count bytes and corrupt the heap on x64.
            IntPtr array = Marshal.AllocHGlobal(IntPtr.Size * (items.Count + 1));
            owned.Add(array);

            for (int i = 0; i < items.Count; ++i)
                Marshal.WriteIntPtr(array, i * IntPtr.Size, AllocUtf8(owned, items[i]));

            Marshal.WriteIntPtr(array, items.Count * IntPtr.Size, IntPtr.Zero);
            return array;
        }

        /// <summary>Converts a list length to the native <c>size_t</c>.</summary>
        private static UIntPtr Count(int value)
        {
            if (value < 0) throw new ArgumentOutOfRangeException(nameof(value));
            return UIntPtr.Size == 4 ? new UIntPtr((uint)value) : new UIntPtr((ulong)(uint)value);
        }

        /// <summary>
        /// Materialises a URL sequence, dropping null/empty entries: the C ABI
        /// skips them silently, so doing it here keeps counts and indices honest.
        /// </summary>
        private static List<string> NormalizeUrls(IEnumerable<string> urls)
        {
            List<string> list = new List<string>();
            foreach (string url in urls)
            {
                if (!string.IsNullOrEmpty(url)) list.Add(url);
            }
            return list;
        }

        /// <summary>
        /// Marshals one managed <see cref="Provider"/> into the blittable native
        /// descriptor.
        /// </summary>
        /// <remarks>
        /// Every block it points at is recorded in <paramref name="owned"/>; the
        /// caller must keep those alive until the native call has returned, which
        /// is why this always pairs with a finally that frees them.
        /// </remarks>
        private static NativeMethods.NodestoneProvider ToNativeProvider(
            List<IntPtr> owned, Provider provider)
        {
            return new NativeMethods.NodestoneProvider
            {
                NamespaceId = AllocUtf8(owned, provider.NamespaceId),
                Urls = AllocStringArray(owned, provider.Urls),
                UrlCount = Count(provider.Urls.Count),
                MinisignKeys = AllocStringArray(owned, provider.MinisignKeys),
                KeyCount = Count(provider.MinisignKeys.Count),
                AllowLegacySignatures = provider.AllowLegacySignatures ? 1 : 0,
            };
        }

        /// <summary>
        /// Copies a native <c>const char**</c> plus its explicit count into managed
        /// strings. The count is what the ABI documents, so it is authoritative; the
        /// NULL terminator is only a belt-and-braces guard.
        /// </summary>
        private static List<string> ReadStringArray(IntPtr array, UIntPtr count)
        {
            List<string> items = new List<string>();
            if (array == IntPtr.Zero) return items;

            int length = ToInt(count);
            for (int i = 0; i < length; ++i)
            {
                items.Add(NativeMethods.ReadUtf8(Marshal.ReadIntPtr(array, i * IntPtr.Size)));
            }
            return items;
        }

        /// <summary>
        /// Converts a native <c>size_t</c> to an <see cref="int"/>, saturating.
        /// </summary>
        private static int ToInt(UIntPtr value)
        {
            ulong raw = UIntPtr.Size == 4 ? value.ToUInt32() : value.ToUInt64();
            return raw > int.MaxValue ? int.MaxValue : (int)raw;
        }
    }
}
