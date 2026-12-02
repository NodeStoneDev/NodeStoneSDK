/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk;

import java.nio.file.Path;
import java.util.Arrays;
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
        Objects.requireNonNull(cacheDir, "cacheDir");
        Objects.requireNonNull(downloadDir, "downloadDir");
        Nodestone.ensureLoaded();

        Options effective = options == null ? Options.defaults() : options;
        String[] urls = provider.urls().toArray(new String[0]);
        String[] keys = provider.minisignKeys().toArray(new String[0]);
        String[] trackers = effective.extraTrackers().toArray(new String[0]);

        long handle = nativeCreate(
                provider.namespaceId(), urls, keys,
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
                effective.clientId());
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

    /** {@link #seedTorrent(String, String, String)} with {@code contentPath} only. */
    public String seedTorrent(String torrentFile, String contentPath) {
        return seedTorrent(torrentFile, null, contentPath);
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
     * <p>Idempotent. If a native call is still running on another thread the
     * handle is freed when that call returns, so the caller never has to
     * synchronise with a download it wants to abandon — although the download
     * itself will still run to completion unless its progress listener returns
     * false.
     */
    @Override
    public void close() {
        synchronized (lifecycle) {
            if (closeRequested) {
                return;
            }
            closeRequested = true;
            if (inFlight == 0) {
                long toFree = handle;
                handle = 0;
                if (toFree != 0) {
                    // Outside the lock would be nicer, but the pointer must not
                    // be published again; destruction is quick (shutdown + free).
                    nativeDestroy(toFree);
                }
            }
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

    // -- native -----------------------------------------------------------

    /*
     * Every parameter is passed as a primitive or a string array so the JNI side
     * needs no reflective field access; the object graphs are rebuilt on the
     * Java side of the boundary instead.
     */

    private static native long nativeCreate(String namespaceId, String[] urls, String[] minisignKeys,
                                            String cacheDir, String downloadDir,
                                            int manifestTtlSeconds, int connectTimeoutSeconds,
                                            int requestTimeoutSeconds, long maxManifestBytes,
                                            long maxTorrentBytes, int maxSourcesToTry,
                                            String sessionStatePath, int listenPortStart,
                                            int listenPortEnd, String[] extraTrackers,
                                            int enableDht, int enableLsd,
                                            int maxWebSeedConnections, int sourceFilter,
                                            int failFast,
                                            String userAgent, String clientId);

    private static native void nativeDestroy(long handle);

    private static native long nativeRefreshManifest(long handle);

    private static native long nativeLocalRevision(long handle);

    private static native DeliveryResult nativeGetTorrentForUrl(long handle, String origUrl);

    private static native DeliveryResult nativeGetTorrent(long handle, String torrenthash,
                                                          String targetPath);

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

    private static native void nativePrune(long handle);

    private static native long nativeCacheSize(long handle);

    private static native String nativeDiagnostics(long handle);

    private static native void nativeShutdown(long handle);

    private static native void nativeSetLogCallback(long handle, LogListener listener);
}
