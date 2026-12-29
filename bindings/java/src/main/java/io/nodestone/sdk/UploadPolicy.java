/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk;

import java.util.Objects;

/**
 * Upload behaviour policy, mirroring {@code upload_policy} in the JSON C ABI.
 *
 * <p>The defaults are the service defaults: seeding on a metered network is
 * off, uploading while downloading is on, and network-cost detection is on.
 */
public final class UploadPolicy {

    /** The SDK defaults: do not seed on metered networks, upload while downloading, detect cost. */
    public static final UploadPolicy DEFAULT = new UploadPolicy(false, true, true);

    private final boolean seedOnMetered;
    private final boolean uploadWhileDownloading;
    private final boolean detectNetworkCost;

    private UploadPolicy(boolean seedOnMetered, boolean uploadWhileDownloading,
                         boolean detectNetworkCost) {
        this.seedOnMetered = seedOnMetered;
        this.uploadWhileDownloading = uploadWhileDownloading;
        this.detectNetworkCost = detectNetworkCost;
    }

    /** A policy with the three flags set explicitly. */
    public static UploadPolicy of(boolean seedOnMetered, boolean uploadWhileDownloading,
                                  boolean detectNetworkCost) {
        return new UploadPolicy(seedOnMetered, uploadWhileDownloading, detectNetworkCost);
    }

    /** Whether seeding is allowed when the network is reported as metered. */
    public boolean seedOnMetered() {
        return seedOnMetered;
    }

    /**
     * Whether torrents may upload while they are still downloading. When
     * false, piece payload uploads are hard-blocked on every network type for
     * the duration of an active download on this client; explicit seeding
     * after the download finishes is not disabled by this flag.
     */
    public boolean uploadWhileDownloading() {
        return uploadWhileDownloading;
    }

    /** Whether the SDK should detect whether the current network is metered. */
    public boolean detectNetworkCost() {
        return detectNetworkCost;
    }

    /** The JSON object used by the {@code upload_policy} operation. */
    String toJson() {
        return "{\"seed_on_metered\":" + seedOnMetered
                + ",\"upload_while_downloading\":" + uploadWhileDownloading
                + ",\"detect_network_cost\":" + detectNetworkCost + "}";
    }

    @Override
    public boolean equals(Object other) {
        if (this == other) {
            return true;
        }
        if (!(other instanceof UploadPolicy)) {
            return false;
        }
        UploadPolicy policy = (UploadPolicy) other;
        return seedOnMetered == policy.seedOnMetered
                && uploadWhileDownloading == policy.uploadWhileDownloading
                && detectNetworkCost == policy.detectNetworkCost;
    }

    @Override
    public int hashCode() {
        return Objects.hash(seedOnMetered, uploadWhileDownloading, detectNetworkCost);
    }

    @Override
    public String toString() {
        return "UploadPolicy[seedOnMetered=" + seedOnMetered
                + ", uploadWhileDownloading=" + uploadWhileDownloading
                + ", detectNetworkCost=" + detectNetworkCost + "]";
    }
}
