/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk;

import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.Set;
import java.util.concurrent.ConcurrentHashMap;

/**
 * Offline checks for the persistent log listener and the seed-state/seed-version
 * additions to the Java binding.
 *
 * <p>Every operation is local: {@code setOptions} emits an {@code options
 * applied} diagnostic without touching the network, and seeding a version JSON
 * with no files resolves entirely from the local document.
 */
public final class PersistentLogAndSeedTest {

    private PersistentLogAndSeedTest() {
        // Static entry point only.
    }

    public static void main(String[] args) throws Exception {
        Path root = BindingTestSupport.freshDir("persistent-log");
        boolean ok = false;
        try {
            run(root);
            System.out.println("OK");
            ok = true;
        } catch (Throwable error) {
            System.err.println("PERSISTENT LOG/SEED TEST FAILED: " + error);
            error.printStackTrace();
        } finally {
            BindingTestSupport.deleteTree(root);
        }
        if (!ok) {
            System.exit(1);
        }
    }

    private static void run(Path root) throws Exception {
        List<String> logs = Collections.synchronizedList(new ArrayList<>());
        Set<String> threads = ConcurrentHashMap.newKeySet();
        NodestoneClient client = BindingTestSupport.offlineFastClient(root);
        try {
            client.setNetworkCost("unmetered");
            client.setLogListener((level, message) -> {
                logs.add(LogListener.levelName(level) + ":" + message);
                threads.add(Thread.currentThread().getName());
            });

            // The first operation registers the listener before it runs, so the
            // event is delivered while the native call is still active.
            client.setOptions(Options.builder().maxWebSeedConnections(3).build());
            BindingTestSupport.require(
                    logs.stream().anyMatch(line -> line.contains("options applied")),
                    "persistent listener missed the first call's log event: " + logs);
            BindingTestSupport.require(threads.contains(Thread.currentThread().getName()),
                    "persistent listener did not run on the emitting thread: " + threads);

            // A later call, after the first native call returned, still reaches
            // the same listener and delivers each event exactly once.
            int beforeSecond = logs.size();
            client.setOptions(Options.builder().maxWebSeedConnections(4).build());
            long optionsApplied = logs.stream()
                    .filter(line -> line.contains("options applied"))
                    .count();
            BindingTestSupport.require(optionsApplied == 2,
                    "expected two non-duplicated options applied events, got " + optionsApplied
                            + " in " + logs);
            BindingTestSupport.require(logs.size() > beforeSecond,
                    "persistent listener stopped receiving after the first call returned");

            // An operation running on a different Java thread must deliver its
            // logs to the persistent listener as well; the JNI trampoline must
            // work on threads that are not the registering thread.
            int beforeWorker = logs.size();
            threads.clear();
            Thread worker = new Thread(() -> client.setOptions(
                    Options.builder().maxWebSeedConnections(5).build()),
                    "nodestone-log-worker");
            worker.start();
            worker.join(10_000L);
            BindingTestSupport.require(!worker.isAlive(), "worker operation did not finish");
            BindingTestSupport.require(logs.size() > beforeWorker,
                    "persistent listener missed the worker thread's log event");
            BindingTestSupport.require(threads.contains("nodestone-log-worker"),
                    "worker log event was not delivered on the emitting thread: " + threads);

            // Replacing the listener stops delivery to the old one and starts
            // delivery to the new one.
            List<String> replacement = Collections.synchronizedList(new ArrayList<>());
            client.setLogListener((level, message) -> replacement.add(message));
            int oldSize = logs.size();
            client.setOptions(Options.builder().maxWebSeedConnections(6).build());
            BindingTestSupport.require(!replacement.isEmpty(),
                    "replacement listener received no events");
            BindingTestSupport.require(logs.size() == oldSize,
                    "old listener still received events after replacement: " + logs);

            // Clearing with null stops delivery.
            int replacementSize = replacement.size();
            client.setLogListener(null);
            client.setOptions(Options.builder().maxWebSeedConnections(7).build());
            BindingTestSupport.require(replacement.size() == replacementSize,
                    "cleared listener still received events");

            // A listener that throws must not fail the SDK operation; JNI clears
            // the Java exception and the ABI keeps delivering later events.
            List<String> afterThrow = Collections.synchronizedList(new ArrayList<>());
            client.setLogListener((level, message) -> {
                if (message.contains("options applied")) {
                    throw new IllegalStateException("log-boom");
                }
                afterThrow.add(message);
            });
            client.setOptions(Options.builder().maxWebSeedConnections(8).build());
            BindingTestSupport.require(client.optionsJson().contains("8"),
                    "throwing listener prevented setOptions from applying");

            // seedState exposes the coarse state name and reports unknown hashes
            // as TorrentUnavailable.
            BindingTestSupport.expectNodestoneException(
                    ErrorCode.TORRENT_UNAVAILABLE,
                    () -> client.seedState("0".repeat(64)),
                    "seedState unknown hash");

            // seedVersion accepts optional assets/libraries directories while the
            // old overloads keep their previous defaults.
            Path versionDir = Files.createDirectories(root.resolve("versions/1.0"));
            Path versionJson = versionDir.resolve("1.0.json");
            Files.writeString(versionJson,
                    "{\"id\":\"1.0\",\"downloads\":{\"assetIndex\":{\"id\":\"1.0\","
                            + "\"url\":\"https://piston-meta.mojang.com/v1/packages/idx.json\","
                            + "\"sha1\":\"1111111111111111111111111111111111111111\",\"size\":5}},"
                            + "\"libraries\":[{\"name\":\"fixture:lib:1.0\",\"downloads\":{\"artifact\":{"
                            + "\"path\":\"fixture/lib/1.0/lib-1.0.jar\","
                            + "\"url\":\"https://libraries.minecraft.net/fixture/lib/1.0/lib-1.0.jar\","
                            + "\"sha1\":\"2222222222222222222222222222222222222222\",\"size\":10}}}]}",
                    StandardCharsets.UTF_8);
            Path seedDir = Files.createDirectories(root.resolve("seed"));
            Path assetsDir = Files.createDirectories(root.resolve("custom-assets"));
            Path librariesDir = Files.createDirectories(root.resolve("custom-libraries"));
            Path indexDir = Files.createDirectories(assetsDir.resolve("indexes"));
            Files.writeString(indexDir.resolve("1.0.json"),
                    "{\"objects\":{\"sound.ogg\":{\"hash\":\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\",\"size\":1}}}",
                    StandardCharsets.UTF_8);

            // With an empty offline manifest nothing can be seeded, but the
            // error reports how many version files were identified: the
            // explicit assets_dir contributes the asset index's one object,
            // while the old overload does not look at custom-assets.
            NodestoneException full = BindingTestSupport.expectNodestoneException(
                    ErrorCode.METADATA_UNAVAILABLE,
                    () -> client.seedVersion(versionJson.toString(),
                            seedDir.toString(), assetsDir.toString(), librariesDir.toString(), false),
                    "seedVersion with assets/libraries directories");
            BindingTestSupport.require(full.getMessage().contains("2 unknown"),
                    "explicit assets_dir was not used: " + full.getMessage());

            NodestoneException fourArg = BindingTestSupport.expectNodestoneException(
                    ErrorCode.METADATA_UNAVAILABLE,
                    () -> client.seedVersion(versionJson.toString(),
                            seedDir.toString(), assetsDir.toString(), librariesDir.toString()),
                    "four-argument seedVersion");
            BindingTestSupport.require(fourArg.getMessage().contains("2 unknown"),
                    "four-argument assets_dir was not used: " + fourArg.getMessage());

            NodestoneException old = BindingTestSupport.expectNodestoneException(
                    ErrorCode.METADATA_UNAVAILABLE,
                    () -> client.seedVersion(versionJson.toString(), seedDir.toString()),
                    "old seedVersion overload");
            BindingTestSupport.require(old.getMessage().contains("1 unknown"),
                    "old overload unexpectedly used custom-assets: " + old.getMessage());
        } finally {
            client.close();
        }

        // After close, replacing the listener is rejected and the previously
        // registered listener is no longer called.
        int finalCount = logs.size();
        try {
            client.setLogListener((level, message) -> logs.add(message));
            throw new AssertionError("setLogListener after close should fail");
        } catch (IllegalStateException expected) {
            // expected: the client has been closed
        }
        BindingTestSupport.require(logs.size() == finalCount,
                "listener was invoked after close: " + logs);
    }
}
