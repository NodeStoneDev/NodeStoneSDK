/*
 * Nodestone Client SDK — .NET binding: static SDK information.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

using System;

namespace Nodestone
{
    /// <summary>Process-wide static Nodestone SDK information.</summary>
    public static class NodestoneSdk
    {
        /// <summary>The C ABI generation implemented by the loaded nodestone5 library (expected: 5).</summary>
        public static uint AbiVersion => NativeMethods.ns5_abi_version();

        /// <summary>The native Nodestone SDK version string (static storage, never freed).</summary>
        public static string SdkVersion => Utf8Helper.ReadStaticString(NativeMethods.ns5_version());

        /// <summary>The libtorrent version reported by the native library.</summary>
        public static string LibtorrentVersion =>
            Utf8Helper.ReadStaticString(NativeMethods.ns5_libtorrent_version());

        /// <summary>
        /// The NCP protocol version. Not exposed by C ABI 5.
        /// </summary>
        public static string NcpVersion =>
            throw new NotSupportedException("C ABI 5 does not expose the NCP protocol version.");

        /// <summary>The default Compass manifest URL. Not exposed by C ABI 5.</summary>
        public static string DefaultCompassUrl =>
            throw new NotSupportedException("C ABI 5 does not expose the default Compass URL.");

        /// <summary>The default metadata base URL. Not exposed by C ABI 5.</summary>
        public static string DefaultMetadataBaseUrl =>
            throw new NotSupportedException("C ABI 5 does not expose the default metadata base URL.");

        /// <summary>Computes the NSFID for a URL. Not exposed by C ABI 5.</summary>
        public static string NsfidForUrl(string url) =>
            throw new NotSupportedException("C ABI 5 does not expose NsfidForUrl.");
    }
}
