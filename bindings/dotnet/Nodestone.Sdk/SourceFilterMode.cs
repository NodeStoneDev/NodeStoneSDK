/*
 * Nodestone Client SDK — .NET binding: which HTTP sources may act as web seeds.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

namespace Nodestone
{
    /// <summary>
    /// Which HTTP sources a torrent may use as web seeds, mapping the C ABI's
    /// <c>source_filter</c> field.
    /// </summary>
    /// <remarks>
    /// <para>
    /// The header accepts the strings <c>both</c>, <c>mirror</c> and
    /// <c>origin</c>, or the numeric enum values 1 through 3. This binding sends
    /// the strings for configured options, while
    /// <see cref="NodestoneClient.OptionsJson"/> reports the effective value as
    /// the matching numeric value.
    /// </para>
    /// <para>
    /// A value read back from <see cref="NodestoneClient.OptionsJson"/> can
    /// therefore be cast straight to this enum.
    /// </para>
    /// </remarks>
    public enum SourceFilterMode
    {
        /// <summary>
        /// Use both the origin URL and any mirrors the torrent carries. This is
        /// the SDK default; numeric value <c>1</c>, string <c>"both"</c>.
        /// </summary>
        All = 1,

        /// <summary>
        /// Mirrors only — never contact the origin host directly. Useful when
        /// the origin is metered or geo-blocked. Numeric value <c>2</c>, string
        /// <c>"mirror"</c>.
        /// </summary>
        MirrorsOnly = 2,

        /// <summary>
        /// Origin only — ignore mirrors. Useful to reproduce a mirror-side
        /// failure, or to pin a session to the canonical host. Numeric value
        /// <c>3</c>, string <c>"origin"</c>.
        /// </summary>
        OriginOnly = 3,
    }
}
