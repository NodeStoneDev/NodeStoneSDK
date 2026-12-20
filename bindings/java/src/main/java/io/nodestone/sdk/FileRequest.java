/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk;

/**
 * One entry of a batch download request, serialized as an item of the
 * {@code requests} array in the operation JSON.
 *
 * <p>{@link #identifier()} accepts either an origin URL or an NSFID — the SDK
 * recognises which — but URLs handed to the SDK must be the <em>official
 * Mojang</em> ones, never a mirror URL: choosing the mirror is the SDK's job.
 */
public final class FileRequest {

    private final String identifier;
    private final String targetPath;

    /**
     * @param identifier an NSFID or an origin URL
     * @param targetPath absolute destination, or null to derive it from the
     *                   URL path below the origin host
     */
    public FileRequest(String identifier, String targetPath) {
        if (identifier == null || identifier.trim().isEmpty()) {
            throw new IllegalArgumentException("identifier must not be empty");
        }
        this.identifier = identifier;
        this.targetPath = targetPath == null || targetPath.isEmpty() ? null : targetPath;
    }

    /** A request whose destination the SDK derives from the URL. */
    public static FileRequest of(String identifier) {
        return new FileRequest(identifier, null);
    }

    /** A request that writes the file to an explicit destination. */
    public static FileRequest to(String identifier, String targetPath) {
        return new FileRequest(identifier, targetPath);
    }

    /** The NSFID or origin URL to resolve. */
    public String identifier() {
        return identifier;
    }

    /** The absolute destination, or null to let the SDK derive it. */
    public String targetPath() {
        return targetPath;
    }

    @Override
    public String toString() {
        return "FileRequest[" + identifier + (targetPath == null ? "" : " -> " + targetPath) + "]";
    }
}
