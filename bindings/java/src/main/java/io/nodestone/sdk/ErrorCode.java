/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk;

/**
 * The error codes defined by the {@code nodestone} C ABI
 * ({@code include/nodestone/nodestone.h}).
 *
 * <p>The numeric values are part of the SDK's ABI: launchers switch on them, so
 * they are reproduced here exactly and must never be renumbered. New codes are
 * appended by the SDK, which is why {@link #fromCode(int)} exists and never
 * throws.
 */
public enum ErrorCode {

    /** The call succeeded. */
    OK(0, "Ok"),

    /** The caller passed a null path, an empty NSFID, and so on. */
    INVALID_ARGUMENT(1, "InvalidArgument"),
    /** The client was used before initialisation, or after shutdown. */
    NOT_INITIALISED(2, "NotInitialised"),

    /** No configured manifest source could be reached. */
    SOURCE_UNREACHABLE(10, "SourceUnreachable"),
    /** The fetched manifest failed one of the four verification steps. */
    MANIFEST_REJECTED(11, "ManifestRejected"),
    /** Every source rejected the manifest. */
    NO_USABLE_SOURCE(12, "NoUsableSource"),
    /** A manifest tried to roll the cache back to an older revision. */
    REVISION_ROLLBACK(13, "RevisionRollback"),
    /** The fetched bytes did not match their expected SHA-256 / info-hash. */
    INTEGRITY_FAILURE(14, "IntegrityFailure"),

    /**
     * The requested NSFID is not in the manifest.
     *
     * <p>The protocol forbids falling back to plain HTTP here, so the thrown
     * exception carries {@code origUrl}, {@code nsfid} and {@code localRevision}
     * for the launcher to decide what to do.
     */
    NOT_FOUND(20, "NotFound"),

    /** The torrent referenced by the manifest could not be obtained. */
    TORRENT_UNAVAILABLE(30, "TorrentUnavailable"),
    /** The torrent was obtained but is not a valid BitTorrent v2 torrent. */
    TORRENT_INVALID(31, "TorrentInvalid"),
    /** A download failed or did not finish in time. */
    DOWNLOAD_FAILED(32, "DownloadFailed"),
    /** The operation was cancelled, either through a cancelled progress listener
     *  or because the SDK was shut down underneath it. */
    CANCELLED(33, "Cancelled"),

    /** Filesystem or SQLite failure; see the message. */
    STORAGE_FAILURE(40, "StorageFailure"),
    /** A signature could not be verified with any configured key. */
    SIGNATURE_FAILURE(41, "SignatureFailure"),
    /** Retained for ABI compatibility; this SDK never returns it (TLS trusts the OS store). */
    CA_BUNDLE_MISSING(42, "CaBundleMissing"),
    /** The upload policy forbids seeding on the current network. */
    UPLOAD_DISABLED(43, "UploadDisabled"),
    /** The manifest publishes none of the files of the version being seeded,
     *  which usually means the manifest covers a different Minecraft
     *  distribution. */
    METADATA_UNAVAILABLE(44, "MetadataUnavailable"),
    /** The filesystem ran out of space or the pre-download free-space check failed. */
    DISK_FULL(45, "DiskFull"),

    /** Anything not covered above. */
    INTERNAL(99, "InternalError"),

    /**
     * A code this binding does not know yet.
     *
     * <p>Java-only constant with the value {@code -1}; it is never sent to the
     * native layer. It exists so that a newer SDK can add error codes without
     * breaking launchers compiled against an older jar.
     */
    UNKNOWN(-1, "Unknown");

    private final int code;
    private final String wireName;

    ErrorCode(int code, String wireName) {
        this.code = code;
        this.wireName = wireName;
    }

    /** The numeric value used by the C ABI. */
    public int code() {
        return code;
    }

    /** The stable name the SDK reports for this code, e.g. {@code "NotFound"}. */
    public String wireName() {
        return wireName;
    }

    /** True for everything except {@link #OK}. */
    public boolean isError() {
        return this != OK;
    }

    /**
     * Looks up a code without ever failing.
     *
     * @return the matching constant, or {@link #UNKNOWN} for a value this
     *         binding does not know.
     */
    public static ErrorCode fromCode(int code) {
        for (ErrorCode candidate : values()) {
            if (candidate.code == code) {
                return candidate;
            }
        }
        return UNKNOWN;
    }

    @Override
    public String toString() {
        return wireName + "(" + code + ")";
    }
}
