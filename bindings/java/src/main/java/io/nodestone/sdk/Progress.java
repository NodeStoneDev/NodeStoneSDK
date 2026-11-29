/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk;

/**
 * A snapshot of a batch download's progress.
 *
 * <p>The C ABI hands the SDK's own {@code current_nsfid} pointer to the callback
 * and documents it as valid only for the duration of the call, so this class
 * copies it into a Java {@code String}. Instances are therefore safe to keep
 * (for example to build a log line later), unlike the struct they came from.
 */
public final class Progress {

    private final int filesDone;
    private final int filesTotal;
    private final long bytesDone;
    private final long bytesTotal;
    private final String currentNsfid;
    private final double rate;

    public Progress(int filesDone, int filesTotal, long bytesDone, long bytesTotal,
                    String currentNsfid, double rate) {
        this.filesDone = filesDone;
        this.filesTotal = filesTotal;
        this.bytesDone = bytesDone;
        this.bytesTotal = bytesTotal;
        this.currentNsfid = currentNsfid == null || currentNsfid.isEmpty() ? null : currentNsfid;
        this.rate = rate;
    }

    /** Files completed so far. */
    public int filesDone() {
        return filesDone;
    }

    /** How many files the batch asked for. */
    public int filesTotal() {
        return filesTotal;
    }

    /** Bytes downloaded so far. */
    public long bytesDone() {
        return bytesDone;
    }

    /** The batch's total expected payload in bytes. */
    public long bytesTotal() {
        return bytesTotal;
    }

    /** The file currently being transferred, or null between files. */
    public String currentNsfid() {
        return currentNsfid;
    }

    /** Smoothed downloads per second. */
    public double rate() {
        return rate;
    }

    /**
     * Completion in {@code [0, 1]}, or 0 when the total is not known yet.
     *
     * <p>Derived from bytes rather than files because a batch is usually
     * dominated by a few large assets; a file-count fraction would sit at 90%
     * for most of the download.
     */
    public double fraction() {
        if (bytesTotal <= 0) {
            return 0.0;
        }
        double value = (double) bytesDone / (double) bytesTotal;
        return value < 0.0 ? 0.0 : (value > 1.0 ? 1.0 : value);
    }

    @Override
    public String toString() {
        return String.format("Progress[%d/%d files, %d/%d bytes, %.1f%%, %.1f B/s, %s]",
                filesDone, filesTotal, bytesDone, bytesTotal, fraction() * 100.0, rate,
                currentNsfid == null ? "-" : currentNsfid);
    }
}
