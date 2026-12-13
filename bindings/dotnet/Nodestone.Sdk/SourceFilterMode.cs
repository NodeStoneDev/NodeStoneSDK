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
    /// <para>
    /// The numeric values are part of the ABI and match <c>c_api.h</c>; keep them
    /// in sync if the header ever gains a mode. They start at 1, not 0, because 0
    /// is the ABI's "leave the current value alone" —
    /// <c>NODESTONE_SOURCE_ORIGIN_AND_MIRRORS</c> is 1,
    /// <c>NODESTONE_SOURCE_MIRRORS_ONLY</c> is 2 and
    /// <c>NODESTONE_SOURCE_ORIGIN_ONLY</c> is 3. The C side translates them to the
    /// C++ enum by subtracting one.
    /// </para>
    /// <para>
    /// <see cref="NodestoneClient.OptionsJson"/> reports this field in the same
    /// numbering, so a value read back from the document can be cast straight to
    /// this enum; the .NET binding does not rewrite the string it is handed.
    /// </para>
    /// </remarks>
    public enum SourceFilterMode
    {
        /// <summary>
        /// Use both the origin URL and any mirrors the torrent carries. This is
        /// the SDK default; <c>1</c> on the wire.
        /// </summary>
        All = 1,

        /// <summary>
        /// Mirrors only — never contact the origin host directly. Useful when
        /// the origin is metered or geo-blocked. <c>2</c> on the wire.
        /// </summary>
        MirrorsOnly = 2,

        /// <summary>
        /// Origin only — ignore mirrors. Useful to reproduce a mirror-side
        /// failure, or to pin a session to the canonical host. <c>3</c> on the
        /// wire.
        /// </summary>
        OriginOnly = 3,
    }
}
