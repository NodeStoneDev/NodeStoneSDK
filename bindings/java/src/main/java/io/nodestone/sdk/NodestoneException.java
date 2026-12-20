/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk;

/**
 * The failure of one SDK call: an {@link ErrorCode} plus the diagnostics from
 * the error JSON object returned by the SDK.
 *
 * <p>It is unchecked on purpose. Every SDK failure arrives as a
 * {@code NodestoneException}, and requiring a checked exception here would force
 * {@code try}/{@code catch} around every asset-index lookup while adding no
 * safety; a launcher that ignores a failure wants a crash with a readable
 * message, not a swallowed one.
 *
 * <p>{@link #origUrl()}, {@link #nsfid()} and {@link #localRevision()} are only
 * meaningful for {@link ErrorCode#NOT_FOUND} and the torrent failures; they are
 * null (and {@code -1}) otherwise.
 */
public class NodestoneException extends RuntimeException {

    private static final long serialVersionUID = 1L;

    private final ErrorCode errorCode;
    private final int rawCode;
    private final String origUrl;
    private final String nsfid;
    private final long localRevision;

    /**
     * The constructor the JNI layer uses.
     *
     * @param code          the raw numeric ABI error code
     * @param message       the SDK's human-readable message, never null
     * @param origUrl       the Mojang-original URL, or null
     * @param nsfid         the NSFID that could not be resolved, or null
     * @param localRevision the manifest revision at the time of failure, or -1
     */
    public NodestoneException(int code, String message, String origUrl, String nsfid,
                              long localRevision) {
        this(code, message, origUrl, nsfid, localRevision, null);
    }

    private NodestoneException(int code, String message, String origUrl, String nsfid,
                               long localRevision, Throwable cause) {
        // The cause goes through super() rather than initCause() so the
        // object is fully initialised before it escapes the constructor.
        super(message == null ? "Nodestone error " + code : message, cause);
        this.rawCode = code;
        this.errorCode = ErrorCode.fromCode(code);
        this.origUrl = blankToNull(origUrl);
        this.nsfid = blankToNull(nsfid);
        this.localRevision = localRevision;
    }

    /** A message-only failure, for errors raised on the Java side. */
    public NodestoneException(ErrorCode code, String message) {
        this(code.code(), message, null, null, -1);
    }

    /** A message-only failure that keeps the original cause. */
    public NodestoneException(ErrorCode code, String message, Throwable cause) {
        this(code.code(), message, null, null, -1, cause);
    }

    /** The decoded code; {@link ErrorCode#UNKNOWN} when the SDK is newer than this jar. */
    public ErrorCode errorCode() {
        return errorCode;
    }

    /** The raw numeric code, so callers can compare against future codes. */
    public int rawCode() {
        return rawCode;
    }

    /** The Mojang-original URL this failure is about, or null. */
    public String origUrl() {
        return origUrl;
    }

    /** The NSFID that could not be resolved, or null. */
    public String nsfid() {
        return nsfid;
    }

    /** The manifest revision the SDK had cached at the time of failure, or -1. */
    public long localRevision() {
        return localRevision;
    }

    /**
     * True when the SDK simply does not know the URL.
     *
     * <p>Launchers branch on this to fall back to their own HTTP download, which
     * is exactly what the protocol expects them to decide for themselves.
     */
    public boolean isNotFound() {
        return errorCode == ErrorCode.NOT_FOUND;
    }

    @Override
    public String toString() {
        StringBuilder text = new StringBuilder();
        text.append("NodestoneException[").append(errorCode.wireName())
                .append(", code=").append(rawCode).append("]: ").append(getMessage());
        if (origUrl != null) {
            text.append("\n  origUrl:  ").append(origUrl);
        }
        if (nsfid != null) {
            text.append("\n  nsfid:    ").append(nsfid);
        }
        if (localRevision >= 0) {
            text.append("\n  revision: ").append(localRevision);
        }
        return text.toString();
    }

    /** The error JSON may use an empty string for an absent field; normalize it to null. */
    private static String blankToNull(String value) {
        return value == null || value.isEmpty() ? null : value;
    }
}
