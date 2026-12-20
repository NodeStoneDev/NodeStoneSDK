/*
 * Nodestone Client SDK — Java binding: the upload budget.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk;

/**
 * Caps on what this client may upload.
 *
 * <p>A rate ceiling in bytes per second and a daily ceiling in bytes, both
 * {@code 0} meaning "unlimited". On the wire this is the {@code upload_limits}
 * JSON object with {@code rate_limit} and {@code daily_limit} fields.
 *
 * <p>Seeding is on by default — what a client downloads it also keeps available
 * to other peers. That is what makes the protocol cheap for everyone, but it is
 * not always what a user expects from a launcher on a metered connection, so
 * both ceilings exist. Neither ever removes a torrent or a file: they only stop
 * the uploading, and lowering one takes effect immediately.
 *
 * <p>Instances are immutable and compare by value, so a budget can be held in a
 * field, put in a map, or shared between clients.
 */
public final class UploadLimits {

    /** No ceiling in either dimension. */
    private static final UploadLimits UNLIMITED = new UploadLimits(0, 0);

    private final long rateLimit;
    private final long dailyLimit;

    private UploadLimits(long rateLimit, long dailyLimit) {
        this.rateLimit = rateLimit;
        this.dailyLimit = dailyLimit;
    }

    /**
     * A budget.
     *
     * @param rateLimit  upload throughput ceiling in bytes per second across all
     *                   torrents; {@code 0} for unlimited
     * @param dailyLimit payload bytes allowed per UTC day; {@code 0} for
     *                   unlimited
     * @return the budget
     * @throws IllegalArgumentException when either value is negative; both limits
     *         are non-negative byte counts (0 = unlimited), so a negative value is
     *         rejected instead of being silently coerced
     */
    public static UploadLimits of(long rateLimit, long dailyLimit) {
        if (rateLimit < 0 || dailyLimit < 0) {
            throw new IllegalArgumentException(
                    "upload limits must be >= 0 (0 means unlimited)");
        }
        if (rateLimit == 0 && dailyLimit == 0) {
            return UNLIMITED;
        }
        return new UploadLimits(rateLimit, dailyLimit);
    }

    /** No ceiling in either dimension. */
    public static UploadLimits unlimited() {
        return UNLIMITED;
    }

    /** Only a throughput ceiling. */
    public static UploadLimits rateOnly(long bytesPerSecond) {
        return of(bytesPerSecond, 0);
    }

    /** Only a daily ceiling. */
    public static UploadLimits dailyOnly(long bytesPerDay) {
        return of(0, bytesPerDay);
    }

    /** Upload throughput ceiling in bytes per second; 0 = unlimited. */
    public long rateLimit() {
        return rateLimit;
    }

    /**
     * Payload bytes allowed per UTC day; 0 = unlimited.
     *
     * <p>The counter behind it is what {@link NodestoneClient#uploadedToday()}
     * reports and what {@link NodestoneClient#remainingDailyUpload()} subtracts
     * from; it is persisted, so restarting the launcher does not reset the day's
     * budget.
     */
    public long dailyLimit() {
        return dailyLimit;
    }

    /** True when neither dimension is capped. */
    public boolean isUnlimited() {
        return rateLimit == 0 && dailyLimit == 0;
    }

    @Override
    public boolean equals(Object other) {
        if (this == other) {
            return true;
        }
        if (!(other instanceof UploadLimits)) {
            return false;
        }
        UploadLimits that = (UploadLimits) other;
        return rateLimit == that.rateLimit && dailyLimit == that.dailyLimit;
    }

    @Override
    public int hashCode() {
        return (int) (rateLimit ^ (rateLimit >>> 32)) * 31 + (int) (dailyLimit ^ (dailyLimit >>> 32));
    }

    @Override
    public String toString() {
        if (isUnlimited()) {
            return "UploadLimits[unlimited]";
        }
        return "UploadLimits[rate=" + (rateLimit == 0 ? "unlimited" : rateLimit + " B/s")
                + ", daily=" + (dailyLimit == 0 ? "unlimited" : dailyLimit + " B/day") + "]";
    }
}
