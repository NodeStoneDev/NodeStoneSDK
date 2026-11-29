/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk;

/**
 * What a torrent lookup produced: either a torrent or a single raw file.
 *
 * <p>A manifest entry names either a BitTorrent v2 torrent or one raw file, so
 * the result is a tagged union. It is modelled as one immutable class with a
 * discriminant rather than two subclasses because the C ABI hands back a plain
 * {@code kind} field: a caller that only wants "do I have a path yet?" should
 * not have to {@code instanceof}, and {@link #localPath()} can then be a clear
 * error instead of a {@code ClassCastException}.
 *
 * <p>Always check {@link #isTorrent()} before {@link #torrent()}.
 */
public final class DeliveryResult {

    private final boolean torrentKind;
    private final TorrentMeta torrent;
    private final String localPath;

    private DeliveryResult(boolean torrentKind, TorrentMeta torrent, String localPath) {
        this.torrentKind = torrentKind;
        this.torrent = torrent;
        this.localPath = localPath;
    }

    /** A result whose entry is a torrent. */
    public static DeliveryResult ofTorrent(TorrentMeta torrent) {
        if (torrent == null) {
            throw new IllegalArgumentException("torrent must not be null");
        }
        return new DeliveryResult(true, torrent, null);
    }

    /**
     * A result whose entry is a single file, already written to
     * {@code localPath}.
     */
    public static DeliveryResult ofFile(String localPath) {
        if (localPath == null) {
            throw new IllegalArgumentException("localPath must not be null");
        }
        return new DeliveryResult(false, null, localPath);
    }

    /** True when {@link #torrent()} is valid, false when {@link #localPath()} is. */
    public boolean isTorrent() {
        return torrentKind;
    }

    /** True when the entry was a single file delivered inline. */
    public boolean isFile() {
        return !torrentKind;
    }

    /**
     * The resolved torrent.
     *
     * @throws IllegalStateException when this result is a direct file
     */
    public TorrentMeta torrent() {
        if (!torrentKind) {
            throw new IllegalStateException("this DeliveryResult is a direct file, not a torrent");
        }
        return torrent;
    }

    /**
     * The local path of the directly delivered file.
     *
     * @throws IllegalStateException when this result is a torrent
     */
    public String localPath() {
        if (torrentKind) {
            throw new IllegalStateException("this DeliveryResult is a torrent, not a direct file");
        }
        return localPath;
    }

    @Override
    public String toString() {
        return torrentKind ? "DeliveryResult[torrent " + torrent + "]"
                : "DeliveryResult[file " + localPath + "]";
    }
}
