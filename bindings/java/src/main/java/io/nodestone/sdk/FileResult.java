/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk;

/**
 * One successful entry of a {@link BatchResult}, decoded from a successful
 * {@code results} item in the batch JSON.
 *
 * <p>{@link #torrenthash()} is empty for entries delivered as a raw file
 * rather than from a torrent, which is how a caller tells the two apart.
 */
public final class FileResult {

    private final String nsfid;
    private final String localPath;
    private final String origUrl;
    private final String torrenthash;

    public FileResult(String nsfid, String localPath, String origUrl, String torrenthash) {
        this.nsfid = nsfid == null ? "" : nsfid;
        this.localPath = localPath == null ? "" : localPath;
        this.origUrl = origUrl == null ? "" : origUrl;
        this.torrenthash = torrenthash == null ? "" : torrenthash;
    }

    /** The NSFID this entry answers, i.e. the batch result's map key. */
    public String nsfid() {
        return nsfid;
    }

    /** Local path holding the requested bytes. */
    public String localPath() {
        return localPath;
    }

    /** The Mojang-original URL this file was published at. */
    public String origUrl() {
        return origUrl;
    }

    /** The torrent the file came from; empty when it was delivered as a raw file. */
    public String torrenthash() {
        return torrenthash;
    }

    /** True when the bytes came out of a torrent rather than an inline delivery. */
    public boolean isFromTorrent() {
        return !torrenthash.isEmpty();
    }

    @Override
    public String toString() {
        return "FileResult[" + nsfid + " -> " + localPath + "]";
    }
}
