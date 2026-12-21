/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk;

/**
 * Static entry points: version strings and the default endpoints available
 * through the Nodestone JSON C ABI.
 *
 * <p>Also owns loading of the {@code nodestone_jni} native library, so that
 * every other class can rely on it being loaded first.
 *
 * <p>Loading order is: the {@code nodestone.jni.path} system property (an
 * absolute path to the native library), then {@code java.library.path} via
 * {@link System#loadLibrary(String)}, then a few well-known locations relative
 * to the jar. An explicit property is tried first because launchers commonly
 * ship the DLL next to their own executable rather than on
 * {@code java.library.path}.
 */
public final class Nodestone {

    /** The name passed to {@link System#loadLibrary(String)}. */
    private static final String LIBRARY_NAME = "nodestone_jni";

    /** Property pointing at the native library, when it is not discoverable. */
    private static final String PATH_PROPERTY = "nodestone.jni.path";

    private static volatile boolean loaded;
    private static volatile Throwable loadFailure;

    static {
        // Fail lazily: a class-load failure here would be reported as
        // NoClassDefFoundError with no explanation, so the real cause is kept
        // and rethrown by ensureLoaded().
        try {
            ensureLoaded();
        } catch (Throwable ignored) {
            // Recorded; the first real use will surface it.
        }
    }

    private Nodestone() {
    }

    /**
     * Loads the native library once, rethrowing the first failure forever after.
     *
     * @throws UnsatisfiedLinkError when the library cannot be found or loaded
     */
    public static void ensureLoaded() {
        if (loaded) {
            return;
        }
        synchronized (Nodestone.class) {
            if (loaded) {
                return;
            }
            if (loadFailure != null) {
                throw new UnsatisfiedLinkError(
                        "the Nodestone native library previously failed to load: " + loadFailure);
            }
            try {
                loadNativeLibrary();
                loaded = true;
            } catch (Throwable error) {
                loadFailure = error;
                if (error instanceof UnsatisfiedLinkError) {
                    throw (UnsatisfiedLinkError) error;
                }
                UnsatisfiedLinkError wrapped = new UnsatisfiedLinkError(
                        "could not load " + System.mapLibraryName(LIBRARY_NAME) + ": " + error);
                wrapped.initCause(error);
                throw wrapped;
            }
        }
    }

    private static void loadNativeLibrary() {
        String explicit = System.getProperty(PATH_PROPERTY);
        if (explicit != null && !explicit.isEmpty()) {
            // An absolute path is the only form load() accepts reliably, and a
            // relative one is ambiguous once the working directory changes.
            System.load(explicit);
            return;
        }
        try {
            System.loadLibrary(LIBRARY_NAME);
        } catch (UnsatisfiedLinkError primary) {
            String fallback = locateBesideJar();
            if (fallback == null) {
                UnsatisfiedLinkError error = new UnsatisfiedLinkError(
                        "could not find " + System.mapLibraryName(LIBRARY_NAME)
                                + " on java.library.path (" + System.getProperty("java.library.path")
                                + "); set -D" + PATH_PROPERTY + "=/absolute/path/to/"
                                + System.mapLibraryName(LIBRARY_NAME));
                error.initCause(primary);
                throw error;
            }
            System.load(fallback);
        }
    }

    /**
     * Looks for the library next to the jar this class was loaded from.
     *
     * <p>Returns null rather than throwing so the caller can produce one
     * message that mentions every location that was tried.
     */
    private static String locateBesideJar() {
        try {
            java.security.CodeSource source = Nodestone.class.getProtectionDomain().getCodeSource();
            if (source == null || source.getLocation() == null) {
                return null;
            }
            java.io.File location = new java.io.File(source.getLocation().toURI());
            java.io.File directory = location.isDirectory() ? location : location.getParentFile();
            if (directory == null) {
                return null;
            }
            java.io.File candidate = new java.io.File(directory, System.mapLibraryName(LIBRARY_NAME));
            return candidate.isFile() ? candidate.getAbsolutePath() : null;
        } catch (Exception | LinkageError ignored) {
            return null;
        }
    }

    /**
     * The SDK version this native library was built as, as reported by
     * {@code nodestone_version()} (e.g. {@code "0.5.0-pre.6"}).
     *
     * <p>Goes through {@link #ensureLoaded()} first: a native method called
     * before the library loaded raises a bare {@code UnsatisfiedLinkError}
     * naming only the method, which hides the real cause (a missing DLL, a
     * missing dependency, a bad {@code java.library.path}). Failing here
     * instead keeps that explanation visible.
     */
    public static String sdkVersion() {
        ensureLoaded();
        return nativeSdkVersion();
    }

    private static native String nativeSdkVersion();

    /**
     * The C ABI version this binding was compiled against and that the loaded
     * native library reports. The two must match for the JNI bridge to be
     * safe to use; this accessor exposes the negotiated value so callers (and
     * tests) can assert it without a client.
     */
    public static int abiVersion() {
        ensureLoaded();
        return nativeAbiVersion();
    }

    private static native int nativeAbiVersion();

    /**
     * The NCP revision this SDK implements.
     */
    public static String ncpVersion() {
        ensureLoaded();
        return nativeNcpVersion();
    }

    private static native String nativeNcpVersion();

    /** The libtorrent version the SDK was built against. */
    public static String libtorrentVersion() {
        ensureLoaded();
        return nativeLibtorrentVersion();
    }

    private static native String nativeLibtorrentVersion();

    /**
     * Computes the NSFID for an origin URL.
     *
     * <p>Exposed so a launcher can pre-compute keys for its own bookkeeping; it
     * does not need a client, because it is pure string work.
     *
     * @param origUrl an official URL
     * @return the NSFID
     * @throws NodestoneException if the URL is not a valid HTTP(S) URL
     */
    public static String nsfidForUrl(String origUrl) {
        ensureLoaded();
        return nativeNsfidForUrl(origUrl);
    }

    private static native String nativeNsfidForUrl(String origUrl);

    /**
     * The Compass URL the SDK uses when {@code Options} names none.
     *
     * <p>Exposed so a launcher can show, or log, the endpoint it is really
     * talking to instead of hard-coding a copy that may drift from the SDK.
     */
    public static String defaultCompassUrl() {
        ensureLoaded();
        return nativeDefaultCompassUrl();
    }

    private static native String nativeDefaultCompassUrl();

    /**
     * The metadata (asset-verification manifest) base URL the SDK uses when
     * {@code Options} names none.
     *
     */
    public static String defaultMetadataBaseUrl() {
        ensureLoaded();
        return nativeDefaultMetadataBaseUrl();
    }

    private static native String nativeDefaultMetadataBaseUrl();
}
