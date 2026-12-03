/*
 * Nodestone Client SDK — .NET binding: raw P/Invoke surface.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 *
 * This file is a mechanical transcription of include/nodestone/c_api.h and
 * nothing else: one declaration per `nodestone_*` function, one struct per
 * `Nodestone*` typedef, same field order, same widths, same layout. No logic
 * lives here — NodestoneClient.cs does the marshalling policy on top.
 *
 * Type mapping, chosen to be ABI-exact on both 32- and 64-bit:
 *
 *   int            -> int
 *   long long      -> long
 *   double         -> double
 *   size_t         -> UIntPtr   (NOT int/UInt32: size_t is 32-bit on x86 and
 *                                64-bit on x64, and UIntPtr tracks both)
 *   const char*    -> IntPtr    (never `string` inside a struct: `string` in a
 *                                struct implies inline or copy marshalling,
 *                                whereas the native side owns a pointer to
 *                                memory it allocated itself)
 *   <T>*           -> IntPtr
 *
 * Every struct here is [StructLayout(LayoutKind.Sequential)] with the default
 * pack, which matches the compiler's default on MSVC and MinGW; no explicit
 * Size/Pack is needed, and adding one would risk diverging from the C side.
 *
 * AllowUnsafeBlocks is off for this project, so fixed-size `char[N]` fields
 * cannot be expressed as `fixed byte[]`. `NodestoneError`'s three inline
 * buffers therefore use ByValArray of byte, which produces exactly the same
 * inline byte[N] layout without unsafe code — and, unlike ByValTStr/CharSet.Ansi,
 * it copies the bytes verbatim instead of re-interpreting them in the system
 * ANSI code page. The C ABI guarantees UTF-8, so decoding is done explicitly in
 * DecodeError().
 */

using System;
using System.Runtime.InteropServices;
using System.Text;

namespace Nodestone
{
    /// <summary>
    /// Raw entry points of <c>nodestone.dll</c> (the SDK's C ABI) plus the
    /// blittable mirrors of its structs. Not part of the public API.
    /// </summary>
    internal static class NativeMethods
    {
        /// <summary>
        /// Library name handed to the loader. Resolved as <c>nodestone.dll</c>
        /// on Windows, <c>libnodestone.so</c> on Linux and
        /// <c>libnodestone.dylib</c> on macOS.
        /// </summary>
        internal const string Library = "nodestone";

        // Buffer capacities, duplicated from the NS_ERROR_*_CAPACITY macros so
        // the managed struct has the same size/offsets as the C one. They are
        // part of the ABI and never change; the static assert below Nodestone
        // the relationship to the header.
        internal const int ErrorMessageCapacity = 1024;
        internal const int ErrorUrlCapacity = 1024;
        internal const int ErrorNsfidCapacity = 2048;

        // =====================================================================
        // Structs
        // =====================================================================

        /// <summary>Mirror of <c>NodestoneError</c>.</summary>
        [StructLayout(LayoutKind.Sequential)]
        internal struct NodestoneError
        {
            /// <summary>A <see cref="ErrorCode"/> value.</summary>
            internal int Code;

            /// <summary>NUL-terminated UTF-8 detail, inline in the struct.</summary>
            [MarshalAs(UnmanagedType.ByValArray, SizeConst = ErrorMessageCapacity)]
            internal byte[] Message;

            /// <summary>Origin URL the failure refers to, when known.</summary>
            [MarshalAs(UnmanagedType.ByValArray, SizeConst = ErrorUrlCapacity)]
            internal byte[] OrigUrl;

            /// <summary>NSFID the failure refers to, when known.</summary>
            [MarshalAs(UnmanagedType.ByValArray, SizeConst = ErrorNsfidCapacity)]
            internal byte[] Nsfid;

            /// <summary>Manifest revision at the time of failure, or -1.</summary>
            internal long LocalRevision;
        }

        /// <summary>
        /// Mirror of <c>NodestoneProvider</c>. All pointers are borrowed by the
        /// SDK for the duration of one <c>nodestone_client_create()</c> call.
        /// </summary>
        [StructLayout(LayoutKind.Sequential)]
        internal struct NodestoneProvider
        {
            internal IntPtr NamespaceId;   // const char*
            internal IntPtr Urls;          // const char**
            internal UIntPtr UrlCount;     // size_t
            internal IntPtr MinisignKeys;  // const char**
            internal UIntPtr KeyCount;     // size_t
            // Appended after every original field, so the offsets above are
            // unchanged; 1 = also accept the legacy "Ed" minisign signature.
            internal int AllowLegacySignatures;
        }

        /// <summary>
        /// Mirror of <c>NodestoneOptions</c>. See NodestoneOptions.cs for the
        /// "0 / NULL means default, -1 means explicitly off" convention.
        /// </summary>
        /// <remarks>
        /// <b>Field order is load-bearing.</b> <c>nodestone_options_init()</c>
        /// writes the whole struct through a native pointer, so a struct that is
        /// one field short does not merely read the wrong value — the write runs
        /// past the managed buffer and corrupts whatever the GC happened to place
        /// after it. That is exactly how <c>max_web_seed_connections</c> and
        /// <c>source_filter</c> going missing showed up: not as a wrong port or
        /// timeout, but as a NullReferenceException several frames away.
        /// The CTest smoke tests are the regression guard; keep this in step with
        /// <c>include/nodestone/c_api.h</c> field for field.
        /// </remarks>
        [StructLayout(LayoutKind.Sequential)]
        internal struct NativeOptions
        {
            internal int ManifestTtlSeconds;
            internal int ConnectTimeoutSeconds;
            internal int RequestTimeoutSeconds;
            internal long MaxManifestBytes;
            internal long MaxTorrentBytes;
            internal int MaxSourcesToTry;
            internal IntPtr SessionStatePath;   // const char*
            internal int ListenPortStart;
            internal int ListenPortEnd;
            internal IntPtr ExtraTrackers;      // const char**
            internal UIntPtr ExtraTrackerCount; // size_t
            internal int EnableDht;
            internal int EnableLsd;
            internal int MaxWebSeedConnections;
            internal int SourceFilter;
            internal int FailFast;
            internal IntPtr UserAgent;          // const char*
            internal IntPtr ClientId;           // const char*
            internal int StallTimeoutSeconds;
            internal int MaxParallelTorrents;
            internal int UploadRateLimit;       // bytes/s, 0 = unlimited;
                                                // deprecated alias for UploadLimits.RateLimit
            internal NodestoneUploadLimits UploadLimits;
        }

        /// <summary>
        /// Mirror of <c>NodestoneUploadLimits</c>: two 64-bit fields, 16 bytes,
        /// 8-byte aligned. The C side spells them <c>long long</c>, which is the
        /// same width as a C# <c>long</c> on every supported platform.
        /// </summary>
        [StructLayout(LayoutKind.Sequential)]
        internal struct NodestoneUploadLimits
        {
            internal long RateLimit;   // long long: bytes/s, 0 = unlimited
            internal long DailyLimit;  // long long: bytes per UTC day, 0 = unlimited
        }

        /// <summary>
        /// Mirror of <c>NodestoneProviderInfo</c>.
        ///
        /// <para>
        /// Unlike <see cref="NodestoneProvider"/>, every pointer here is owned by
        /// the descriptor and must be released with
        /// <c>nodestone_provider_info_free()</c> — the strings are copies the SDK
        /// made for the caller.
        /// </para>
        /// </summary>
        [StructLayout(LayoutKind.Sequential)]
        internal struct NodestoneProviderInfo
        {
            internal IntPtr NamespaceId;         // const char*, owned by the descriptor
            internal IntPtr Urls;                // const char**, owned by the descriptor
            internal UIntPtr UrlCount;           // size_t
            internal IntPtr MinisignKeys;        // const char**, owned by the descriptor
            internal UIntPtr KeyCount;           // size_t
            internal int AllowLegacySignatures;  // 1 = legacy "Ed" signatures accepted
        }

        /// <summary>Mirror of <c>NodestoneTorrentFile</c>.</summary>
        [StructLayout(LayoutKind.Sequential)]
        internal struct NodestoneTorrentFile
        {
            internal int FileIndex;
            internal long Size;
            internal int PadFile;      // 1 = BEP 47 padding file
            internal IntPtr RelPath;   // const char*
            internal IntPtr OrigUrl;   // const char*
            internal IntPtr Nsfid;     // const char*
        }

        /// <summary>Mirror of <c>NodestoneTorrentMeta</c>.</summary>
        [StructLayout(LayoutKind.Sequential)]
        internal struct NodestoneTorrentMeta
        {
            internal IntPtr TorrentHash;    // const char*
            internal IntPtr Name;           // const char*
            internal IntPtr TorrentFile;    // const char*
            internal IntPtr DeliveryKind;   // const char*
            internal int FileCount;
            internal int RealFileCount;
            internal long TotalSize;
            internal int FromCache;
            internal IntPtr Files;          // NodestoneTorrentFile*
            internal UIntPtr FileArraySize; // size_t
        }

        /// <summary>Mirror of <c>NodestoneDeliveryResult</c> (tagged union).</summary>
        [StructLayout(LayoutKind.Sequential)]
        internal struct NodestoneDeliveryResult
        {
            internal int Kind; // 0 = torrent, 1 = direct file
            internal NodestoneTorrentMeta Torrent;
            internal IntPtr LocalPath; // char*, owned by caller on kind == 1
        }

        /// <summary>Mirror of <c>NodestoneFileRequest</c>.</summary>
        [StructLayout(LayoutKind.Sequential)]
        internal struct NodestoneFileRequest
        {
            internal IntPtr NsfidOrUrl;  // const char*
            internal IntPtr TargetPath;  // const char*, may be NULL
        }

        /// <summary>Mirror of <c>NodestoneFileResult</c>.</summary>
        [StructLayout(LayoutKind.Sequential)]
        internal struct NodestoneFileResult
        {
            internal IntPtr Nsfid;       // const char*, owned by the batch
            internal IntPtr LocalPath;   // const char*, owned by the batch
            internal IntPtr OrigUrl;     // const char*, owned by the batch
            internal IntPtr TorrentHash; // const char*, owned by the batch
        }

        /// <summary>Mirror of <c>NodestoneBatchResult</c>.</summary>
        [StructLayout(LayoutKind.Sequential)]
        internal struct NodestoneBatchResult
        {
            internal IntPtr Files;         // NodestoneFileResult*
            internal UIntPtr FileCount;    // size_t
            internal IntPtr FailedNsfids;  // const char**
            internal IntPtr FailedCodes;   // int*
            internal UIntPtr FailureCount; // size_t
        }

        /// <summary>Mirror of <c>NodestoneProgress</c>.</summary>
        [StructLayout(LayoutKind.Sequential)]
        internal struct NativeProgress
        {
            internal int FilesDone;
            internal int FilesTotal;
            internal long BytesDone;
            internal long BytesTotal;
            internal IntPtr CurrentNsfid; // const char*, valid during the callback only
            internal double Rate;
            internal double UploadRate;
            internal double DownloadRate;
            internal int NumPeers;
            internal int NumSeeds;
            internal int TorrentCount;
            internal long TotalUpload;
            internal long TotalDownload;
        }

        /// <summary>Mirror of <c>NodestoneSeedStatus</c>.</summary>
        /// <remarks>
        /// <see cref="Progress"/> is a C <c>float</c>, hence 4 bytes, not 8: the
        /// struct's layout depends on it, and widening it to double here would
        /// shift every following field and read peer counts out of the byte
        /// totals. All three string fields point into buffers the client owns,
        /// valid only until its next seed-status or service call.
        /// </remarks>
        [StructLayout(LayoutKind.Sequential)]
        internal struct NodestoneSeedStatus
        {
            internal IntPtr Torrenthash;    // const char*, owned by the client
            internal IntPtr Name;           // const char*, owned by the client
            internal IntPtr State;          // const char* static literal, never freed
            internal float Progress;
            internal long TotalSize;
            internal long TotalDone;
            internal long TotalUpload;
            internal long TotalDownload;
            internal double UploadRate;
            internal double DownloadRate;
            internal int NumPeers;
            internal int NumSeeds;
            internal int NumComplete;
        }

        // =====================================================================
        // Callback shapes
        // =====================================================================
        //
        // Both delegates are passed to native code as plain function pointers, so
        // the instance must stay reachable for as long as native code may call it.
        // NodestoneClient keeps them in fields for exactly that reason.

        /// <summary>
        /// Mirror of <c>NodestoneProgressCallback</c>. Returning non-zero aborts
        /// the download, surfacing as <see cref="ErrorCode.Cancelled"/>.
        /// </summary>
        [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
        internal delegate int ProgressCallbackNative(IntPtr progress, IntPtr user);

        /// <summary>Mirror of <c>NodestoneLogCallback</c>.</summary>
        [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
        internal delegate void LogCallbackNative(int level, IntPtr message, IntPtr user);

        // =====================================================================
        // Errors
        // =====================================================================

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern IntPtr nodestone_error_code_name(int code);

        // =====================================================================
        // Options
        // =====================================================================

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern void nodestone_options_init(ref NativeOptions options);

        // =====================================================================
        // Result-type destructors
        // =====================================================================

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern void nodestone_torrent_meta_free(ref NodestoneTorrentMeta meta);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern void nodestone_delivery_result_free(ref NodestoneDeliveryResult result);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern void nodestone_batch_result_free(ref NodestoneBatchResult result);

        // =====================================================================
        // Client
        // =====================================================================
        //
        // `const char*` arguments are typed IntPtr rather than `string` so that
        // NULL is expressible (several parameters document "may be NULL") and so
        // that every string in one call comes from the same explicit UTF-8
        // allocation strategy, instead of the runtime silently choosing the
        // system ANSI code page for some of them.

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern IntPtr nodestone_client_create(
            ref NodestoneProvider provider,
            IntPtr cacheDir,
            IntPtr downloadDir,
            ref NativeOptions options,
            ref NodestoneError outError);

        /// <summary>
        /// Multi-provider creation. <paramref name="providers"/> points at an
        /// array of <see cref="NodestoneProvider"/> laid out by hand in unmanaged
        /// memory (see NodestoneClient.Create): a managed array of a struct that
        /// holds <see cref="IntPtr"/> fields cannot be passed as a blittable
        /// block without pinning it.
        /// </summary>
        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern IntPtr nodestone_client_create_multi(
            IntPtr providers,      // const NodestoneProvider*
            UIntPtr providerCount, // size_t
            IntPtr cacheDir,
            IntPtr downloadDir,
            ref NativeOptions options,
            ref NodestoneError outError);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern int nodestone_client_add_provider(
            IntPtr client, ref NodestoneProvider provider, ref NodestoneError outError);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern UIntPtr nodestone_client_provider_count(IntPtr client);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern int nodestone_client_provider_at(
            IntPtr client, UIntPtr index, ref NodestoneProviderInfo outInfo,
            ref NodestoneError outError);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern void nodestone_provider_info_free(
            ref NodestoneProviderInfo info);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern long nodestone_client_provider_revision(
            IntPtr client, IntPtr namespaceId);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern void nodestone_client_destroy(IntPtr client);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern int nodestone_client_refresh_manifest(
            IntPtr client, out long outRevision, ref NodestoneError outError);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern long nodestone_client_local_revision(IntPtr client);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern int nodestone_client_get_torrent_for_url(
            IntPtr client, IntPtr origUrl, ref NodestoneDeliveryResult outResult,
            ref NodestoneError outError);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern int nodestone_client_get_torrent(
            IntPtr client, IntPtr torrentHash, IntPtr targetPath,
            ref NodestoneDeliveryResult outResult, ref NodestoneError outError);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern int nodestone_client_get_file(
            IntPtr client, IntPtr origUrl, IntPtr targetPath, out IntPtr outLocalPath,
            ref NodestoneError outError);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern int nodestone_client_get_files(
            IntPtr client, IntPtr origUrls, UIntPtr urlCount,
            ref NodestoneBatchResult outResult, ref NodestoneError outError);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern int nodestone_client_download_files(
            IntPtr client, IntPtr requests, UIntPtr requestCount,
            ProgressCallbackNative? onProgress, IntPtr progressUser, IntPtr cancelFlag,
            ref NodestoneBatchResult outResult, ref NodestoneError outError);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern int nodestone_client_fetch_files(
            IntPtr client, IntPtr origUrls, UIntPtr urlCount,
            ProgressCallbackNative? onProgress, IntPtr progressUser, IntPtr cancelFlag,
            ref NodestoneBatchResult outResult, ref NodestoneError outError);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern int nodestone_client_prune(IntPtr client, ref NodestoneError outError);

        // =====================================================================
        // Seeding
        // =====================================================================

        /// <summary>
        /// Seeds a torrent already on disk. On success <paramref name="outTorrenthash"/>
        /// receives a string owned by the caller: release it with
        /// <c>nodestone_string_free</c>.
        /// </summary>
        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern int nodestone_client_seed_torrent(
            IntPtr client, IntPtr torrentFile, IntPtr savePath, IntPtr contentPath,
            out IntPtr outTorrenthash, ref NodestoneError outError);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern int nodestone_client_seed_status(
            IntPtr client, IntPtr torrenthash, ref NodestoneSeedStatus outStatus,
            ref NodestoneError outError);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern int nodestone_client_pause_seed(
            IntPtr client, IntPtr torrenthash, ref NodestoneError outError);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern int nodestone_client_resume_seed(
            IntPtr client, IntPtr torrenthash, ref NodestoneError outError);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern int nodestone_client_service_seed(
            IntPtr client, IntPtr torrenthash, int runForMs, ref NodestoneSeedStatus outStatus,
            ref NodestoneError outError);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern int nodestone_client_stop_seed(
            IntPtr client, IntPtr torrenthash, ref NodestoneError outError);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern long nodestone_client_cache_size(IntPtr client);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern void nodestone_client_shutdown(IntPtr client);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern void nodestone_client_set_log_callback(
            IntPtr client, LogCallbackNative? callback, IntPtr user);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern int nodestone_client_diagnostics(
            IntPtr client, out IntPtr outText, ref NodestoneError outError);

        // =====================================================================
        // Upload budget
        // =====================================================================

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern int nodestone_client_set_upload_limits(
            IntPtr client, ref NodestoneUploadLimits limits, ref NodestoneError outError);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern int nodestone_client_upload_limits(
            IntPtr client, out NodestoneUploadLimits outLimits, ref NodestoneError outError);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern long nodestone_client_uploaded_today(IntPtr client);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern long nodestone_client_remaining_daily_upload(IntPtr client);

        // =====================================================================
        // Utilities
        // =====================================================================

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern IntPtr nodestone_sdk_version();

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern IntPtr nodestone_ncp_version();

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern IntPtr nodestone_libtorrent_version();

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern int nodestone_nsfid_for_url(
            IntPtr origUrl, out IntPtr outNsfid, ref NodestoneError outError);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern void nodestone_string_free(IntPtr text);

        // =====================================================================
        // Helpers
        // =====================================================================

        /// <summary>
        /// A zeroed error struct, ready to be passed by <c>ref</c>.
        /// The byte arrays must be pre-allocated: ByValArray is only marshalled
        /// in-place when the managed array length matches SizeConst, and the
        /// marshaler cannot invent it for a null array.
        /// </summary>
        internal static NodestoneError NewError()
        {
            return new NodestoneError
            {
                Code = 0,
                Message = new byte[ErrorMessageCapacity],
                OrigUrl = new byte[ErrorUrlCapacity],
                Nsfid = new byte[ErrorNsfidCapacity],
                LocalRevision = -1,
            };
        }

        /// <summary>
        /// Turns a filled-in native error into the managed exception payload.
        /// The inline buffers are decoded as UTF-8 up to the first NUL, which is
        /// what the SDK writes.
        /// </summary>
        internal static NodestoneException DecodeError(NodestoneError error)
        {
            return new NodestoneException(
                (ErrorCode)error.Code,
                DecodeInlineUtf8(error.Message),
                DecodeInlineUtf8(error.OrigUrl),
                DecodeInlineUtf8(error.Nsfid),
                error.LocalRevision);
        }

        /// <summary>Decodes a fixed-capacity, NUL-terminated UTF-8 buffer.</summary>
        private static string DecodeInlineUtf8(byte[]? buffer)
        {
            if (buffer == null) return string.Empty;

            int length = Array.IndexOf(buffer, (byte)0);
            if (length < 0) length = buffer.Length;
            if (length == 0) return string.Empty;

            return Encoding.UTF8.GetString(buffer, 0, length);
        }

        /// <summary>
        /// Decodes a NUL-terminated UTF-8 string the SDK handed back. Reads the
        /// bytes manually instead of using <see cref="Marshal.PtrToStringAnsi"/>
        /// because that would reinterpret them in the system ANSI code page and
        /// mangle non-ASCII paths such as <c>C:\游戏\缓存</c> on a Western install.
        /// </summary>
        internal static string ReadUtf8(IntPtr pointer)
        {
            if (pointer == IntPtr.Zero) return string.Empty;

            int length = 0;
            while (Marshal.ReadByte(pointer, length) != 0) ++length;
            if (length == 0) return string.Empty;

            byte[] buffer = new byte[length];
            Marshal.Copy(pointer, buffer, 0, length);
            return Encoding.UTF8.GetString(buffer);
        }

        /// <summary>Like <see cref="ReadUtf8"/>, but keeps null for a NULL pointer.</summary>
        internal static string? ReadUtf8OrNull(IntPtr pointer)
        {
            return pointer == IntPtr.Zero ? null : ReadUtf8(pointer);
        }
    }

    /// <summary>
    /// Explicit UTF-8 allocation for strings handed to native code.
    /// </summary>
    /// <remarks>
    /// <see cref="Marshal.StringToHGlobalAnsi(string)"/> would encode in the
    /// system ANSI code page, which mangles non-ASCII paths and URLs on a
    /// Western Windows install; the C ABI is UTF-8 everywhere, so the bytes are
    /// produced by <see cref="Encoding.UTF8"/> and copied into unmanaged memory
    /// by hand. The caller owns the returned block and must release it with
    /// <see cref="Marshal.FreeHGlobal(IntPtr)"/>.
    /// </remarks>
    internal static class Utf8Helper
    {
        /// <summary>
        /// Allocates a NUL-terminated UTF-8 copy of <paramref name="text"/>, or
        /// returns <see cref="IntPtr.Zero"/> for null — which is exactly how the C
        /// ABI spells "use the default" / "not supplied" for an optional string.
        /// </summary>
        internal static IntPtr AllocString(string? text)
        {
            if (text == null) return IntPtr.Zero;

            // +1 for the terminating NUL the C side expects.
            byte[] bytes = Encoding.UTF8.GetBytes(text);
            IntPtr buffer = Marshal.AllocHGlobal(bytes.Length + 1);
            Marshal.Copy(bytes, 0, buffer, bytes.Length);
            Marshal.WriteByte(buffer, bytes.Length, 0);
            return buffer;
        }
    }
}
