/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk;

/**
 * One mapped file inside a torrent, decoded from a per-file item of the
 * torrent metadata JSON.
 *
 * <p>{@link #relPath()} is the {@code <host>/<sub/path>} key the SDK stores in
 * {@code nsci_cache.rel_path} and the one the torrent indexes by; it is what
 * correlates a manifest entry with a file tree entry, so it is the field worth
 * logging when a lookup goes wrong.
 */
public final class TorrentFile {

    private final int fileIndex;
    private final long size;
    private final boolean padFile;
    private final String relPath;
    private final String origUrl;
    private final String nsfid;

    public TorrentFile(int fileIndex, long size, boolean padFile, String relPath,
                       String origUrl, String nsfid) {
        this.fileIndex = fileIndex;
        this.size = size;
        this.padFile = padFile;
        this.relPath = relPath == null ? "" : relPath;
        this.origUrl = origUrl == null || origUrl.isEmpty() ? null : origUrl;
        this.nsfid = nsfid == null || nsfid.isEmpty() ? null : nsfid;
    }

    /** Position of this file in the torrent's file tree. */
    public int fileIndex() {
        return fileIndex;
    }

    /** Size in bytes; 0 for pad files. */
    public long size() {
        return size;
    }

    /**
     * True when this is a BEP 47 padding file.
     *
     * <p>Padding carries no payload and must be skipped when counting real
     * files or summing expected bytes; the SDK's own {@code real_file_count}
     * does exactly that.
     */
    public boolean isPadFile() {
        return padFile;
    }

    /** {@code <host>/<sub/path>} as the file tree carries it. */
    public String relPath() {
        return relPath;
    }

    /** The origin URL for the torrent's first scheme, or null. */
    public String origUrl() {
        return origUrl;
    }

    /** The {@code url:<Base64>} NSFID for {@link #origUrl()}, or null. */
    public String nsfid() {
        return nsfid;
    }

    @Override
    public String toString() {
        return "TorrentFile[" + fileIndex + ", " + relPath + ", " + size + " bytes"
                + (padFile ? ", pad" : "") + "]";
    }
}
