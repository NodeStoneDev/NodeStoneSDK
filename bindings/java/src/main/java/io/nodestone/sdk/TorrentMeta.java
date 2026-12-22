/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk;

import java.util.ArrayList;
import java.util.Collections;
import java.util.List;

/**
 * A torrent the SDK resolved from {@code latest.json}, decoded from the
 * {@code meta} object of a delivery result.
 *
 * <p>The torrent itself already lives in the SDK's store, so the launcher never
 * has to parse a .torrent file or build a magnet link. {@link #files()} is a
 * convenience the C ABI builds by re-reading the .torrent; it can legitimately
 * be empty when the .torrent was not available locally at the time, in which
 * case the counts and {@link #totalSize()} are still accurate.
 */
public final class TorrentMeta {

    private final String torrenthash;
    private final String name;
    private final String torrentFile;
    private final String deliveryKind;
    private final int fileCount;
    private final int realFileCount;
    private final long totalSize;
    private final boolean fromCache;
    private final List<TorrentFile> files;

    public TorrentMeta(String torrenthash, String name, String torrentFile, String deliveryKind,
                       int fileCount, int realFileCount, long totalSize, boolean fromCache,
                       List<TorrentFile> files) {
        this.torrenthash = torrenthash == null ? "" : torrenthash;
        this.name = name == null ? "" : name;
        this.torrentFile = torrentFile == null || torrentFile.isEmpty() ? null : torrentFile;
        this.deliveryKind = deliveryKind == null || deliveryKind.isEmpty() ? null : deliveryKind;
        this.fileCount = fileCount;
        this.realFileCount = realFileCount;
        this.totalSize = totalSize;
        this.fromCache = fromCache;
        this.files = files == null
                ? Collections.emptyList()
                : Collections.unmodifiableList(new ArrayList<>(files));
    }

    /** 64 lowercase hex characters: the BitTorrent v2 info-hash. */
    public String torrenthash() {
        return torrenthash;
    }

    /**
     * Builds a meta from the scalar fields plus the parallel per-file arrays the
     * JNI layer decodes from the torrent metadata JSON.
     *
     * <p>Arrays rather than objects, for the same reason as
     * {@link BatchResult#fromNative}: the glue stays index arithmetic.
     */
    public static TorrentMeta fromNative(String torrenthash, String name, String torrentFile,
                                         String deliveryKind, int fileCount, int realFileCount,
                                         long totalSize, boolean fromCache,
                                         int[] fileIndexes, long[] fileSizes, boolean[] padFlags,
                                         String[] relPaths, String[] origUrls, String[] nsfids) {
        int count = relPaths == null ? 0 : relPaths.length;
        List<TorrentFile> entries = new ArrayList<>(count);
        for (int i = 0; i < count; i++) {
            entries.add(new TorrentFile(fileIndexes[i], fileSizes[i], padFlags[i],
                    relPaths[i], origUrls[i], nsfids[i]));
        }
        return new TorrentMeta(torrenthash, name, torrentFile, deliveryKind, fileCount,
                realFileCount, totalSize, fromCache, entries);
    }
    /** {@code info["name"]}, e.g. {@code "minecraft-1.21-full"}. */
    public String name() {
        return name;
    }

    /** Local path of the .torrent file, or null when the delivery carried none. */
    public String torrentFile() {
        return torrentFile;
    }

    /**
     * How the torrent was obtained: {@code "integrated"}, {@code "url"},
     * {@code "magnetic"} or {@code "cache"}.
     */
    public String deliveryKind() {
        return deliveryKind;
    }

    /** Number of entries in the expanded file tree, padding included. */
    public int fileCount() {
        return fileCount;
    }

    /** Number of entries that carry payload, i.e. excluding pad files. */
    public int realFileCount() {
        return realFileCount;
    }

    /** Sum of all file sizes, in bytes. */
    public long totalSize() {
        return totalSize;
    }

    /** True when the torrent was already present locally and expanded. */
    public boolean isFromCache() {
        return fromCache;
    }

    /** The file tree, or an empty list when it could not be re-read. */
    public List<TorrentFile> files() {
        return files;
    }

    @Override
    public String toString() {
        return "TorrentMeta[" + torrenthash + ", " + name + ", " + realFileCount + " files, "
                + totalSize + " bytes, " + deliveryKind + (fromCache ? ", cached" : "") + "]";
    }
}
