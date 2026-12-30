/*
 * Nodestone Client SDK — Java binding minimal example.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 *
 * Downloads one Mojang file through the SDK and prints the per-file results.
 * Build and run against a release bundle:
 *
 *   javac -cp nodestone-sdk.jar MinimalDownload.java
 *   java -Dnodestone.jni.path=/path/to/libnodestone_jni.so \
 *        -cp "nodestone-sdk.jar:." MinimalDownload
 */

import io.nodestone.sdk.*;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.util.List;
import java.util.Map;

public class MinimalDownload {
    public static void main(String[] args) throws Exception {
        Path cacheDir = Paths.get("cache").toAbsolutePath();
        Path downloadDir = Paths.get("downloads").toAbsolutePath();
        Files.createDirectories(cacheDir);
        Files.createDirectories(downloadDir);

        String url = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";

        try (NodestoneClient client = NodestoneClient.create(
                Provider.minecraft(), cacheDir, downloadDir,
                Options.builder()
                        .enableLsd(Options.TriState.ENABLED)
                        .uploadPolicy(UploadPolicy.of(false, false, true))
                        .build())) {
            BatchResult batch = client.downloadFiles(
                    List.of(FileRequest.of(url)),
                    progress -> {
                        System.out.println(progress.filesDone() + "/" + progress.filesTotal()
                                + "  " + Math.round(progress.fraction() * 100) + "%");
                        return true; // return false to abort the batch
                    });

            for (FileResult file : batch.files()) {
                System.out.println(file.nsfid() + " -> " + file.localPath());
            }
            for (Map.Entry<String, ErrorCode> failure : batch.failures().entrySet()) {
                System.out.println("failed " + failure.getKey() + ": " + failure.getValue());
            }
        }
    }
}
