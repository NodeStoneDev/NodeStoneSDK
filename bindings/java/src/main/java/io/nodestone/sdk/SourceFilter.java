/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk;

/**
 * Which HTTP sources a torrent may use as web seeds, mapping the C ABI's
 * {@code source_filter} field.
 *
 * <p>Nodestone torrents are pure-HTTP: every piece comes from a URL seed rather
 * than from BitTorrent peers. A torrent carries the origin URL it was minted
 * from plus any mirrors, and this setting decides which of those the SDK is
 * allowed to contact.
 *
 * <p>The C ABI accepts the strings {@code both}, {@code mirror} and
 * {@code origin}, or the numeric enum values 1 through 3, and reports numeric
 * values in effective-options JSON. {@link Options} serializes the value as a
 * string ({@link #ALL} by omitting the field), while {@link #wireValue()}
 * exposes the numeric value.
 */
public enum SourceFilter {

    /**
     * Use both the origin URL and any mirrors the torrent carries. The SDK
     * default. Numeric value {@code 1}; string form {@code "both"}.
     */
    ALL(1),

    /**
     * Mirrors only — never contact the origin host directly. Useful when the
     * origin is metered or geo-blocked. Numeric value {@code 2}; string form
     * {@code "mirror"}.
     */
    MIRRORS_ONLY(2),

    /**
     * Origin only — ignore mirrors. Useful to reproduce a mirror-side failure,
     * or to pin a session to the canonical host. Numeric value {@code 3};
     * string form {@code "origin"}.
     */
    ORIGIN_ONLY(3);

    private final int wireValue;

    SourceFilter(int wireValue) {
        this.wireValue = wireValue;
    }

    /** The numeric value the C ABI accepts and reports for this filter. */
    public int wireValue() {
        return wireValue;
    }
}
