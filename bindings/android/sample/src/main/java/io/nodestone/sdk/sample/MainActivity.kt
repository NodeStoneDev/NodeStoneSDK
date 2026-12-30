/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk.sample

import android.Manifest
import android.app.Activity
import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.os.Build
import android.os.Bundle
import android.widget.TextView
import io.nodestone.sdk.Nodestone
import io.nodestone.sdk.NodestoneClient
import io.nodestone.sdk.Options
import io.nodestone.sdk.Provider
import io.nodestone.sdk.android.AndroidTrust
import io.nodestone.sdk.android.NodestoneSeedService
import java.io.File
import java.util.Collections
import java.util.concurrent.Executors

class MainActivity : Activity() {
    private val worker = Executors.newSingleThreadExecutor()
    private var client: NodestoneClient? = null
    private var networkCallback: ConnectivityManager.NetworkCallback? = null

    private lateinit var status: TextView

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_main)
        status = findViewById(R.id.status)

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 1)
        }

        findViewById<android.widget.Button>(R.id.create_client).setOnClickListener { createClient() }
        findViewById<android.widget.Button>(R.id.download).setOnClickListener { downloadSample() }
        findViewById<android.widget.Button>(R.id.seed_cached).setOnClickListener { seedCached() }
        findViewById<android.widget.Button>(R.id.toggle_service).setOnClickListener { toggleService() }
        findViewById<android.widget.Button>(R.id.close_client).setOnClickListener { closeClient() }

        registerNetworkCallback()
    }

    override fun onDestroy() {
        super.onDestroy()
        val connectivity = getSystemService(ConnectivityManager::class.java)
        networkCallback?.let { callback ->
            try {
                connectivity?.unregisterNetworkCallback(callback)
            } catch (ignored: IllegalArgumentException) {
                // Already unregistered; nothing to release.
            }
        }
        val current = client
        client = null
        worker.execute {
            try {
                current?.close()
            } catch (ignored: Throwable) {
                // The process is going away; nothing useful to report.
            }
        }
        worker.shutdown()
    }

    private fun createClient() {
        show("Exporting Android trust anchors...")
        val context = applicationContext
        worker.execute {
            try {
                // Android has no PEM CA bundle of its own. The default
                // TrustManager already applies this app's network security
                // config; snapshot its anchors for HTTP and libtorrent.
                val bundle = AndroidTrust.exportTrustBundle(context)
                val cacheDir = File(context.filesDir, "nodestone/cache")
                val downloadRoot = context.getExternalFilesDir(null) ?: context.filesDir
                val downloadDir = File(downloadRoot, "nodestone/downloads")
                val options = Options.builder()
                    .userAgent("NodestoneAndroidSample/1.0")
                    .tlsExtraRootCertificates(Collections.singletonList(bundle.toString()))
                    .build()
                val created = NodestoneClient.create(
                    Provider.minecraft(),
                    cacheDir.toPath(),
                    downloadDir.toPath(),
                    options
                )
                val previous = client
                client = created
                try {
                    previous?.close()
                } catch (ignored: Throwable) {
                    // The new client is already usable.
                }
                show("Client ready: SDK ${Nodestone.sdkVersion()}, ${Nodestone.libtorrentVersion()}")
            } catch (error: Throwable) {
                show("Create failed: ${error.message}")
            }
        }
    }

    private fun downloadSample() {
        val current = client ?: return show("Create the client first")
        show("Downloading $SAMPLE_URL")
        current.getFileAsync(SAMPLE_URL).whenComplete { path, error ->
            if (error != null) {
                show("Download failed: ${rootMessage(error)}")
            } else {
                show("Downloaded to: $path")
            }
        }
    }

    private fun seedCached() {
        val current = client ?: return show("Create the client first")
        show("Seeding cached torrents...")
        worker.execute {
            try {
                val listings = current.listTorrents().take(5)
                if (listings.isEmpty()) {
                    show("No published torrents in the manifest")
                    return@execute
                }
                val seeded = ArrayList<String>()
                val failed = ArrayList<String>()
                for (listing in listings) {
                    try {
                        seeded.add(current.seedDownloadedAsync(listing.torrentHash()).get())
                    } catch (error: Throwable) {
                        failed.add(listing.name() + ": " + rootMessage(error))
                    }
                }
                val summary = "Seeding ${seeded.size} torrent(s)"
                show(if (failed.isEmpty()) summary else "$summary; skipped ${failed.size}: ${failed.first()}")
            } catch (error: Throwable) {
                show("Seeding failed: ${rootMessage(error)}")
            }
        }
    }

    private fun toggleService() {
        try {
            if (NodestoneSeedService.isRunning()) {
                NodestoneSeedService.stop(this)
                show("Seeding foreground service stopped")
            } else {
                NodestoneSeedService.start(this, "NodeStone sample", "Sharing cached files", 0)
                show("Seeding foreground service started")
            }
        } catch (error: Throwable) {
            show("Foreground service: ${error.message}")
        }
    }

    private fun closeClient() {
        val current = client ?: return show("No client is open")
        client = null
        NodestoneSeedService.stop(this)
        worker.execute {
            try {
                current.close()
                show("Client closed")
            } catch (error: Throwable) {
                show("Close failed: ${error.message}")
            }
        }
    }

    private fun registerNetworkCallback() {
        val connectivity = getSystemService(ConnectivityManager::class.java) ?: return
        val callback = object : ConnectivityManager.NetworkCallback() {
            override fun onCapabilitiesChanged(
                network: Network,
                capabilities: NetworkCapabilities
            ) {
                val cost = if (capabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED)) {
                    "unmetered"
                } else {
                    "metered"
                }
                val current = client ?: return
                // Network callbacks arrive on a binder thread; keep the JNI
                // call off the UI thread and away from Activity teardown.
                worker.execute {
                    try {
                        current.setNetworkCost(cost)
                    } catch (ignored: Throwable) {
                        // The client may have been closed while queued.
                    }
                }
            }
        }
        try {
            connectivity.registerDefaultNetworkCallback(callback)
            networkCallback = callback
        } catch (error: RuntimeException) {
            show("Network callback unavailable: ${error.message}")
        }
    }

    private fun show(message: String) {
        runOnUiThread { status.text = message }
    }

    private fun rootMessage(error: Throwable): String {
        var current: Throwable = error
        while (current.cause != null && current.cause !== current) {
            current = current.cause!!
        }
        return current.message ?: current.javaClass.simpleName
    }

    private companion object {
        const val SAMPLE_URL = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json"
    }
}
