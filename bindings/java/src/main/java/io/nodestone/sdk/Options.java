/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk;

import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.Objects;

/**
 * Tuning knobs, mirroring {@code NodestoneOptions} from the C ABI.
 *
 * <p><b>The three-state convention matters.</b> The C struct treats {@code 0} as
 * "use the SDK default" for every numeric knob and {@code NULL} as "default" for
 * every string, but the three booleans ({@code enable_dht}, {@code enable_lsd},
 * {@code fail_fast}) are genuinely tri-state: {@code -1} means "default",
 * {@code 0} means "explicitly off" and {@code 1} means "explicitly on". Passing
 * a plain Java {@code boolean} would silently turn "default" into "off" for
 * DHT and fail-fast, so they are modelled as {@link TriState}.
 *
 * <p>Fields here must stay in step with {@code NodestoneOptions} in
 * {@code include/nodestone/c_api.h}: the JNI layer names every field
 * explicitly, so a struct field with no counterpart here is simply
 * unreachable from Java rather than silently wrong.
 *
 * <p>Otherwise the defaults are the right answer for a launcher; these exist so
 * that tests can shrink timeouts and so a self-hosted deployment can be tuned
 * without forking the SDK.
 */
public final class Options {

    /**
     * Explicit tri-state, because {@code false} and "not specified" are not the
     * same thing to the C ABI.
     */
    public enum TriState {
        /** Let the SDK choose; {@code -1} on the wire. */
        DEFAULT(-1),
        /** Explicitly disabled; {@code 0} on the wire. */
        DISABLED(0),
        /** Explicitly enabled; {@code 1} on the wire. */
        ENABLED(1);

        private final int wireValue;

        TriState(int wireValue) {
            this.wireValue = wireValue;
        }

        /** The value the C struct expects. */
        public int wireValue() {
            return wireValue;
        }

        public static TriState of(boolean value) {
            return value ? ENABLED : DISABLED;
        }
    }

    private final int manifestTtlSeconds;
    private final int connectTimeoutSeconds;
    private final int requestTimeoutSeconds;
    private final long maxManifestBytes;
    private final long maxTorrentBytes;
    private final int maxSourcesToTry;
    private final String sessionStatePath;
    private final int listenPortStart;
    private final int listenPortEnd;
    private final List<String> extraTrackers;
    private final TriState enableDht;
    private final TriState enableLsd;
    private final int maxWebSeedConnections;
    private final SourceFilter sourceFilter;
    private final TriState failFast;
    private final String userAgent;
    private final String clientId;
    private final UploadLimits uploadLimits;

    private Options(Builder builder) {
        this.manifestTtlSeconds = builder.manifestTtlSeconds;
        this.connectTimeoutSeconds = builder.connectTimeoutSeconds;
        this.requestTimeoutSeconds = builder.requestTimeoutSeconds;
        this.maxManifestBytes = builder.maxManifestBytes;
        this.maxTorrentBytes = builder.maxTorrentBytes;
        this.maxSourcesToTry = builder.maxSourcesToTry;
        this.sessionStatePath = builder.sessionStatePath;
        this.listenPortStart = builder.listenPortStart;
        this.listenPortEnd = builder.listenPortEnd;
        this.extraTrackers = Collections.unmodifiableList(new ArrayList<>(builder.extraTrackers));
        this.enableDht = builder.enableDht;
        this.enableLsd = builder.enableLsd;
        this.maxWebSeedConnections = builder.maxWebSeedConnections;
        this.sourceFilter = builder.sourceFilter;
        this.failFast = builder.failFast;
        this.userAgent = builder.userAgent;
        this.clientId = builder.clientId;
        this.uploadLimits = builder.uploadLimits;
    }

    /** Everything left at {@link TriState#DEFAULT} and zero, i.e. the SDK's own defaults. */
    public static Options defaults() {
        return builder().build();
    }

    public static Builder builder() {
        return new Builder();
    }

    /** A copy of these options with one field replaced; handy for tests. */
    public Builder toBuilder() {
        Builder builder = new Builder();
        builder.manifestTtlSeconds = manifestTtlSeconds;
        builder.connectTimeoutSeconds = connectTimeoutSeconds;
        builder.requestTimeoutSeconds = requestTimeoutSeconds;
        builder.maxManifestBytes = maxManifestBytes;
        builder.maxTorrentBytes = maxTorrentBytes;
        builder.maxSourcesToTry = maxSourcesToTry;
        builder.sessionStatePath = sessionStatePath;
        builder.listenPortStart = listenPortStart;
        builder.listenPortEnd = listenPortEnd;
        builder.extraTrackers.addAll(extraTrackers);
        builder.enableDht = enableDht;
        builder.enableLsd = enableLsd;
        builder.maxWebSeedConnections = maxWebSeedConnections;
        builder.sourceFilter = sourceFilter;
        builder.failFast = failFast;
        builder.userAgent = userAgent;
        builder.clientId = clientId;
        builder.uploadLimits = uploadLimits;
        return builder;
    }

    /** How long a fetched manifest stays authoritative, in seconds; 0 = default (60). */
    public int manifestTtlSeconds() {
        return manifestTtlSeconds;
    }

    /** Per-source HTTP connect timeout, in seconds; 0 = default (10). */
    public int connectTimeoutSeconds() {
        return connectTimeoutSeconds;
    }

    /** Per-source HTTP total timeout, in seconds; 0 = default (60). */
    public int requestTimeoutSeconds() {
        return requestTimeoutSeconds;
    }

    /** Largest {@code latest.json} the SDK will accept; 0 = default (32 MiB). */
    public long maxManifestBytes() {
        return maxManifestBytes;
    }

    /** Largest .torrent the SDK will accept; 0 = default (32 MiB). */
    public long maxTorrentBytes() {
        return maxTorrentBytes;
    }

    /** How many manifest sources to try before giving up; 0 = default (4). */
    public int maxSourcesToTry() {
        return maxSourcesToTry;
    }

    /**
     * Where libtorrent keeps its resume data, or null to derive it from the
     * cache directory ({@code <cache_dir>/.nodestone/session}).
     */
    public String sessionStatePath() {
        return sessionStatePath;
    }

    /** First TCP port for the peer listener; 0 = default (6881). */
    public int listenPortStart() {
        return listenPortStart;
    }

    /** Last TCP port for the peer listener; 0 = default range. */
    public int listenPortEnd() {
        return listenPortEnd;
    }

    /** Trackers appended to every torrent; empty means none. */
    public List<String> extraTrackers() {
        return extraTrackers;
    }

    /** Whether the BitTorrent DHT may be used to find peers. */
    public TriState enableDht() {
        return enableDht;
    }

    /** Whether local peer discovery may be used. */
    public TriState enableLsd() {
        return enableLsd;
    }

    /**
     * How many HTTP web-seed connections one torrent may open at a time;
     * 0 = default (32).
     *
     * <p>Nodestone torrents are pure-HTTP and expose many URL seeds, so this is
     * the main lever on download throughput: raising it trades bandwidth and
     * socket count for parallelism.
     */
    public int maxWebSeedConnections() {
        return maxWebSeedConnections;
    }

    /** Which HTTP sources torrents may use as web seeds. */
    public SourceFilter sourceFilter() {
        return sourceFilter;
    }

    /**
     * When {@link TriState#ENABLED}, a single failed file fails the whole batch.
     * When {@link TriState#DISABLED}, failures are collected in
     * {@link BatchResult#failures()} instead.
     */
    public TriState failFast() {
        return failFast;
    }

    /** User agent for manifest and .torrent fetches; null = SDK default. */
    public String userAgent() {
        return userAgent;
    }

    /** Overrides the client id reported in diagnostics; null = SDK default. */
    public String clientId() {
        return clientId;
    }

    /**
     * The upload budget this client starts with; never null.
     *
     * <p>Unlike the numeric knobs above this is not a "0 means default"
     * field: {@link UploadLimits#unlimited()} is itself a meaningful value, so
     * the type carries the whole answer and a null would only be ambiguous.
     */
    public UploadLimits uploadLimits() {
        return uploadLimits;
    }

    @Override
    public String toString() {
        return "Options[ttl=" + manifestTtlSeconds
                + ", timeouts=" + connectTimeoutSeconds + "/" + requestTimeoutSeconds
                + ", dht=" + enableDht + ", lsd=" + enableLsd
                + ", webSeeds=" + maxWebSeedConnections + ", sources=" + sourceFilter
                + ", failFast=" + failFast
                + ", trackers=" + extraTrackers.size() + ", upload=" + uploadLimits + "]";
    }

    /** Mutable builder; every field left untouched means "SDK default". */
    public static final class Builder {

        private int manifestTtlSeconds;
        private int connectTimeoutSeconds;
        private int requestTimeoutSeconds;
        private long maxManifestBytes;
        private long maxTorrentBytes;
        private int maxSourcesToTry;
        private String sessionStatePath;
        private int listenPortStart;
        private int listenPortEnd;
        private final List<String> extraTrackers = new ArrayList<>();
        private TriState enableDht = TriState.DEFAULT;
        private TriState enableLsd = TriState.DEFAULT;
        private int maxWebSeedConnections;
        private SourceFilter sourceFilter = SourceFilter.ALL;
        private TriState failFast = TriState.DEFAULT;
        private String userAgent;
        private String clientId;
        private UploadLimits uploadLimits = UploadLimits.unlimited();

        private Builder() {
        }

        public Builder manifestTtlSeconds(int seconds) {
            this.manifestTtlSeconds = requireNonNegative(seconds, "manifestTtlSeconds");
            return this;
        }

        public Builder connectTimeoutSeconds(int seconds) {
            this.connectTimeoutSeconds = requireNonNegative(seconds, "connectTimeoutSeconds");
            return this;
        }

        public Builder requestTimeoutSeconds(int seconds) {
            this.requestTimeoutSeconds = requireNonNegative(seconds, "requestTimeoutSeconds");
            return this;
        }

        public Builder maxManifestBytes(long bytes) {
            this.maxManifestBytes = requireNonNegative(bytes, "maxManifestBytes");
            return this;
        }

        public Builder maxTorrentBytes(long bytes) {
            this.maxTorrentBytes = requireNonNegative(bytes, "maxTorrentBytes");
            return this;
        }

        public Builder maxSourcesToTry(int count) {
            this.maxSourcesToTry = requireNonNegative(count, "maxSourcesToTry");
            return this;
        }

        public Builder sessionStatePath(String path) {
            this.sessionStatePath = path;
            return this;
        }

        public Builder listenPorts(int start, int end) {
            this.listenPortStart = requireNonNegative(start, "listenPortStart");
            this.listenPortEnd = requireNonNegative(end, "listenPortEnd");
            return this;
        }

        public Builder extraTracker(String tracker) {
            this.extraTrackers.add(Objects.requireNonNull(tracker, "tracker"));
            return this;
        }

        public Builder extraTrackers(List<String> trackers) {
            this.extraTrackers.addAll(Objects.requireNonNull(trackers, "trackers"));
            return this;
        }

        public Builder enableDht(TriState state) {
            this.enableDht = Objects.requireNonNull(state, "enableDht");
            return this;
        }

        public Builder enableLsd(TriState state) {
            this.enableLsd = Objects.requireNonNull(state, "enableLsd");
            return this;
        }

        /** 0 keeps the SDK default (32). */
        public Builder maxWebSeedConnections(int count) {
            this.maxWebSeedConnections = requireNonNegative(count, "maxWebSeedConnections");
            return this;
        }

        public Builder sourceFilter(SourceFilter filter) {
            this.sourceFilter = Objects.requireNonNull(filter, "sourceFilter");
            return this;
        }

        public Builder failFast(TriState state) {
            this.failFast = Objects.requireNonNull(state, "failFast");
            return this;
        }

        public Builder userAgent(String userAgent) {
            this.userAgent = userAgent;
            return this;
        }

        public Builder clientId(String clientId) {
            this.clientId = clientId;
            return this;
        }

        /**
         * The upload budget the client starts with; null means unlimited.
         */
        public Builder uploadLimits(UploadLimits limits) {
            this.uploadLimits = limits == null ? UploadLimits.unlimited() : limits;
            return this;
        }

        public Options build() {
            return new Options(this);
        }

        private static int requireNonNegative(int value, String field) {
            if (value < 0) {
                // 0 already means "default"; a negative value has no meaning to
                // the C struct and would be silently dropped.
                throw new IllegalArgumentException(field + " must be >= 0 (0 means default)");
            }
            return value;
        }

        private static long requireNonNegative(long value, String field) {
            if (value < 0) {
                throw new IllegalArgumentException(field + " must be >= 0 (0 means default)");
            }
            return value;
        }
    }
}
