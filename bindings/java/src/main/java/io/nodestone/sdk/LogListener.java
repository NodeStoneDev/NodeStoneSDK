/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk;

/**
 * Receives human-readable diagnostics from the SDK.
 *
 * <p>Installed with {@link NodestoneClient#setLogListener(LogListener)}; the SDK
 * uses it to explain why a manifest source was abandoned, why a torrent was not
 * downloaded, and so on. A launcher should wire this to its normal logger,
 * because these messages are what makes a bug report actionable.
 *
 * <p>Invoked synchronously on the thread that called the operation, before the
 * native call returns. Implementations must be non-blocking and must not call
 * back into the client that emitted the message; the message itself is only
 * valid for the duration of the call, so copy it if it must outlive the
 * callback (Java does this automatically). Exceptions thrown by the listener
 * are discarded so a broken logger cannot fail the SDK call.
 */
@FunctionalInterface
public interface LogListener {

    /**
     * @param level   0 = info, 1 = warning, 2 = error, matching the C ABI
     * @param message the diagnostic text
     */
    void onLog(int level, String message);

    /** Convenience: severity of an {@code onLog} callback. */
    static String levelName(int level) {
        switch (level) {
            case 0:
                return "INFO";
            case 1:
                return "WARN";
            case 2:
                return "ERROR";
            default:
                return "LEVEL" + level;
        }
    }
}
