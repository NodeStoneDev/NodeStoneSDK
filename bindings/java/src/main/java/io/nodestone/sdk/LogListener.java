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
 * <p>The listener is persistent: once registered it receives every log event
 * emitted by the client, including events emitted by engine or background
 * threads after the operation that triggered them has returned, until it is
 * replaced, cleared with null or the client is closed. It may be invoked on
 * any thread that emits a log event, not only on the thread that called an
 * operation, so implementations must be thread-safe, must not block for long
 * periods, and must not call back into the client that emitted the message
 * (including {@code close()}). The message is copied into a Java
 * {@code String} before the callback is invoked, so it remains valid if the
 * listener keeps it. Exceptions thrown by the listener are discarded so a
 * broken logger cannot fail the SDK call.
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
