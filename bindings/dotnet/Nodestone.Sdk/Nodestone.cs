/*
 * Nodestone Client SDK — .NET binding: static SDK information.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

using System;
using System.Runtime.InteropServices;

namespace Nodestone
{
    /// <summary>Process-wide static Nodestone SDK information.</summary>
    public static class NodestoneSdk
    {
        /// <summary>Expected C ABI version.</summary>
        internal const uint CompatibleAbiVersion = 0;

        static NodestoneSdk()
        {
            EnsureCompatibleAbi();
        }

        internal static void EnsureCompatibleAbi()
        {
            uint abi = NativeMethods.nodestone_abi_version();
            if (abi != CompatibleAbiVersion)
                throw new NodestoneException(
                    ErrorCode.Internal,
                    $"nodestone ABI {abi} is not supported (expected {CompatibleAbiVersion}).");
        }

        /// <summary>The C ABI version implemented by the loaded nodestone library (expected: 0).</summary>
        public static uint AbiVersion => NativeMethods.nodestone_abi_version();

        /// <summary>The native Nodestone SDK version string (static storage, never freed).</summary>
        public static string SdkVersion => Utf8Helper.ReadStaticString(NativeMethods.nodestone_version());

        /// <summary>The libtorrent version reported by the native library.</summary>
        public static string LibtorrentVersion =>
            Utf8Helper.ReadStaticString(NativeMethods.nodestone_libtorrent_version());

        /// <summary>The NCP protocol version implemented by the SDK.</summary>
        public static string NcpVersion =>
            Utf8Helper.ReadStaticString(NativeMethods.nodestone_ncp_version());

        /// <summary>The default Compass manifest URL.</summary>
        public static string DefaultCompassUrl =>
            Utf8Helper.ReadStaticString(NativeMethods.nodestone_default_compass_url());

        /// <summary>The default metadata base URL.</summary>
        public static string DefaultMetadataBaseUrl =>
            Utf8Helper.ReadStaticString(NativeMethods.nodestone_default_metadata_base_url());

        /// <summary>Computes the NSFID for an HTTP(S) origin URL.</summary>
        public static string NsfidForUrl(string url)
        {
            IntPtr urlPtr = Utf8Helper.AllocString(url);
            IntPtr nsfid = IntPtr.Zero;
            IntPtr error = IntPtr.Zero;
            try
            {
                int rc = NativeMethods.nodestone_nsfid_for_url(urlPtr, out nsfid, out error);
                if (rc != 0 || error != IntPtr.Zero || nsfid == IntPtr.Zero)
                {
                    if (error != IntPtr.Zero)
                    {
                        string errorJson = Utf8Helper.TakeOutputString(error);
                        error = IntPtr.Zero;
                        if (!string.IsNullOrEmpty(errorJson))
                            throw NodestoneException.FromErrorJson(errorJson);
                    }
                    throw new NodestoneException(
                        rc != 0 ? (ErrorCode)rc : ErrorCode.Internal,
                        "Failed to compute an NSFID.");
                }
                return Utf8Helper.ReadUtf8(nsfid);
            }
            finally
            {
                if (urlPtr != IntPtr.Zero) Marshal.FreeHGlobal(urlPtr);
                if (nsfid != IntPtr.Zero) NativeMethods.nodestone_string_free(nsfid);
                if (error != IntPtr.Zero) NativeMethods.nodestone_string_free(error);
            }
        }
    }
}
