/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk;

/**
 * Which HTTP sources a torrent may use as web seeds, mirroring the C ABI's
 * {@code source_filter} field.
 *
 * <p>Nodestone torrents are pure-HTTP: every piece comes from a URL seed rather
 * than from BitTorrent peers. A torrent carries the origin URL it was minted
 * from plus any mirrors, and this setting decides which of those the SDK is
 * allowed to contact.
 *
 * <p>Unlike the booleans in {@link Options}, this is an enumeration that always
 * states a choice: the C struct spells "unset" as {@code 0} and the three
 * meaningful choices as {@code NODESTONE_SOURCE_*} {@code (1..3)}, so there is
 * no Java constant for "leave it alone" — an {@code Options} instance always
 * carries the filter the client should use.
 */
public enum SourceFilter {

    /**
     * Use both the origin URL and any mirrors the torrent carries. The SDK
     * default; {@code NODESTONE_SOURCE_ORIGIN_AND_MIRRORS} {@code (1)} on the
     * wire.
     */
    ALL(1),

    /**
     * Mirrors only — never contact the origin host directly. Useful when the
     * origin is metered or geo-blocked;
     * {@code NODESTONE_SOURCE_MIRRORS_ONLY} {@code (2)} on the wire.
     */
    MIRRORS_ONLY(2),

    /**
     * Origin only — ignore mirrors. Useful to reproduce a mirror-side failure,
     * or to pin a session to the canonical host;
     * {@code NODESTONE_SOURCE_ORIGIN_ONLY} {@code (3)} on the wire.
     */
    ORIGIN_ONLY(3);

    private final int wireValue;

    SourceFilter(int wireValue) {
        this.wireValue = wireValue;
    }

    /** The value the C struct expects. */
    public int wireValue() {
        return wireValue;
    }
}
