/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk.android;

import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertTrue;

import android.content.Context;

import androidx.test.core.app.ApplicationProvider;
import androidx.test.ext.junit.runners.AndroidJUnit4;

import io.nodestone.sdk.Nodestone;
import io.nodestone.sdk.NodestoneClient;
import io.nodestone.sdk.Options;
import io.nodestone.sdk.Provider;

import org.junit.Test;
import org.junit.runner.RunWith;

import java.io.File;
import java.nio.file.Path;
import java.util.Collections;

@RunWith(AndroidJUnit4.class)
public class ClientSmokeTest {

    @Test
    public void loadsNativeLibrariesAndOpensAClientWithTheTrustBundle() throws Exception {
        Context context = ApplicationProvider.getApplicationContext();
        Path bundle = AndroidTrust.exportTrustBundle(context);
        File root = new File(context.getFilesDir(), "nodestone-test-" + System.nanoTime());
        Path cache = new File(root, "cache").toPath();
        Path downloads = new File(root, "downloads").toPath();

        assertEquals("ABI version must match the header", 0, Nodestone.abiVersion());
        assertTrue("SDK version must be reported",
                Nodestone.sdkVersion() != null && !Nodestone.sdkVersion().isEmpty());
        assertTrue("libtorrent version must be reported",
                Nodestone.libtorrentVersion() != null
                        && !Nodestone.libtorrentVersion().isEmpty());

        Options options = Options.builder()
                .userAgent("NodestoneAndroidTest/1.0")
                .tlsExtraRootCertificates(Collections.singletonList(bundle.toString()))
                .build();
        try (NodestoneClient client =
                     NodestoneClient.create(Provider.minecraft(), cache, downloads, options)) {
            assertNotNull(client.networkCost());
            client.setNetworkCost("metered");
            assertTrue("metered".equals(client.networkCost()));
            client.setNetworkCost("unmetered");
            assertTrue("unmetered".equals(client.networkCost()));
        }
    }
}
