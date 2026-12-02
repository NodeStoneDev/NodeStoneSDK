/*
 * Nodestone Client SDK — .NET binding: which HTTP sources may act as web seeds.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

namespace Nodestone
{
    /// <summary>
    /// Mirror of the C ABI's <c>source_filter</c> field: which HTTP sources a
    /// torrent may use as web seeds.
    /// </summary>
    /// <remarks>
    /// The numeric values are part of the ABI and match <c>c_api.h</c>; keep them
    /// in sync if the header ever gains a mode.
    /// </remarks>
    public enum SourceFilterMode
    {
        /// <summary>
        /// Use both the origin URL and any mirrors the torrent carries. This is
        /// the SDK default; <c>0</c> on the wire.
        /// </summary>
        All = 0,

        /// <summary>
        /// Mirrors only — never contact the origin host directly. Useful when
        /// the origin is metered or geo-blocked.
        /// </summary>
        MirrorsOnly = 1,

        /// <summary>
        /// Origin only — ignore mirrors. Useful to reproduce a mirror-side
        /// failure, or to pin a session to the canonical host.
        /// </summary>
        OriginOnly = 2,
    }
}
