/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk;

/**
 * The live state of one seeded torrent, mirroring {@code NodestoneSeedStatus}.
 *
 * <p>The C struct points its string fields at buffers owned by the client, and
 * the C ABI only guarantees them until the next seed-status or service call on
 * that client. So the JNI layer copies all three strings into Java
 * {@code String}s before returning, and an instance is safe to keep, log or
 * hand to another thread.
 *
 * <p>{@link #state()} is a coarse classification, not a progress measure: a
 * torrent can sit in {@code "stalled"} at 40% for hours. Use
 * {@link #fraction()} for the byte-level view and {@link #numPeers()} to decide
 * whether anyone is even asking.
 */
public final class SeedStatus {

    /** Verifying what is already on disk; no pieces are served yet. */
    public static final String STATE_CHECKING = "checking";

    /** Still acquiring pieces (a seed that was handed an incomplete payload). */
    public static final String STATE_DOWNLOADING = "downloading";

    /** Complete and serving at least one peer. */
    public static final String STATE_SEEDING = "seeding";

    /** Complete but nobody has connected yet. */
    public static final String STATE_FINISHED = "finished";

    /** No connected peers and no progress — the "is anything happening?" state. */
    public static final String STATE_STALLED = "stalled";

    /** libtorrent reported an error; {@link #progress()} is not advancing. */
    public static final String STATE_ERROR = "error";

    private final String torrenthash;
    private final String name;
    private final String state;
    private final float progress;
    private final long totalSize;
    private final long totalDone;
    private final long totalUpload;
    private final long totalDownload;
    private final double uploadRate;
    private final double downloadRate;
    private final int numPeers;
    private final int numSeeds;
    private final int numComplete;

    public SeedStatus(String torrenthash, String name, String state, float progress,
                      long totalSize, long totalDone, long totalUpload, long totalDownload,
                      double uploadRate, double downloadRate, int numPeers, int numSeeds,
                      int numComplete) {
        this.torrenthash = torrenthash == null ? "" : torrenthash;
        this.name = name == null ? "" : name;
        this.state = state == null || state.isEmpty() ? "unknown" : state;
        this.progress = progress;
        this.totalSize = totalSize;
        this.totalDone = totalDone;
        this.totalUpload = totalUpload;
        this.totalDownload = totalDownload;
        this.uploadRate = uploadRate;
        this.downloadRate = downloadRate;
        this.numPeers = numPeers;
        this.numSeeds = numSeeds;
        this.numComplete = numComplete;
    }

    /**
     * Builds a status from the scalar fields plus the raw state string.
     *
     * <p>Present so the JNI glue needs no reflective field access: it passes
     * primitives and {@code String}s, and Java assembles the object.
     */
    public static SeedStatus fromNative(String torrenthash, String name, String state,
                                        float progress, long totalSize, long totalDone,
                                        long totalUpload, long totalDownload, double uploadRate,
                                        double downloadRate, int numPeers, int numSeeds,
                                        int numComplete) {
        return new SeedStatus(torrenthash, name, state, progress, totalSize, totalDone,
                totalUpload, totalDownload, uploadRate, downloadRate, numPeers, numSeeds,
                numComplete);
    }

    /** 64 lowercase hex characters: the BitTorrent v2 info-hash. */
    public String torrenthash() {
        return torrenthash;
    }

    /** {@code info["name"]}, e.g. {@code "minecraft-1.21-full"}. */
    public String name() {
        return name;
    }

    /** One of the {@code STATE_*} constants, or {@code "unknown"}. */
    public String state() {
        return state;
    }

    /** Completion in {@code [0, 1]} as libtorrent reports it. */
    public float progress() {
        return progress;
    }

    /** Payload size of the whole torrent, in bytes. */
    public long totalSize() {
        return totalSize;
    }

    /** Bytes already verified on disk. */
    public long totalDone() {
        return totalDone;
    }

    /** Bytes uploaded since the torrent was added. */
    public long totalUpload() {
        return totalUpload;
    }

    /** Bytes downloaded since the torrent was added. */
    public long totalDownload() {
        return totalDownload;
    }

    /** Current upload payload rate, in bytes per second. */
    public double uploadRate() {
        return uploadRate;
    }

    /** Current download payload rate, in bytes per second. */
    public double downloadRate() {
        return downloadRate;
    }

    /** Connected peers, including seeds. */
    public int numPeers() {
        return numPeers;
    }

    /** Connected peers that are themselves complete. */
    public int numSeeds() {
        return numSeeds;
    }

    /** Peers that report being complete, whether connected or not. */
    public int numComplete() {
        return numComplete;
    }

    /**
     * Completion clamped into {@code [0, 1]}.
     *
     * <p>libtorrent can briefly report values outside the range while a check
     * is running, so this is the value to show in a progress bar.
     */
    public double fraction() {
        double value = progress;
        return value < 0.0 ? 0.0 : (value > 1.0 ? 1.0 : value);
    }

    /** True when the payload is verified and the torrent is serving. */
    public boolean isSeeding() {
        return STATE_SEEDING.equals(state);
    }

    @Override
    public String toString() {
        return String.format("SeedStatus[%s %s, %s, %.1f%%, up %.0f B/s, %d peers, %d seeds]",
                name, torrenthash, state, fraction() * 100.0, uploadRate, numPeers, numSeeds);
    }
}
