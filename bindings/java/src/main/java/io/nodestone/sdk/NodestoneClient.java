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
 * The SDK handle: one client per cache directory.
 *
 * <p>The C++ client is thread-safe but serialises its batch calls, so a launcher
 * should use one {@code NodestoneClient} from one worker thread. Concurrent
 * {@code downloadFiles()} calls on the same instance will queue, not fail —
 * but the one that queues will not see progress until the first one returns.
 *
 * <p><b>Lifetime.</b> {@code create()} starts a libtorrent session with a
 * background thread. {@link #close()} stops it. Closing is idempotent, and it is
 * safe to close while another thread is inside a native call: the native handle
 * is only destroyed once the last in-flight call has returned, so a progress or
 * log callback that was already running cannot touch freed memory. Calls made
 * after {@code close()} throw {@link IllegalStateException} rather than
 * crashing.
 */
public final class NodestoneClient implements AutoCloseable {

    // -- lifecycle --------------------------------------------------------

    /** Guards {@link #handle}, {@link #inFlight} and {@link #closeRequested}. */
    private final Object lifecycle = new Object();

    /** The native {@code NodestoneClient*}, or 0 once destroyed. */
    private long handle;

    /** Number of native calls currently executing for this client. */
    private int inFlight;

    /** Set by {@link #close()}; the handle is freed after the last call returns. */
    private boolean closeRequested;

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
        // One provider is the multi-provider call with one entry: there is then
        // a single path that marshals a Provider, so the two cannot drift apart.
        return create(Collections.singletonList(provider), cacheDir, downloadDir, options);
    }

    /** Creates a client that serves several providers, with the default {@link Options}.
     *
     * @param providers   the providers to serve, in resolution order; at least one,
     *                    with distinct namespaces
     * @param cacheDir    where the SDK keeps {@code .nodestone/}; created if absent
     * @param downloadDir where resolved files are written; created if absent
     * @throws NodestoneException when the arguments are unusable or the cache
     *         cannot be opened
     */
    public static NodestoneClient create(List<Provider> providers, Path cacheDir,
                                         Path downloadDir) {
        return create(providers, cacheDir, downloadDir, Options.defaults());
    }

    /**
     * Creates a client that serves several providers.
     *
     * <p>A URL published by an earlier provider is resolved against it, and only
     * when no provider knows the URL does the lookup fail. Each provider keeps its
     * own namespace, source list and trust root, so the official Minecraft
     * manifest can be served alongside a self-hosted one without either being able
     * to impersonate the other.
     *
     * @param providers   the providers to serve, in resolution order; at least one,
     *                    with distinct namespaces
     * @param cacheDir    where the SDK keeps {@code .nodestone/}; created if absent
     * @param downloadDir where resolved files are written; created if absent
     * @param options     tuning, or null for the defaults
     * @throws IllegalArgumentException when the list is empty or holds a null entry
     * @throws NodestoneException when the arguments are unusable — including two
     *         providers sharing a namespace — or the cache cannot be opened
     */
    public static NodestoneClient create(List<Provider> providers, Path cacheDir,
                                         Path downloadDir, Options options) {
        Objects.requireNonNull(providers, "providers");
        Objects.requireNonNull(cacheDir, "cacheDir");
        Objects.requireNonNull(downloadDir, "downloadDir");
        if (providers.isEmpty()) {
            throw new IllegalArgumentException("at least one provider is required");
        }
        Nodestone.ensureLoaded();

        int count = providers.size();
        String[] namespaces = new String[count];
        String[][] urls = new String[count][];
        String[][] keys = new String[count][];
        boolean[] legacy = new boolean[count];
        for (int i = 0; i < count; ++i) {
            Provider provider = Objects.requireNonNull(providers.get(i), "providers[" + i + "]");
            namespaces[i] = provider.namespaceId();
            urls[i] = provider.urls().toArray(new String[0]);
            keys[i] = provider.minisignKeys().toArray(new String[0]);
            legacy[i] = provider.allowLegacySignatures();
        }

        Options effective = options == null ? Options.defaults() : options;
        UploadLimits limits = effective.uploadLimits();
        String[] trackers = effective.extraTrackers().toArray(new String[0]);

        long handle = nativeCreateMulti(namespaces, urls, keys, legacy,
                // Absolute, because the SDK turns this into `.nodestone/` and a
                // relative path would then depend on the process working directory.
                cacheDir.toAbsolutePath().toString(),
                downloadDir.toAbsolutePath().toString(),
                effective.manifestTtlSeconds(),
                effective.connectTimeoutSeconds(),
                effective.requestTimeoutSeconds(),
                effective.maxManifestBytes(),
                effective.maxTorrentBytes(),
                effective.maxSourcesToTry(),
                effective.sessionStatePath(),
                effective.listenPortStart(),
                effective.listenPortEnd(),
                trackers,
                effective.enableDht().wireValue(),
                effective.enableLsd().wireValue(),
                effective.maxWebSeedConnections(),
                effective.sourceFilter().wireValue(),
                effective.failFast().wireValue(),
                effective.userAgent(),
                effective.clientId(),
                limits.rateLimit(),
                limits.dailyLimit(),
                Options.verificationWireValue(effective.metadataVerification()),
                effective.metadataBaseUrl(),
                Options.wireValue(effective.metadataTimeoutSeconds()),
                effective.versionMetadataIds(),
                Options.wireValue(effective.webSeedStallTimeoutSeconds()),
                Options.wireValue(effective.webSeedStallRateBytes()),
                Options.wireValue(effective.webSeedDwellSeconds()),
                Options.wireValue(effective.webSeedStallLimit()),
                Options.wireValue(effective.stallTimeoutSeconds()),
                Options.wireValue(effective.maxParallelTorrents()));
        return new NodestoneClient(handle);
    }

    // -- manifest ---------------------------------------------------------

    /**
     * Fetches and verifies {@code latest.json}, replacing the cached state.
     *
     * <p>Applies all four protocol checks (signature, filetype, namespace and
     * the anti-rollback revision comparison) against every configured source
     * until one passes; a source failing any check is abandoned for the next.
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
     * <p>The new provider is usable at once for whatever it already has cached; its
     * manifest is fetched by the next {@link #refreshManifest()}.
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
            nativeAddProvider(h, provider.namespaceId(), provider.urls().toArray(new String[0]),
                    provider.minisignKeys().toArray(new String[0]),
                    provider.allowLegacySignatures());
        } finally {
            release();
        }
    }

    /**
     * The providers this client serves, in resolution order.
     *
     * <p>A snapshot, rebuilt from the native provider table on every call, so it
     * does not change when {@link #addProvider(Provider)} runs later.
     */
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
     * cached. Does not throw.
     *
     * @param namespaceId the namespace to look up, e.g. {@code "minecraft"}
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

    /**
     * Resolves an official URL to a torrent entry, or to an inline file.
     *
     * <p>This does not download anything. It is the call to use when a launcher
     * only wants the torrent, for example to pre-fetch a whole game version.
     *
     * @param origUrl an official URL, never a mirror URL
     * @throws NodestoneException with {@link ErrorCode#NOT_FOUND} when the URL is
     *         not in the manifest
     */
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

    /**
     * Every torrent the manifest publishes, in the order it lists them.
     *
     * <p>Derived from the signature-verified manifest, refreshing and verifying
     * it first when the cache has none, so the list is exactly what
     * {@link #getTorrent(String)} could resolve right now. The entries are
     * listings rather than {@link TorrentMeta}s: nothing is expanded, which
     * keeps the call cheap and leaves {@link TorrentListing#totalSize()} at
     * {@code -1} until a torrent is fetched.
     *
     * @return an immutable list, empty when the manifest publishes no torrents
     * @throws NodestoneException when the manifest cannot be fetched or fails
     *         verification
     */
    public List<TorrentListing> listTorrents() {
        long h = acquire();
        try {
            return List.of(nativeListTorrents(h));
        } finally {
            release();
        }
    }

    /**
     * Looks up which local file an official URL maps to.
     *
     * <p>The file is not necessarily downloaded yet — this is the cheap call a
     * launcher makes for every asset-index entry to decide whether the file
     * already exists.
     *
     * @throws NodestoneException with {@link ErrorCode#NOT_FOUND} when the URL is
     *         not in the manifest; the exception carries {@code origUrl},
     *         {@code nsfid} and {@code localRevision}. The protocol forbids
     *         falling back to plain HTTP here, so the launcher decides.
     */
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

    /**
     * Batch form of {@link #getFile(String)}.
     *
     * <p>URLs that are not in the manifest land in {@link BatchResult#failures()};
     * the call itself only throws for SDK-level problems.
     */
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
     * <p>Both the {@code .json} prerequisites and the asset payloads can be
     * passed in one call; the SDK orders them. Pieces come from the torrent's
     * HTTP web seeds (the origin plus any mirrors declared in the torrent) and,
     * when available, from BitTorrent peers.
     *
     * @param requests  what to download
     * @param listener  progress sink; returning false aborts, or null to ignore
     * @throws NodestoneException with {@link ErrorCode#CANCELLED} when the
     *         listener aborted, or {@link ErrorCode#DOWNLOAD_FAILED} when
     *         {@code failFast} is on and any file failed
     */
    public BatchResult downloadFiles(List<FileRequest> requests, ProgressListener listener) {
        Objects.requireNonNull(requests, "requests");
        long h = acquire();
        try {
            // Split into parallel arrays: the native side then needs no object
            // access at all, only two string arrays.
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

    /**
     * Resolves and downloads every URL in one call — the "download the whole
     * game" path. Use the two-step form when the launcher wants per-section
     * progress.
     */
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
     * <p>This is the mirror image of {@link #downloadFiles}: the client keeps a
     * torrent loaded so other nodes can pull pieces from it. Adding a torrent is
     * cheap — libtorrent re-checks the payload on its own thread — so the
     * interesting state is in {@link #seedStatus(String)}, not here.
     *
     * <p>The payload is verified against the .torrent, never trusted: a file
     * that does not match simply never reaches a complete state.
     *
     * @param torrentFile the .torrent to serve. As a convenience a bare 64-hex
     *                    Target Hash is also accepted, in which case the SDK's
     *                    own cached copy is used
     * @param savePath    the directory the payload paths are relative to, or
     *                    null to let the SDK use the download directory
     * @param contentPath the payload itself — the file for a single-file
     *                    torrent, the root directory for a multi-file one — or
     *                    null. When given it overrides {@code savePath}
     * @return the 64-hex v2 info-hash of the torrent now being seeded
     * @throws NodestoneException with {@link ErrorCode#INVALID_ARGUMENT} for an
     *         empty path, {@link ErrorCode#STORAGE_FAILURE} when the .torrent
     *         cannot be read, {@link ErrorCode#TORRENT_INVALID} when it does not
     *         parse or has no BitTorrent v2 info-hash, and
     *         {@link ErrorCode#INVALID_ARGUMENT} when the payload path is
     *         unusable
     */
    public String seedTorrent(String torrentFile, String savePath, String contentPath) {
        Objects.requireNonNull(torrentFile, "torrentFile");
        long h = acquire();
        try {
            return nativeSeedTorrent(h, torrentFile, savePath, contentPath);
        } finally {
            release();
        }
    }

    /** {@link #seedTorrent(String, String, String)} with {@code savePath} only. */
    public String seedTorrent(String torrentFile, String savePath) {
        return seedTorrent(torrentFile, savePath, null);
    }

    /**
     * {@link #seedTorrent(String, String, String)} letting the SDK place the
     * payload itself — the form to use when the files sit where
     * {@link #downloadFiles} wrote them.
     */
    public String seedTorrent(String torrentFile) {
        return seedTorrent(torrentFile, null, null);
    }

    /**
     * Reads the live state of a seeded torrent.
     *
     * <p>Cheap and non-blocking: it samples libtorrent's status, it does not
     * advance the torrent. A daemon calls this on a timer and
     * {@link #serviceSeed(String, int)} when it has to move bytes itself.
     *
     * @throws NodestoneException with {@link ErrorCode#TORRENT_UNAVAILABLE} when
     *         the hash is not one this client is seeding
     */
    public SeedStatus seedStatus(String torrenthash) {
        Objects.requireNonNull(torrenthash, "torrenthash");
        long h = acquire();
        try {
            return nativeSeedStatus(h, torrenthash);
        } finally {
            release();
        }
    }

    /**
     * Stops serving a seeded torrent without unloading it.
     *
     * <p>Peers the client is connected to are dropped; reopening is
     * {@link #resumeSeed(String)} and is immediate, because the torrent and its
     * resume data stay in the session.
     */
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
     * Advances one seeded torrent for at most {@code runForMs} milliseconds and
     * returns its status.
     *
     * <p>Only useful in a process that does not otherwise give the session CPU
     * time — a dedicated seeder daemon loops on this so every torrent makes
     * progress without any single call blocking indefinitely. A launcher with a
     * live session already running does not need it.
     *
     * @param runForMs how long to spend serving; clamped by the SDK to
     *                 {@code [0, 60000]}
     * @throws NodestoneException with {@link ErrorCode#TORRENT_UNAVAILABLE} when
     *         the hash is not one this client is seeding
     */
    public SeedStatus serviceSeed(String torrenthash, int runForMs) {
        Objects.requireNonNull(torrenthash, "torrenthash");
        long h = acquire();
        try {
            return nativeServiceSeed(h, torrenthash, runForMs);
        } finally {
            release();
        }
    }

    /** {@link #serviceSeed(String, int)} with the SDK's one-second default. */
    public SeedStatus serviceSeed(String torrenthash) {
        return serviceSeed(torrenthash, 1000);
    }

    /**
     * Stops seeding a torrent and removes it from the session.
     *
     * <p>The payload on disk is kept: this is about stopping the upload, not
     * about reclaiming space. Use {@link #prune()} for the latter.
     */
    public void stopSeed(String torrenthash) {
        Objects.requireNonNull(torrenthash, "torrenthash");
        long h = acquire();
        try {
            nativeStopSeed(h, torrenthash);
        } finally {
            release();
        }
    }

    /**
     * Seeds every file of one manifest version out of a local payload.
     *
     * <p>The version's torrents are added to the session and served from
     * {@code seedDir}, so a launcher that already has the game files can share
     * them without downloading anything. Coverage is reported rather than
     * insisted on: a version whose payload is half downloaded still seeds the
     * half it has, and the rest shows up in
     * {@link SeedVersionResult#filesMissing()}.
     *
     * @param versionJson          path to the version's JSON as the manifest
     *                             published it
     * @param seedDir              directory holding the version's files, or null
     *                             to use the directory of {@code versionJson}
     * @param fetchMissingMetadata when true the SDK fetches metadata for files it
     *                             cannot classify instead of reporting them as
     *                             unknown
     * @return what became seedable, plus a capped sample of what did not
     * @throws IllegalArgumentException when {@code versionJson} is null
     * @throws NodestoneException when the version cannot be read or no torrent
     *         could be added at all
     */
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
     * Deletes cached torrents the current manifest no longer references.
     *
     * <p>The SDK already does this after every manifest refresh; this exposes it
     * for a "reclaim disk space" button.
     */
    public void prune() {
        long h = acquire();
        try {
            nativePrune(h);
        } finally {
            release();
        }
    }

    /** Bytes currently occupied by the SDK's state directory, or -1 if unknown. */
    public long cacheSize() {
        long h = acquire();
        try {
            return nativeCacheSize(h);
        } finally {
            release();
        }
    }

    /** A diagnostic snapshot suitable for a bug report. */
    public String diagnostics() {
        long h = acquire();
        try {
            return nativeDiagnostics(h);
        } finally {
            release();
        }
    }

    /**
     * Stops the libtorrent session and flushes resume data.
     *
     * <p>The handle stays valid — call {@link #close()} afterwards to release it,
     * or earlier: closing a shut-down client is the normal path, because
     * {@code close()} shuts down first.
     */
    public void shutdown() {
        long h = acquire();
        try {
            nativeShutdown(h);
        } finally {
            release();
        }
    }

    /**
     * Installs a diagnostic sink, or removes it with null.
     *
     * <p>The listener is retained natively until replaced or until the client is
     * closed, so it is safe for it to capture the launcher's logger.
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
     * Shuts the session down and releases the native handle.
     *
     * <p>Idempotent. Cancels in-flight work by asking the native client to shut
     * down, then frees the native handle once the last native call returns. A
     * call already inside native code is interrupted rather than left to run to
     * completion. Do not call this from a progress or log listener: waiting for
     * the current call to unwind there would deadlock.
     */
    @Override
    public void close() {
        long toShutDown;
        synchronized (lifecycle) {
            if (closeRequested) {
                return;
            }
            closeRequested = true;
            if (handle == 0) {
                return;
            }
            // Hold a lease so the handle cannot be destroyed before shutdown
            // returns, even if every other in-flight call finishes meanwhile.
            toShutDown = handle;
            inFlight++;
        }
        try {
            nativeShutdown(toShutDown);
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
        synchronized (lifecycle) {
            inFlight--;
            if (inFlight == 0 && closeRequested && handle != 0) {
                long toFree = handle;
                handle = 0;
                nativeDestroy(toFree);
            }
        }
    }

    // -- upload budget ----------------------------------------------------

    /**
     * Applies an upload budget to the running session.
     *
     * <p>The rate cap takes effect immediately. The daily cap is checked against
     * the persisted counter for the current UTC day, so lowering it mid-day can
     * stop uploading at once and raising it resumes without a restart. Seeded
     * torrents are never removed; they simply stop uploading.
     *
     * @param limits the budget to put into force
     * @throws IllegalArgumentException when {@code limits} is null
     * @throws NodestoneException with {@link ErrorCode#INVALID_ARGUMENT} when the
     *         limits are negative
     */
    public void setUploadLimits(UploadLimits limits) {
        Objects.requireNonNull(limits, "limits");
        long h = acquire();
        try {
            nativeSetUploadLimits(h, limits.rateLimit(), limits.dailyLimit());
        } finally {
            release();
        }
    }

    /** The upload limits currently in force.
     *
     * @throws NodestoneException when the client is gone or the SDK cannot answer
     */
    public UploadLimits uploadLimits() {
        long h = acquire();
        try {
            long[] raw = nativeUploadLimits(h);
            return UploadLimits.of(raw[0], raw[1]);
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
     * Payload bytes still allowed today, or -1 when no daily limit is set. Returns
     * 0 once the budget is spent.
     */
    public long remainingDailyUpload() {
        long h = acquire();
        try {
            return nativeRemainingDailyUpload(h);
        } finally {
            release();
        }
    }

    // -- options ----------------------------------------------------------

    /**
     * Reconfigures the running client from an {@link Options}.
     *
     * <p>Only what this {@code Options} actually carries is applied: a knob left
     * at 0 or null keeps the value the client already has, which is how the C
     * ABI's partial update is defined. Passing the same options twice is
     * therefore harmless.
     *
     * <p>Four settings are fixed once the session exists and are never sent: the
     * session-state path, the two listen ports and the extra trackers. They are
     * properties of the libtorrent session that is already running.
     *
     * @param options the settings to apply; null changes nothing
     * @throws NodestoneException with {@link ErrorCode#INVALID_ARGUMENT} when a
     *         value is out of range or the client has no running session
     */
    public void setOptions(Options options) {
        if (options == null) {
            return;
        }
        UploadLimits limits = options.uploadLimits();
        long h = acquire();
        try {
            nativeSetOptions(h,
                    options.manifestTtlSeconds(),
                    options.connectTimeoutSeconds(),
                    options.requestTimeoutSeconds(),
                    options.maxManifestBytes(),
                    options.maxTorrentBytes(),
                    options.maxSourcesToTry(),
                    options.enableDht().wireValue(),
                    options.enableLsd().wireValue(),
                    options.maxWebSeedConnections(),
                    options.sourceFilter().wireValue(),
                    options.failFast().wireValue(),
                    options.userAgent(),
                    options.clientId(),
                    limits.rateLimit(),
                    limits.dailyLimit(),
                    Options.verificationWireValue(options.metadataVerification()),
                    options.metadataBaseUrl(),
                    Options.wireValue(options.metadataTimeoutSeconds()),
                    options.versionMetadataIds(),
                    Options.wireValue(options.webSeedStallTimeoutSeconds()),
                    Options.wireValue(options.webSeedStallRateBytes()),
                    Options.wireValue(options.webSeedDwellSeconds()),
                    Options.wireValue(options.webSeedStallLimit()),
                    Options.wireValue(options.stallTimeoutSeconds()),
                    Options.wireValue(options.maxParallelTorrents()));
        } finally {
            release();
        }
    }

    /**
     * The client's settings as JSON, as the SDK itself sees them.
     *
     * <p>This is the effective configuration, not the one that was requested, so
     * it is the right thing to attach to a bug report: defaults are resolved and
     * an update through {@link #setOptions(Options)} shows up here immediately.
     */
    public String optionsJson() {
        long h = acquire();
        try {
            return nativeOptionsJson(h);
        } finally {
            release();
        }
    }

    // -- native -----------------------------------------------------------

    /*
     * Every parameter is passed as a primitive or a string array so the JNI side
     * needs no reflective field access; the object graphs are rebuilt on the
     * Java side of the boundary instead.
     */
    /*
     * Providers are passed as parallel arrays — namespace ids, then one String[]
     * per provider for its URLs and for its keys, then the legacy-signature flags.
     * That keeps the JNI side free of reflective field access, at the cost of the
     * arrays having to stay index-aligned; the Java factories above build them in
     * one loop so they cannot disagree.
     */
    private static native long nativeCreateMulti(String[] namespaceIds, String[][] urls,
                                                 String[][] minisignKeys,
                                                 boolean[] allowLegacySignatures,
                                                 String cacheDir, String downloadDir,
                                                 int manifestTtlSeconds,
                                                 int connectTimeoutSeconds,
                                                 int requestTimeoutSeconds,
                                                 long maxManifestBytes,
                                                 long maxTorrentBytes, int maxSourcesToTry,
                                                 String sessionStatePath, int listenPortStart,
                                                 int listenPortEnd, String[] extraTrackers,
                                                 int enableDht, int enableLsd,
                                                 int maxWebSeedConnections, int sourceFilter,
                                                 int failFast,
                                                 String userAgent, String clientId,
                                                 long uploadRateLimit, long uploadDailyLimit,
                                                 int metadataVerification, String metadataBaseUrl,
                                                 int metadataTimeoutSeconds,
                                                 String[] versionMetadataIds,
                                                 int webSeedStallTimeoutSeconds,
                                                 int webSeedStallRateBytes,
                                                 int webSeedDwellSeconds, int webSeedStallLimit,
                                                 int stallTimeoutSeconds,
                                                 int maxParallelTorrents);

    private static native void nativeDestroy(long handle);

    private static native void nativeSetOptions(long handle,
                                                int manifestTtlSeconds,
                                                int connectTimeoutSeconds,
                                                int requestTimeoutSeconds,
                                                long maxManifestBytes, long maxTorrentBytes,
                                                int maxSourcesToTry, int enableDht, int enableLsd,
                                                int maxWebSeedConnections, int sourceFilter,
                                                int failFast, String userAgent, String clientId,
                                                long uploadRateLimit, long uploadDailyLimit,
                                                int metadataVerification, String metadataBaseUrl,
                                                int metadataTimeoutSeconds,
                                                String[] versionMetadataIds,
                                                int webSeedStallTimeoutSeconds,
                                                int webSeedStallRateBytes,
                                                int webSeedDwellSeconds, int webSeedStallLimit,
                                                int stallTimeoutSeconds,
                                                int maxParallelTorrents);

    private static native String nativeOptionsJson(long handle);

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
                                                   String savePath, String contentPath);

    private static native SeedStatus nativeSeedStatus(long handle, String torrenthash);

    private static native void nativePauseSeed(long handle, String torrenthash);

    private static native void nativeResumeSeed(long handle, String torrenthash);

    private static native SeedStatus nativeServiceSeed(long handle, String torrenthash,
                                                       int runForMs);

    private static native void nativeStopSeed(long handle, String torrenthash);

    private static native SeedVersionResult nativeSeedVersion(long handle, String versionJson,
                                                              String seedDir,
                                                              boolean fetchMissingMetadata);

    private static native void nativePrune(long handle);

    private static native long nativeCacheSize(long handle);

    private static native String nativeDiagnostics(long handle);

    private static native void nativeShutdown(long handle);

    private static native void nativeSetLogCallback(long handle, LogListener listener);

    private static native void nativeAddProvider(long handle, String namespaceId,
                                                 String[] urls, String[] minisignKeys,
                                                 boolean allowLegacySignatures);

    /*
     * One record per provider, flattened: {namespaceId, legacy flag ("1"/"0"),
     * urlCount, urls..., keys...}. The counts are what make the flat form
     * unambiguous, and decodeProviders() below is the only reader.
     */
    private static native String[][] nativeProviderRecords(long handle);

    private static native long nativeProviderRevision(long handle, String namespaceId);

    private static native void nativeSetUploadLimits(long handle, long rateLimit,
                                                     long dailyLimit);

    /** Returns {rateLimit, dailyLimit}. */
    private static native long[] nativeUploadLimits(long handle);

    private static native long nativeUploadedToday(long handle);

    private static native long nativeRemainingDailyUpload(long handle);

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
