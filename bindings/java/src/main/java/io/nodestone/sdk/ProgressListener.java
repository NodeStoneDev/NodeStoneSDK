/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk;

/**
 * Receives download progress and decides whether the download continues.
 *
 * <p>This callback returns a {@code boolean} because the C ABI's callback can
 * abort: returning {@code false} cancels the batch, and the SDK surfaces that as
 * {@link ErrorCode#CANCELLED}. That is the only way to stop a
 * {@code downloadFiles()} call that is already running, since the call blocks
 * the calling thread.
 *
 * <p><b>Threading.</b> Implementations are invoked synchronously on the thread
 * that called the batch operation, before that call returns. Keep the callback
 * short: the operation waits for it. Do not call back into the same
 * {@link NodestoneClient} from the listener.
 *
 * <p>An exception thrown by an implementation is captured by the JNI layer,
 * treated as an abort, and rethrown on the calling thread when the native call
 * unwinds; it never crosses the FFI boundary directly.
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
