/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk;

import java.util.ArrayList;
import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/**
 * The outcome of a batch call, decoded from the {@code results} array and the
 * {@code files_verified} / {@code files_unverifiable} tallies of a batch JSON
 * result.
 *
 * <p>The whole reason this type exists: a manifest entry that fails must not
 * abort the batch, because a launcher has to keep starting when one optional
 * asset is missing. So requests that failed are reported in
 * {@link #failures()} while the ones that succeeded are in {@link #files()}.
 *
 * <p>A batch is only thrown out of as a whole for SDK-level problems
 * (manifest unavailable, cancellation, or {@code failFast} tripping), which is
 * why {@code failures} can be non-empty without anything having been thrown.
 */
public final class BatchResult {

    private final List<FileResult> files;
    private final Map<String, ErrorCode> failures;
    private final Map<String, Integer> rawCodes;
    private final int filesVerified;
    private final int filesUnverifiable;

    public BatchResult(List<FileResult> files, Map<String, ErrorCode> failures,
                       Map<String, Integer> rawCodes) {
        this(files, failures, rawCodes, 0, 0);
    }

    public BatchResult(List<FileResult> files, Map<String, ErrorCode> failures,
                       Map<String, Integer> rawCodes, int filesVerified, int filesUnverifiable) {
        this.files = files == null
                ? Collections.emptyList()
                : Collections.unmodifiableList(new ArrayList<>(files));
        Map<String, ErrorCode> decoded = new LinkedHashMap<>();
        if (failures != null) {
            decoded.putAll(failures);
        }
        this.failures = Collections.unmodifiableMap(decoded);
        Map<String, Integer> codes = new LinkedHashMap<>();
        if (rawCodes != null) {
            codes.putAll(rawCodes);
        }
        this.rawCodes = Collections.unmodifiableMap(codes);
        this.filesVerified = filesVerified;
        this.filesUnverifiable = filesUnverifiable;
    }

    /** An empty result, for the degenerate zero-request case. */
    public static BatchResult empty() {
        return new BatchResult(null, null, null);
    }

    /**
     * Builds a result from the parallel arrays the JNI layer decodes from the
     * batch JSON result.
     *
     * <p>Taking arrays rather than collections is deliberate: it keeps the JNI
     * code to plain index arithmetic instead of a second round of
     * {@code jmethodID} lookups for {@code ArrayList} and {@code LinkedHashMap},
     * which is where hand-written glue usually goes wrong.
     *
     * @param nsfids        one per successful entry
     * @param localPaths    parallel to {@code nsfids}
     * @param origUrls      parallel to {@code nsfids}
     * @param torrenthashes parallel to {@code nsfids}
     * @param failedNsfids  one per failed entry
     * @param failedCodes   parallel to {@code failedNsfids}
     * @param filesVerified how many entries were checked against their content
     * @param filesUnverifiable how many entries carried nothing to verify against
     */
    public static BatchResult fromNative(String[] nsfids, String[] localPaths, String[] origUrls,
                                         String[] torrenthashes, String[] failedNsfids,
                                         int[] failedCodes, int filesVerified,
                                         int filesUnverifiable) {
        int fileCount = nsfids == null ? 0 : nsfids.length;
        List<FileResult> entries = new ArrayList<>(fileCount);
        for (int i = 0; i < fileCount; i++) {
            entries.add(new FileResult(nsfids[i], localPaths[i], origUrls[i], torrenthashes[i]));
        }

        int failureCount = failedNsfids == null ? 0 : failedNsfids.length;
        Map<String, ErrorCode> decoded = new LinkedHashMap<>();
        Map<String, Integer> codes = new LinkedHashMap<>();
        for (int i = 0; i < failureCount; i++) {
            int raw = failedCodes == null || i >= failedCodes.length ? ErrorCode.UNKNOWN.code()
                                                                    : failedCodes[i];
            decoded.put(failedNsfids[i], ErrorCode.fromCode(raw));
            codes.put(failedNsfids[i], raw);
        }
        return new BatchResult(entries, decoded, codes, filesVerified, filesUnverifiable);
    }

    /** The entries that succeeded, in the order the SDK reported them. */
    public List<FileResult> files() {
        return files;
    }

    /**
     * The NSFIDs that failed, with their decoded error codes.
     *
     * <p>This map keeps only the decoded error code per failed NSFID; the
     * operation JSON also carries a message and phase for each failure, but they
     * are not retained here. An empty map means everything succeeded.
     */
    public Map<String, ErrorCode> failures() {
        return failures;
    }

    /** The same failures as raw codes, for codes this binding may not know yet. */
    public Map<String, Integer> rawFailureCodes() {
        return rawCodes;
    }

    /** True when every requested file succeeded. */
    public boolean isCompleteSuccess() {
        return failures.isEmpty();
    }

    /** True when at least one file succeeded, so the launcher can proceed. */
    public boolean hasAnyFile() {
        return !files.isEmpty();
    }

    /**
     * How many of the successful entries were verified against their content.
     *
     * <p>Metadata verification is optional, so this count is 0 for the common
     * case where the batch only downloaded files.
     */
    public int filesVerified() {
        return filesVerified;
    }

    /**
     * How many of the successful entries had nothing to verify against — a
     * manifest entry without a hash, for instance.
     *
     * <p>These are neither failures nor verified successes; including them in
     * {@link #files()} is deliberate, so a launcher still gets the file.
     */
    public int filesUnverifiable() {
        return filesUnverifiable;
    }

    /** Convenience lookup: the successful result for an NSFID, or null. */
    public FileResult file(String nsfid) {
        for (FileResult candidate : files) {
            if (candidate.nsfid().equals(nsfid)) {
                return candidate;
            }
        }
        return null;
    }

    @Override
    public String toString() {
        return "BatchResult[" + files.size() + " files, " + failures.size() + " failures"
                + ", verified=" + filesVerified + ", unverifiable=" + filesUnverifiable + "]";
    }
}
