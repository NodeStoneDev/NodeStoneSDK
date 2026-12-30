/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk.android;

import android.content.Context;

import java.io.File;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.AtomicMoveNotSupportedException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardCopyOption;
import java.security.KeyStore;
import java.security.cert.CertificateEncodingException;
import java.security.cert.X509Certificate;
import java.util.Base64;
import java.util.HashSet;
import java.util.Set;

import javax.net.ssl.TrustManager;
import javax.net.ssl.TrustManagerFactory;
import javax.net.ssl.X509TrustManager;

/**
 * Android trust-anchor bridge for the native OpenSSL HTTP and BitTorrent
 * stacks.
 *
 * <p>Android apps do not ship a CA bundle file; their trust comes from the
 * platform {@link X509TrustManager}, which also applies the app's network
 * security config (including debug overrides and user-installed CAs where the
 * app opts in). {@link #exportTrustBundle(Context)} snapshots the accepted
 * issuers of the app's default trust manager into one PEM file that contains
 * every certificate. Pass that path to
 * {@code Options.Builder.tlsExtraRootCertificates} before creating the client.
 *
 * <p>The bridge transfers trust <em>anchors</em>, not per-handshake
 * verification: certificate-pinning network security configs and custom
 * trust managers are not enforced for native connections.
 */
public final class AndroidTrust {

    private static final String DIRECTORY_NAME = "nodestone";
    private static final String BUNDLE_FILE_NAME = "trust-bundle.pem";
    private static final String LINE_SEPARATOR = "\n";

    private AndroidTrust() {
    }

    /**
     * Writes the current app trust anchors to
     * {@code <filesDir>/nodestone/trust-bundle.pem} and returns its path.
     *
     * <p>The file is replaced atomically, so a client that is already using
     * the previous bundle keeps reading a complete file. The export can be
     * called again after the trust configuration changes; existing clients
     * keep the anchors captured when they were created.
     *
     * @param context application context used to locate the files directory
     * @return absolute path of the PEM bundle
     * @throws IOException when the bundle cannot be written
     * @throws IllegalStateException when the platform trust manager cannot be
     *         queried or yields no X.509 certificates
     */
    public static synchronized Path exportTrustBundle(Context context) throws IOException {
        if (context == null) {
            throw new NullPointerException("context");
        }
        Context appContext = context.getApplicationContext() != null
                ? context.getApplicationContext()
                : context;
        File directory = new File(appContext.getFilesDir(), DIRECTORY_NAME);
        if (!directory.isDirectory() && !directory.mkdirs()) {
            throw new IOException("could not create " + directory);
        }

        StringBuilder pem = new StringBuilder();
        int exported = appendAcceptedIssuers(pem);
        if (exported == 0) {
            throw new IllegalStateException("Android TrustManager returned no trusted CA certificates");
        }

        Path target = new File(directory, BUNDLE_FILE_NAME).toPath();
        Path temporary = Files.createTempFile(directory.toPath(), ".trust-bundle-", ".tmp");
        boolean moved = false;
        try {
            Files.write(temporary, pem.toString().getBytes(StandardCharsets.US_ASCII));
            try {
                Files.move(
                        temporary,
                        target,
                        StandardCopyOption.REPLACE_EXISTING,
                        StandardCopyOption.ATOMIC_MOVE);
            } catch (AtomicMoveNotSupportedException unsupported) {
                Files.move(temporary, target, StandardCopyOption.REPLACE_EXISTING);
            }
            moved = true;
            return target;
        } finally {
            if (!moved) {
                Files.deleteIfExists(temporary);
            }
        }
    }

    private static int appendAcceptedIssuers(StringBuilder pem) {
        TrustManager[] managers;
        try {
            TrustManagerFactory factory =
                    TrustManagerFactory.getInstance(TrustManagerFactory.getDefaultAlgorithm());
            factory.init((KeyStore) null);
            managers = factory.getTrustManagers();
        } catch (Exception error) {
            throw new IllegalStateException("could not read the Android trust manager", error);
        }

        Set<String> seen = new HashSet<>();
        int count = 0;
        for (TrustManager manager : managers) {
            if (!(manager instanceof X509TrustManager)) {
                continue;
            }
            X509Certificate[] issuers = ((X509TrustManager) manager).getAcceptedIssuers();
            if (issuers == null) {
                continue;
            }
            for (X509Certificate certificate : issuers) {
                if (certificate == null) {
                    continue;
                }
                String encoded;
                try {
                    encoded = Base64.getEncoder().encodeToString(certificate.getEncoded());
                } catch (CertificateEncodingException error) {
                    throw new IllegalStateException("could not encode a trusted CA certificate", error);
                }
                if (!seen.add(encoded)) {
                    continue;
                }
                pem.append("-----BEGIN CERTIFICATE-----").append(LINE_SEPARATOR);
                for (int offset = 0; offset < encoded.length(); offset += 64) {
                    pem.append(encoded, offset, Math.min(offset + 64, encoded.length()))
                            .append(LINE_SEPARATOR);
                }
                pem.append("-----END CERTIFICATE-----").append(LINE_SEPARATOR);
                count++;
            }
        }
        return count;
    }
}
