/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk.android;

import static org.junit.Assert.assertTrue;

import android.content.Context;

import androidx.test.core.app.ApplicationProvider;
import androidx.test.ext.junit.runners.AndroidJUnit4;

import org.junit.Test;
import org.junit.runner.RunWith;

import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;

@RunWith(AndroidJUnit4.class)
public class AndroidTrustTest {

    @Test
    public void exportsPlatformTrustAnchorsAsSinglePemBundle() throws Exception {
        Context context = ApplicationProvider.getApplicationContext();
        Path bundle = AndroidTrust.exportTrustBundle(context);

        assertTrue("bundle file was not written", Files.isRegularFile(bundle));
        String pem = new String(Files.readAllBytes(bundle), StandardCharsets.US_ASCII);
        int certificates = pem.split("-----BEGIN CERTIFICATE-----", -1).length - 1;
        assertTrue("expected the platform trust anchors, found " + certificates, certificates >= 20);
        assertTrue("bundle should contain no truncated block",
                pem.endsWith("-----END CERTIFICATE-----\n"));

        // A second export must replace the file atomically and keep it usable.
        Path again = AndroidTrust.exportTrustBundle(context);
        assertTrue(again.equals(bundle));
        assertTrue(Files.size(again) > 0);
    }
}
