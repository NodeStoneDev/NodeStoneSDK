/*
 * Nodestone Client SDK — .NET binding: SDK-wide constants and helpers.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

using System;

namespace Nodestone
{
    /// <summary>
    /// Process-wide information about the loaded <c>nodestone</c> native library.
    /// </summary>
    /// <remarks>
    /// These are the managed counterparts of <c>nodestone_sdk_version()</c>,
    /// <c>nodestone_ncp_version()</c>, <c>nodestone_libtorrent_version()</c>,
    /// <c>nodestone_default_compass_url()</c> and
    /// <c>nodestone_default_metadata_base_url()</c>.
    /// All of them return pointers to static storage owned by the SDK, so nothing
    /// is freed here.
    /// <para>
    /// This type is named <c>NodestoneSdk</c>, not <c>Nodestone</c>, on purpose.
    /// A type called <c>Nodestone</c> declared inside the namespace
    /// <c>Nodestone</c> is unreachable as <c>Nodestone.SdkVersion</c> from a
    /// launcher that sits in the global namespace: the identifier
    /// <c>Nodestone</c> binds to the namespace, so the compiler looks for a
    /// member called <c>SdkVersion</c> on the namespace and fails (CS0234). The
    /// only spelling that would work is the ugly
    /// <c>global::Nodestone.Nodestone.SdkVersion</c>, so the type carries a
    /// distinct name and the natural call site is <c>NodestoneSdk.SdkVersion</c>.
    /// </para>
    /// </remarks>
    public static class NodestoneSdk
    {
        /// <summary>The SDK version the native library was built as, in
        /// <c>major.minor.patch</c> form (e.g. <c>1.2.3</c>). It comes from the CMake
        /// <c>project(... VERSION ...)</c> of the build that produced the DLL.</summary>
        public static string SdkVersion { get; } = ReadStatic(NativeMethods.nodestone_sdk_version);

        /// <summary>The Compass protocol (NCP) revision this SDK implements, e.g. <c>v0.10</c>.</summary>
        public static string NcpVersion { get; } = ReadStatic(NativeMethods.nodestone_ncp_version);

        /// <summary>The libtorrent version this SDK was built against.</summary>
        public static string LibtorrentVersion { get; } =
            ReadStatic(NativeMethods.nodestone_libtorrent_version);

        /// <summary>
        /// The Compass (manifest) endpoint this build uses when the caller configures
        /// none, e.g. <c>https://compass.nodest.one</c>.
        /// </summary>
        /// <remarks>
        /// Read from the native library rather than restated here, so a binding can
        /// show a launcher what it is about to talk to without duplicating a literal
        /// that would drift from the SDK's own default. The endpoint is per provider,
        /// not per client: <see cref="Provider.Minecraft"/> builds the official
        /// provider from this value, and a launcher that adds its own provider lists
        /// its own URLs instead.
        /// </remarks>
        public static string DefaultCompassUrl { get; } =
            ReadStatic(NativeMethods.nodestone_default_compass_url);

        /// <summary>
        /// The version-metadata host this build reads Mojang metadata from when the
        /// caller configures none — Mojang's own host.
        /// </summary>
        /// <remarks>
        /// A deployment that mirrors metadata passes its own value through
        /// <see cref="NodestoneOptions.MetadataBaseUrl"/> instead of overriding this;
        /// the built-in value is only a default, never a policy.
        /// </remarks>
        public static string DefaultMetadataBaseUrl { get; } =
            ReadStatic(NativeMethods.nodestone_default_metadata_base_url);

        /// <summary>
        /// Computes the NSFID for an origin URL: <c>url:&lt;Base64(normalize_url(url))&gt;</c>.
        /// </summary>
        /// <param name="url">An absolute origin URL.</param>
        /// <returns>The NSFID the SDK would use for that URL.</returns>
        /// <exception cref="NodestoneException">
        /// The URL is empty, relative, or the SDK otherwise rejected it
        /// (<see cref="ErrorCode.InvalidArgument"/>).
        /// </exception>
        /// <remarks>
        /// Exposed so a launcher can pre-compute keys for its own bookkeeping
        /// without round-tripping through a client.
        /// </remarks>
        public static string NsfidForUrl(string url)
        {
            if (url == null) throw new ArgumentNullException(nameof(url));

            IntPtr input = Utf8Helper.AllocString(url);
            try
            {
                NativeMethods.NodestoneError error = NativeMethods.NewError();
                IntPtr outNsfid = IntPtr.Zero;
                int status;
                try
                {
                    status = NativeMethods.nodestone_nsfid_for_url(input, out outNsfid, ref error);
                    if (status != (int)ErrorCode.Ok)
                        throw NativeMethods.DecodeError(error);

                    return NativeMethods.ReadUtf8(outNsfid);
                }
                finally
                {
                    // Owned by the caller per the header: always released, on both
                    // the success and the throw path.
                    if (outNsfid != IntPtr.Zero) NativeMethods.nodestone_string_free(outNsfid);
                }
            }
            finally
            {
                System.Runtime.InteropServices.Marshal.FreeHGlobal(input);
            }
        }

        /// <summary>
        /// Invokes one of the version entry points and decodes its static-storage
        /// string. Deliberately does not swallow load failures: a missing or
        /// mismatched <c>nodestone</c> library must surface as a
        /// <see cref="DllNotFoundException"/> / <see cref="EntryPointNotFoundException"/>
        /// at first use rather than masquerading as an empty version string.
        /// </summary>
        private static string ReadStatic(Func<IntPtr> reader)
        {
            return NativeMethods.ReadUtf8(reader());
        }
    }
}
