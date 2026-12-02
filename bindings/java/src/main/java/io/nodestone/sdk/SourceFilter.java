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
 * <p>Unlike the booleans in {@link Options}, this is genuinely an enumeration:
 * there is no "default" state distinct from {@link #ALL}, because the C struct
 * spells the default as {@code 0} and there is no meaningful fourth option for
 * "unspecified".
 */
public enum SourceFilter {

    /**
     * Use both the origin URL and any mirrors the torrent carries. The SDK
     * default; {@code 0} on the wire.
     */
    ALL(0),

    /**
     * Mirrors only — never contact the origin host directly. Useful when the
     * origin is metered or geo-blocked.
     */
    MIRRORS_ONLY(1),

    /**
     * Origin only — ignore mirrors. Useful to reproduce a mirror-side failure,
     * or to pin a session to the canonical host.
     */
    ORIGIN_ONLY(2);

    private final int wireValue;

    SourceFilter(int wireValue) {
        this.wireValue = wireValue;
    }

    /** The value the C struct expects. */
    public int wireValue() {
        return wireValue;
    }
}
