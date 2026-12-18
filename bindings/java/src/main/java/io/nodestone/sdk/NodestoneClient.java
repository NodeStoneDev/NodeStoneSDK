/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk;

import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.List;
import java.util.Objects;

/**
 * The SDK handle: one client per cache directory, backed by the Nodestone 5
 * JSON C ABI ({@code include/nodestone5/ns5.h}).
 *
 * <p>Every operation is a JSON request/response through
 * {@code ns5_client_call()}. Progress and log callbacks are synchronous on the
 * calling thread and never fire after the native call returns.
 *
 * <p><b>Lifetime.</b> {@code create()} opens a native client. {@link #close()}
 * is idempotent, cancels all in-flight operations through
 * {@code ns5_cancel_cancel}, and lets the native handle be closed once the
 * last in-flight Java call has returned. Calls made after {@code close()} throw
 * {@link IllegalStateException} rather than touching freed memory.
 */
public final class NodestoneClient implements AutoCloseable {

    // -- lifecycle --------------------------------------------------------

    /** Guards {@link #handle}, {@link #inFlight} and {@link #closeRequested}. */
    private final Object lifecycle = new Object();

    /** The native {@code ns5_client*}, or 0 once destroyed. */
    private long handle;

    /** Number of native calls currently executing for this client. */
    private int inFlight;

    /** Set by {@link #close()}; the handle is freed after the last call returns. */
    private boolean closeRequested;

    /** The upload budget this client currently has in force. */
    private volatile UploadLimits uploadLimits = UploadLimits.unlimited();

    private NodestoneClient(long handle) {
        this.handle = handle;
    }

    /**
     * Creates a client with the default {@link Options}.
     *
     * @param provider    the trust root, typically {@link Provider#minecraft()}
     * @param cacheDir    where the SDK keeps {@code .nodestone/}; created if absent
     * @param downloadDir where resolved files are written; created if absent
     * @throws NodestoneException when the arguments are unusable or the cache
     *         cannot be opened
     */
    public static NodestoneClient create(Provider provider, Path cacheDir, Path downloadDir) {
        return create(provider, cacheDir, downloadDir, Options.defaults());
    }

    /**
     * Creates a client.
     *
     * @param provider    the trust root, typically {@link Provider#minecraft()}
     * @param cacheDir    where the SDK keeps {@code .nodestone/}; created if absent
     * @param downloadDir where resolved files are written; created if absent
     * @param options     tuning, or null for the defaults
     * @throws NodestoneException when the arguments are unusable or the cache
     *         cannot be opened
     */
    public static NodestoneClient create(Provider provider, Path cacheDir, Path downloadDir,
                                         Options options) {
        Objects.requireNonNull(provider, "provider");
        return create(Collections.singletonList(provider), cacheDir, downloadDir, options);
    }

    /** Creates a client that serves several providers, with the default {@link Options}. */
    public static NodestoneClient create(List<Provider> providers, Path cacheDir,
                                         Path downloadDir) {
        return create(providers, cacheDir, downloadDir, Options.defaults());
    }

    /**
     * Creates a client that serves several providers.
     *
     * <p>Each provider keeps its own namespace, source list and trust root, so
     * the official Minecraft manifest can be served alongside a self-hosted one
     * without either being able to impersonate the other.
     *
     * @param providers   the providers to serve, in resolution order; at least one
     * @param cacheDir    where the SDK keeps {@code .nodestone/}; created if absent
     * @param downloadDir where resolved files are written; created if absent
     * @param options     tuning, or null for the defaults
     * @throws IllegalArgumentException when the list is empty or holds a null entry
     * @throws UnsupportedOperationException when a legacy option the JSON C ABI
     *         cannot express is set to a non-default value
     * @throws NodestoneException when the arguments are unusable or the cache
     *         cannot be opened
     */
    public static NodestoneClient create(List<Provider> providers, Path cacheDir,
                                         Path downloadDir, Options options) {
        Objects.requireNonNull(providers, "providers");
        Objects.requireNonNull(cacheDir, "cacheDir");
        Objects.requireNonNull(downloadDir, "downloadDir");
        if (providers.isEmpty()) {
            throw new IllegalArgumentException("at least one provider is required");
        }
        Options effective = options == null ? Options.defaults() : options;
        rejectUnsupportedOptions(effective);
        Nodestone.ensureLoaded();

        StringBuilder config = new StringBuilder();
        config.append("{\"cache_dir\":")
                .append(Json.quote(cacheDir.toAbsolutePath().toString()))
                .append(",\"download_dir\":")
                .append(Json.quote(downloadDir.toAbsolutePath().toString()))
                .append(",\"providers\":[");
        for (int i = 0; i < providers.size(); i++) {
            if (i > 0) {
                config.append(',');
            }
            Provider provider = Objects.requireNonNull(providers.get(i), "providers[" + i + "]");
            config.append(provider.toJson());
        }
        config.append("],\"options\":").append(effective.toJson()).append('}');

        long handle = nativeCreate(config.toString());
        NodestoneClient client = new NodestoneClient(handle);
        client.uploadLimits = effective.uploadLimits();
        return client;
    }

    /**
     * Rejects legacy knobs that have no counterpart in the Nodestone 5 options
     * object. A knob left at its default is harmless (and is what
     * {@code toBuilder()} preserves), so it is allowed through.
     */
    private static void rejectUnsupportedOptions(Options options) {
        requireUnset(options.manifestTtlSeconds() != 0, "manifestTtlSeconds");
        requireUnset(options.connectTimeoutSeconds() != 0, "connectTimeoutSeconds");
        requireUnset(options.requestTimeoutSeconds() != 0, "requestTimeoutSeconds");
        requireUnset(options.maxManifestBytes() != 0, "maxManifestBytes");
        requireUnset(options.maxTorrentBytes() != 0, "maxTorrentBytes");
        requireUnset(options.maxSourcesToTry() != 0, "maxSourcesToTry");
        requireUnset(options.metadataVerification() != null, "metadataVerification");
        requireUnset(options.metadataBaseUrl() != null, "metadataBaseUrl");
        requireUnset(options.metadataTimeoutSeconds() != null, "metadataTimeoutSeconds");
        requireUnset(options.versionMetadataIds() != null, "versionMetadataIds");
        requireUnset(options.webSeedStallTimeoutSeconds() != null, "webSeedStallTimeoutSeconds");
        requireUnset(options.webSeedStallRateBytes() != null, "webSeedStallRateBytes");
        requireUnset(options.webSeedDwellSeconds() != null, "webSeedDwellSeconds");
        requireUnset(options.webSeedStallLimit() != null, "webSeedStallLimit");
    }

    private static void requireUnset(boolean isSet, String name) {
        if (isSet) {
            throw new UnsupportedOperationException(
                    "Options." + name + "() is not supported by the Nodestone 5 C ABI (ns5.h)");
        }
    }

    // -- manifest ---------------------------------------------------------

    /**
     * Fetches and verifies {@code latest.json}, replacing the cached state.
     *
     * @return the revision now in effect
     * @throws NodestoneException with {@link ErrorCode#NO_USABLE_SOURCE} when
     *         every source failed
     */
    public long refreshManifest() {
        long h = acquire();
        try {
            return nativeRefreshManifest(h);
        } finally {
            release();
        }
    }

    /** The revision currently cached locally, or -1 when nothing is cached. */
    public long localRevision() {
        long h = acquire();
        try {
            return nativeLocalRevision(h);
        } finally {
            release();
        }
    }

    // -- providers --------------------------------------------------------

    /**
     * Registers one more provider on this client.
     *
     * @param provider the provider to add
     * @throws IllegalArgumentException when {@code provider} is null
     * @throws NodestoneException with {@link ErrorCode#INVALID_ARGUMENT} when a
     *         provider with the same namespace is already registered
     */
    public void addProvider(Provider provider) {
        Objects.requireNonNull(provider, "provider");
        long h = acquire();
        try {
            nativeAddProvider(h, provider.toJson());
        } finally {
            release();
        }
    }

    /** The providers this client serves, in resolution order. */
    public List<Provider> providers() {
        long h = acquire();
        try {
            return decodeProviders(nativeProviderRecords(h));
        } finally {
            release();
        }
    }

    /**
     * The manifest revision cached for one namespace, or -1 when nothing is
     * cached.
     */
    public long providerRevision(String namespaceId) {
        Objects.requireNonNull(namespaceId, "namespaceId");
        long h = acquire();
        try {
            return nativeProviderRevision(h, namespaceId);
        } finally {
            release();
        }
    }

    // -- resolution -------------------------------------------------------

    /** Resolves an official URL to a torrent entry, or to an inline file. */
    public DeliveryResult getTorrentForUrl(String origUrl) {
        Objects.requireNonNull(origUrl, "origUrl");
        long h = acquire();
        try {
            return nativeGetTorrentForUrl(h, origUrl);
        } finally {
            release();
        }
    }

    /**
     * Resolves a 64-hex Target Hash from the current manifest.
     *
     * @param torrenthash the BitTorrent v2 info-hash
     * @param targetPath  where to write the file when the entry turns out to be
     *                    a raw file, or null to let the SDK decide
     */
    public DeliveryResult getTorrent(String torrenthash, String targetPath) {
        Objects.requireNonNull(torrenthash, "torrenthash");
        long h = acquire();
        try {
            return nativeGetTorrent(h, torrenthash, targetPath);
        } finally {
            release();
        }
    }

    /** {@link #getTorrent(String, String)} with the SDK-chosen destination. */
    public DeliveryResult getTorrent(String torrenthash) {
        return getTorrent(torrenthash, null);
    }

    /** Every torrent the manifest publishes, in manifest order. */
    public List<TorrentListing> listTorrents() {
        long h = acquire();
        try {
            return List.of(nativeListTorrents(h));
        } finally {
            release();
        }
    }

    /** Looks up which local file an official URL maps to. */
    public String getFile(String origUrl) {
        return getFile(origUrl, null);
    }

    /** {@link #getFile(String)} with an explicit destination. */
    public String getFile(String origUrl, String targetPath) {
        Objects.requireNonNull(origUrl, "origUrl");
        long h = acquire();
        try {
            return nativeGetFile(h, origUrl, targetPath);
        } finally {
            release();
        }
    }

    /** Batch form of {@link #getFile(String)}. */
    public BatchResult getFiles(List<String> origUrls) {
        Objects.requireNonNull(origUrls, "origUrls");
        long h = acquire();
        try {
            return nativeGetFiles(h, origUrls.toArray(new String[0]));
        } finally {
            release();
        }
    }

    /** {@link #getFiles(List)} taking varargs, for the common literal case. */
    public BatchResult getFiles(String... origUrls) {
        Objects.requireNonNull(origUrls, "origUrls");
        return getFiles(Arrays.asList(origUrls));
    }

    // -- download ---------------------------------------------------------

    /**
     * Downloads a set of resolved files, grouped by torrent internally.
     *
     * @param requests  what to download
     * @param listener  progress sink; returning false cancels the call, or null
     *                  to ignore
     * @throws NodestoneException with {@link ErrorCode#CANCELLED} when the
     *         listener aborted, or the error returned by the core
     */
    public BatchResult downloadFiles(List<FileRequest> requests, ProgressListener listener) {
        Objects.requireNonNull(requests, "requests");
        long h = acquire();
        try {
            int count = requests.size();
            String[] identifiers = new String[count];
            String[] targets = new String[count];
            for (int i = 0; i < count; i++) {
                FileRequest request = Objects.requireNonNull(requests.get(i), "requests[" + i + "]");
                identifiers[i] = request.identifier();
                targets[i] = request.targetPath();
            }
            return nativeDownloadFiles(h, identifiers, targets, listener);
        } finally {
            release();
        }
    }

    /** {@link #downloadFiles(List, ProgressListener)} without progress reporting. */
    public BatchResult downloadFiles(List<FileRequest> requests) {
        return downloadFiles(requests, null);
    }

    /** Resolves and downloads every URL in one call. */
    public BatchResult fetchFiles(List<String> origUrls, ProgressListener listener) {
        Objects.requireNonNull(origUrls, "origUrls");
        long h = acquire();
        try {
            return nativeFetchFiles(h, origUrls.toArray(new String[0]), listener);
        } finally {
            release();
        }
    }

    /** {@link #fetchFiles(List, ProgressListener)} without progress reporting. */
    public BatchResult fetchFiles(List<String> origUrls) {
        return fetchFiles(origUrls, null);
    }

    // -- seeding ----------------------------------------------------------

    /**
     * Seeds a torrent whose payload is already on disk and returns its v2
     * info-hash.
     *
     * @param torrentFile the .torrent to serve, or a bare 64-hex Target Hash
     *                    naming an SDK-cached torrent
     * @param savePath    the payload directory; because the JSON ABI only has
     *                    {@code content_path}, a non-null value without a
     *                    {@code contentPath} is rejected by this binding
     * @param contentPath the payload (file or directory), or null
     * @return the 64-hex v2 info-hash
     * @throws UnsupportedOperationException when {@code savePath} is non-null
     *         and {@code contentPath} is null
     */
    public String seedTorrent(String torrentFile, String savePath, String contentPath) {
        Objects.requireNonNull(torrentFile, "torrentFile");
        if (contentPath == null && savePath != null) {
            throw new UnsupportedOperationException(
                    "seedTorrent(savePath) is not supported by the Nodestone 5 C ABI; "
                            + "pass contentPath instead");
        }
        long h = acquire();
        try {
            return nativeSeedTorrent(h, torrentFile, contentPath);
        } finally {
            release();
        }
    }

    /** {@link #seedTorrent(String, String, String)} with {@code savePath} only. */
    public String seedTorrent(String torrentFile, String savePath) {
        return seedTorrent(torrentFile, savePath, null);
    }

    /** {@link #seedTorrent(String, String, String)} letting the SDK place the payload. */
    public String seedTorrent(String torrentFile) {
        return seedTorrent(torrentFile, null, null);
    }

    /** Reads the live state of a seeded torrent. */
    public SeedStatus seedStatus(String torrenthash) {
        Objects.requireNonNull(torrenthash, "torrenthash");
        long h = acquire();
        try {
            return nativeSeedStatus(h, torrenthash);
        } finally {
            release();
        }
    }

    /** Stops serving a seeded torrent without unloading it. */
    public void pauseSeed(String torrenthash) {
        Objects.requireNonNull(torrenthash, "torrenthash");
        long h = acquire();
        try {
            nativePauseSeed(h, torrenthash);
        } finally {
            release();
        }
    }

    /** Resumes a seed paused by {@link #pauseSeed(String)}. */
    public void resumeSeed(String torrenthash) {
        Objects.requireNonNull(torrenthash, "torrenthash");
        long h = acquire();
        try {
            nativeResumeSeed(h, torrenthash);
        } finally {
            release();
        }
    }

    /**
     * Serves one seeded torrent until it reaches seeding/finished, or fails.
     *
     * @param torrenthash the 64-hex v2 info-hash
     * @throws NodestoneException with {@link ErrorCode#TORRENT_UNAVAILABLE} when
     *         the hash is not known, or {@link ErrorCode#DOWNLOAD_FAILED} when
     *         the torrent enters the error/stalled state
     */
    public SeedStatus serviceSeed(String torrenthash) {
        Objects.requireNonNull(torrenthash, "torrenthash");
        long h = acquire();
        try {
            return nativeServiceSeed(h, torrenthash);
        } finally {
            release();
        }
    }

    /**
     * The old timed service loop.
     *
     * @throws UnsupportedOperationException the Nodestone 5 ABI has no timed
     *         {@code service_seed}; use {@link #serviceSeed(String)}
     */
    public SeedStatus serviceSeed(String torrenthash, int runForMs) {
        throw new UnsupportedOperationException(
                "serviceSeed(torrenthash, runForMs) is not supported by the Nodestone 5 C ABI; "
                        + "use serviceSeed(torrenthash)");
    }

    /** Stops seeding a torrent and removes it from the session. */
    public void stopSeed(String torrenthash) {
        Objects.requireNonNull(torrenthash, "torrenthash");
        long h = acquire();
        try {
            nativeStopSeed(h, torrenthash);
        } finally {
            release();
        }
    }

    /** Seeds every file of one manifest version out of a local payload. */
    public SeedVersionResult seedVersion(String versionJson, String seedDir,
                                         boolean fetchMissingMetadata) {
        Objects.requireNonNull(versionJson, "versionJson");
        long h = acquire();
        try {
            return nativeSeedVersion(h, versionJson, seedDir, fetchMissingMetadata);
        } finally {
            release();
        }
    }

    /** {@link #seedVersion(String, String, boolean)} without metadata fetching. */
    public SeedVersionResult seedVersion(String versionJson, String seedDir) {
        return seedVersion(versionJson, seedDir, false);
    }

    // -- housekeeping -----------------------------------------------------

    /**
     * Prunes cached torrents.
     *
     * @throws UnsupportedOperationException the Nodestone 5 JSON C ABI has no
     *         prune operation
     */
    public void prune() {
        throw new UnsupportedOperationException(
                "prune() is not supported by the Nodestone 5 C ABI (ns5.h)");
    }

    /** Bytes currently occupied by the SDK's state directory. */
    public long cacheSize() {
        long h = acquire();
        try {
            return nativeCacheSize(h);
        } finally {
            release();
        }
    }

    /**
     * A diagnostic snapshot.
     *
     * @throws UnsupportedOperationException the Nodestone 5 JSON C ABI has no
     *         diagnostics operation
     */
    public String diagnostics() {
        throw new UnsupportedOperationException(
                "diagnostics() is not supported by the Nodestone 5 C ABI (ns5.h)");
    }

    /**
     * Stops the session and releases the native handle.
     *
     * <p>The JSON C ABI has no separate shutdown: this is an alias for
     * {@link #close()}.
     */
    public void shutdown() {
        close();
    }

    /**
     * Installs a diagnostic sink, or removes it with null. The listener is
     * retained natively until replaced or until the client is closed.
     */
    public void setLogListener(LogListener listener) {
        long h = acquire();
        try {
            nativeSetLogCallback(h, listener);
        } finally {
            release();
        }
    }

    /**
     * Closes the client.
     *
     * <p>Idempotent. Cancels in-flight operations through the native cancel
     * handles, then calls {@code ns5_client_close} once the last in-flight call
     * has returned. A call already inside native code is interrupted rather than
     * left to run to completion. Do not call this from a progress or log
     * listener: waiting for the current call to unwind there would deadlock.
     */
    @Override
    public void close() {
        long toCancel;
        synchronized (lifecycle) {
            if (closeRequested) {
                return;
            }
            closeRequested = true;
            if (handle == 0) {
                return;
            }
            toCancel = handle;
            // Hold a lease so the handle cannot be destroyed before cancel-all
            // returns, even if every other in-flight call finishes meanwhile.
            inFlight++;
        }
        try {
            nativeCancelAll(toCancel);
        } finally {
            release();
        }
    }

    /** True once {@link #close()} has been called. */
    public boolean isClosed() {
        synchronized (lifecycle) {
            return closeRequested;
        }
    }

    /**
     * Registers a native call and returns the handle it may use.
     *
     * <p>The in-flight count is what makes {@code close()} safe to call from
     * another thread: the handle is never freed while a call is inside it.
     */
    private long acquire() {
        synchronized (lifecycle) {
            if (closeRequested || handle == 0) {
                throw new IllegalStateException("this NodestoneClient has been closed");
            }
            inFlight++;
            return handle;
        }
    }

    /** Unregisters a native call, freeing the handle if {@code close()} was waiting. */
    private void release() {
        long toFree = 0;
        synchronized (lifecycle) {
            inFlight--;
            if (inFlight == 0 && closeRequested && handle != 0) {
                toFree = handle;
                handle = 0;
            }
        }
        if (toFree != 0) {
            nativeDestroy(toFree);
        }
    }

    // -- upload budget and policy ----------------------------------------

    /** Applies an upload budget to the running session. */
    public void setUploadLimits(UploadLimits limits) {
        Objects.requireNonNull(limits, "limits");
        long h = acquire();
        try {
            nativeSetUploadLimits(h, limits.rateLimit(), limits.dailyLimit());
            uploadLimits = limits;
        } finally {
            release();
        }
    }

    /** The upload limits currently in force, as last configured or applied. */
    public UploadLimits uploadLimits() {
        long h = acquire();
        try {
            return uploadLimits;
        } finally {
            release();
        }
    }

    /** Payload bytes uploaded during the current UTC day, across all torrents. */
    public long uploadedToday() {
        long h = acquire();
        try {
            return nativeUploadedToday(h);
        } finally {
            release();
        }
    }

    /**
     * Payload bytes still allowed today, or -1 when no daily limit is set.
     * Returns 0 once the budget is spent.
     */
    public long remainingDailyUpload() {
        long h = acquire();
        try {
            long dailyLimit = uploadLimits.dailyLimit();
            if (dailyLimit == 0) {
                return -1;
            }
            long uploaded = nativeUploadedToday(h);
            return Math.max(0, dailyLimit - uploaded);
        } finally {
            release();
        }
    }

    /** Applies an upload behaviour policy to the running session. */
    public void setUploadPolicy(UploadPolicy policy) {
        Objects.requireNonNull(policy, "policy");
        long h = acquire();
        try {
            nativeSetUploadPolicy(h, policy.seedOnMetered(), policy.uploadWhileDownloading(),
                    policy.detectNetworkCost());
        } finally {
            release();
        }
    }

    /** The upload behaviour policy currently in force. */
    public UploadPolicy uploadPolicy() {
        long h = acquire();
        try {
            return nativeUploadPolicy(h);
        } finally {
            release();
        }
    }

    /** The current network cost classification: {@code unknown}, {@code unmetered} or {@code metered}. */
    public String networkCost() {
        long h = acquire();
        try {
            return nativeNetworkCost(h);
        } finally {
            release();
        }
    }

    /** Sets the network cost classification: {@code unknown}, {@code unmetered} or {@code metered}. */
    public void setNetworkCost(String networkCost) {
        Objects.requireNonNull(networkCost, "networkCost");
        long h = acquire();
        try {
            nativeSetNetworkCost(h, networkCost);
        } finally {
            release();
        }
    }

    // -- options ----------------------------------------------------------

    /**
     * Reconfigures the running client.
     *
     * @throws UnsupportedOperationException the Nodestone 5 JSON C ABI has no
     *         {@code set_options} operation; options must be fixed at
     *         {@link #create}
     */
    public void setOptions(Options options) {
        throw new UnsupportedOperationException(
                "setOptions() is not supported by the Nodestone 5 C ABI (ns5.h); "
                        + "pass the options to create() instead");
    }

    /**
     * The client's effective settings as JSON.
     *
     * @throws UnsupportedOperationException the Nodestone 5 JSON C ABI has no
     *         options-query operation
     */
    public String optionsJson() {
        throw new UnsupportedOperationException(
                "optionsJson() is not supported by the Nodestone 5 C ABI (ns5.h)");
    }

    // -- native -----------------------------------------------------------

    private static native long nativeCreate(String configJson);

    private static native void nativeDestroy(long handle);

    private static native void nativeCancelAll(long handle);

    private static native long nativeRefreshManifest(long handle);

    private static native long nativeLocalRevision(long handle);

    private static native DeliveryResult nativeGetTorrentForUrl(long handle, String origUrl);

    private static native DeliveryResult nativeGetTorrent(long handle, String torrenthash,
                                                          String targetPath);

    private static native TorrentListing[] nativeListTorrents(long handle);

    private static native String nativeGetFile(long handle, String origUrl, String targetPath);

    private static native BatchResult nativeGetFiles(long handle, String[] origUrls);

    private static native BatchResult nativeDownloadFiles(long handle, String[] identifiers,
                                                          String[] targetPaths,
                                                          ProgressListener listener);

    private static native BatchResult nativeFetchFiles(long handle, String[] origUrls,
                                                       ProgressListener listener);

    private static native String nativeSeedTorrent(long handle, String torrentFile,
                                                   String contentPath);

    private static native SeedStatus nativeSeedStatus(long handle, String torrenthash);

    private static native void nativePauseSeed(long handle, String torrenthash);

    private static native void nativeResumeSeed(long handle, String torrenthash);

    private static native SeedStatus nativeServiceSeed(long handle, String torrenthash);

    private static native void nativeStopSeed(long handle, String torrenthash);

    private static native SeedVersionResult nativeSeedVersion(long handle, String versionJson,
                                                              String seedDir,
                                                              boolean fetchMissingMetadata);

    private static native long nativeCacheSize(long handle);

    private static native void nativeSetLogCallback(long handle, LogListener listener);

    private static native void nativeAddProvider(long handle, String providerJson);

    /*
     * One record per provider, flattened: {namespaceId, legacy flag ("1"/"0"),
     * urlCount, urls..., keys...}.
     */
    private static native String[][] nativeProviderRecords(long handle);

    private static native long nativeProviderRevision(long handle, String namespaceId);

    private static native void nativeSetUploadLimits(long handle, long rateLimit,
                                                     long dailyLimit);

    private static native long nativeUploadedToday(long handle);

    private static native void nativeSetUploadPolicy(long handle, boolean seedOnMetered,
                                                     boolean uploadWhileDownloading,
                                                     boolean detectNetworkCost);

    private static native UploadPolicy nativeUploadPolicy(long handle);

    private static native String nativeNetworkCost(long handle);

    private static native void nativeSetNetworkCost(long handle, String networkCost);

    // -- private helpers --------------------------------------------------

    /** Rebuilds {@link Provider} objects from {@link #nativeProviderRecords(long)}. */
    private static List<Provider> decodeProviders(String[][] records) {
        List<Provider> providers = new ArrayList<>(records.length);
        for (String[] record : records) {
            String namespaceId = record[0];
            boolean legacy = "1".equals(record[1]);
            int urlCount = Integer.parseInt(record[2]);
            List<String> urls = Arrays.asList(record).subList(3, 3 + urlCount);
            List<String> keys = Arrays.asList(record).subList(3 + urlCount, record.length);
            providers.add(new Provider(namespaceId, urls, keys, legacy));
        }
        return Collections.unmodifiableList(providers);
    }
}
