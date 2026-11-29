/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk;

/**
 * Receives download progress and decides whether the download continues.
 *
 * <p>Unlike the C++ {@code ProgressCallback}, which only observes, this one
 * returns a {@code boolean} because the C ABI's callback can abort: returning
 * {@code false} cancels the batch, and the SDK surfaces that as
 * {@link ErrorCode#CANCELLED}. That is the only way to stop a
 * {@code downloadFiles()} call that is already running, since the call blocks
 * the calling thread.
 *
 * <p><b>Threading.</b> Implementations are invoked on the SDK's libtorrent
 * thread, not on the caller's. Two consequences follow:
 *
 * <ul>
 *   <li>Do not touch Swing/JavaFX/Android UI directly; marshal to the UI thread.
 *   <li>Do not call back into the same {@link NodestoneClient}. It serialises
 *       its batch operations, so a re-entrant call deadlocks.
 * </ul>
 *
 * <p>An exception thrown by an implementation is swallowed, logged by the JNI
 * layer, and treated as {@code false} (abort), because letting it propagate
 * across the FFI boundary would be undefined behaviour.
 */
@FunctionalInterface
public interface ProgressListener {

    /**
     * @param progress an immutable snapshot; safe to retain
     * @return true to continue, false to abort the download
     */
    boolean onProgress(Progress progress);

    /** A listener that never aborts and ignores the values; the usual second argument. */
    ProgressListener IGNORE = progress -> true;
}
