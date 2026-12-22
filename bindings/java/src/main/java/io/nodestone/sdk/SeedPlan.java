/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk;

import java.util.ArrayList;
import java.util.Collections;
import java.util.List;

/**
 * A read-only plan of which local files a cached torrent would seed.
 *
 * <p>The plan is computed from the cached {@code .torrent} and the files
 * currently on disk. It never adds a torrent to the session.
 */
public final class SeedPlan {

    /** One torrent file in a {@link SeedPlan}. */
    public static final class FilePlan {
        private final int fileIndex;
        private final String relPath;
        private final String expectedPath;
        private final long size;
        private final long actualSize;
        private final boolean present;

        public FilePlan(int fileIndex, String relPath, String expectedPath, long size,
                        long actualSize, boolean present) {
            this.fileIndex = fileIndex;
            this.relPath = relPath == null ? "" : relPath;
            this.expectedPath = expectedPath == null ? "" : expectedPath;
            this.size = size;
            this.actualSize = actualSize;
            this.present = present;
        }

        public int fileIndex() {
            return fileIndex;
        }

        public String relPath() {
            return relPath;
        }

        public String expectedPath() {
            return expectedPath;
        }

        public long size() {
            return size;
        }

        /** Size on disk, or {@code -1} when the file is absent. */
        public long actualSize() {
            return actualSize;
        }

        /** True when a regular file exists with exactly the declared size. */
        public boolean present() {
            return present;
        }
    }

    private final String torrenthash;
    private final String name;
    private final String contentPath;
    private final List<FilePlan> files;
    private final List<Integer> missing;
    private final List<Integer> sizeMismatch;

    public SeedPlan(String torrenthash, String name, String contentPath, List<FilePlan> files,
                    List<Integer> missing, List<Integer> sizeMismatch) {
        this.torrenthash = torrenthash == null ? "" : torrenthash;
        this.name = name == null ? "" : name;
        this.contentPath = contentPath == null ? "" : contentPath;
        this.files = Collections.unmodifiableList(new ArrayList<>(files));
        this.missing = Collections.unmodifiableList(new ArrayList<>(missing));
        this.sizeMismatch = Collections.unmodifiableList(new ArrayList<>(sizeMismatch));
    }

    /** JNI factory: avoids reflective field access in native glue. */
    public static SeedPlan fromNative(String torrenthash, String name, String contentPath,
                                      int[] fileIndexes, String[] relPaths,
                                      String[] expectedPaths, long[] sizes,
                                      long[] actualSizes, boolean[] presents,
                                      int[] missing, int[] sizeMismatch) {
        int count = fileIndexes.length;
        List<FilePlan> files = new ArrayList<>(count);
        for (int i = 0; i < count; i++) {
            files.add(new FilePlan(fileIndexes[i], relPaths[i], expectedPaths[i], sizes[i],
                    actualSizes[i], presents[i]));
        }
        return new SeedPlan(torrenthash, name, contentPath, files,
                boxed(missing), boxed(sizeMismatch));
    }

    private static List<Integer> boxed(int[] values) {
        List<Integer> out = new ArrayList<>(values.length);
        for (int value : values) {
            out.add(value);
        }
        return out;
    }

    public String torrenthash() {
        return torrenthash;
    }

    public String name() {
        return name;
    }

    /** Directory the files would be served from. */
    public String contentPath() {
        return contentPath;
    }

    public List<FilePlan> files() {
        return files;
    }

    /** Indices of files that do not exist. */
    public List<Integer> missing() {
        return missing;
    }

    /** Indices of files that exist with the wrong size. */
    public List<Integer> sizeMismatch() {
        return sizeMismatch;
    }

    /** True when every planned file is present with the declared size. */
    public boolean complete() {
        return missing.isEmpty() && sizeMismatch.isEmpty();
    }
}
