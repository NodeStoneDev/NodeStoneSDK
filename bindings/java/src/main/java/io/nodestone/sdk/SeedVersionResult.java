/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk;

/**
 * What seeding one manifest version achieved, mirroring
 * {@code NodestoneSeedVersionResult}.
 *
 * <p>Seeding a version is a best-effort operation: the counts here say how much
 * of the version actually became seedable, and the {@link #missing()},
 * {@link #unknown()} and {@link #torrentHashes()} arrays say which parts did
 * not. Nothing in this class is a failure by itself — the call only throws when
 * the version could not be read at all.
 *
 * <p>The arrays are capped by the C ABI (currently 32 entries each) while the
 * counts are not, so a large version reports more problems than it lists. The
 * JNI layer copies every string out of the result before freeing it, so an
 * instance is safe to keep after the call returns.
 */
public final class SeedVersionResult {

    private final String versionId;
    private final long torrentsAdded;
    private final long filesSeeded;
    private final long filesMissing;
    private final long filesUnknown;
    private final String[] torrentHashes;
    private final String[] missing;
    private final String[] unknown;

    public SeedVersionResult(String versionId, long torrentsAdded, long filesSeeded,
                             long filesMissing, long filesUnknown, String[] torrentHashes,
                             String[] missing, String[] unknown) {
        this.versionId = versionId == null ? "" : versionId;
        this.torrentsAdded = torrentsAdded;
        this.filesSeeded = filesSeeded;
        this.filesMissing = filesMissing;
        this.filesUnknown = filesUnknown;
        this.torrentHashes = copy(torrentHashes);
        this.missing = copy(missing);
        this.unknown = copy(unknown);
    }

    /**
     * Builds a result from the fields the JNI layer reads out of
     * {@code NodestoneSeedVersionResult}.
     *
     * <p>Present so the JNI glue needs no reflective field access, following the
     * same pattern as {@link BatchResult#fromNative}.
     *
     * @param versionId     the version that was seeded
     * @param torrentsAdded how many torrents the client took on
     * @param filesSeeded   how many files are now available as web seeds
     * @param filesMissing  how many files the local payload lacks
     * @param filesUnknown  how many files nothing is known about yet
     * @param torrentHashes the torrents the version resolved to
     * @param missing       a capped sample of the missing files
     * @param unknown       a capped sample of the unknown files
     */
    public static SeedVersionResult fromNative(String versionId, long torrentsAdded,
                                               long filesSeeded, long filesMissing,
                                               long filesUnknown, String[] torrentHashes,
                                               String[] missing, String[] unknown) {
        return new SeedVersionResult(versionId, torrentsAdded, filesSeeded, filesMissing,
                filesUnknown, torrentHashes, missing, unknown);
    }

    /** The manifest version id this result describes; never null. */
    public String versionId() {
        return versionId;
    }

    /** How many torrents the client added for this version. */
    public long torrentsAdded() {
        return torrentsAdded;
    }

    /** How many files are now offered as web seeds. */
    public long filesSeeded() {
        return filesSeeded;
    }

    /** How many files could not be seeded because the payload lacks them. */
    public long filesMissing() {
        return filesMissing;
    }

    /** How many files could not be classified either way. */
    public long filesUnknown() {
        return filesUnknown;
    }

    /** The torrent hashes the version resolved to; never null. */
    public String[] torrentHashes() {
        return torrentHashes.clone();
    }

    /** A capped sample of the missing files; never null. */
    public String[] missing() {
        return missing.clone();
    }

    /** A capped sample of the files that could not be classified; never null. */
    public String[] unknown() {
        return unknown.clone();
    }

    /**
     * True when some files were missing, i.e. the payload is not a complete copy
     * of the version.
     *
     * <p>The usual reason is a partially downloaded game directory, which is a
     * normal state during an update rather than an error.
     */
    public boolean hasMissingFiles() {
        return filesMissing > 0;
    }

    @Override
    public String toString() {
        return "SeedVersionResult[" + versionId + ": " + torrentsAdded + " torrents, "
                + filesSeeded + " seeded, " + filesMissing + " missing, "
                + filesUnknown + " unknown]";
    }

    private static String[] copy(String[] values) {
        return values == null ? new String[0] : values.clone();
    }
}
