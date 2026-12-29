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
 * Tuning knobs for a client, serialized into the {@code options} object of
 * the JSON C ABI ({@code include/nodestone/nodestone.h}).
 *
 * <p><b>Zero means "unset" everywhere.</b> The JSON ABI omits an unset
 * numeric knob and lets the SDK apply its default. The three booleans
 * ({@code enable_dht}, {@code enable_lsd}, {@code fail_fast}) therefore spell
 * "off" as an explicit constant rather than as zero, because "unset" and
 * "off" are different decisions: {@link TriState#DEFAULT} omits the field,
 * {@link TriState#ENABLED} sends {@code true}, {@link TriState#DISABLED}
 * sends {@code false}.
 *
 * <p>Every option is carried by the options object, including the
 * timeout, metadata and web-seed stall knobs. Zero, null and
 * {@link TriState#DEFAULT} omit a field so the SDK applies its documented
 * default.
 */
public final class Options {

    /**
     * Explicit tri-state, because {@code false} and "not specified" are not the
     * same thing in the options JSON: unset booleans are omitted.
     */
    public enum TriState {
        /** Let the SDK choose; the field is omitted from the options JSON. */
        DEFAULT(0),
        /** Explicitly enabled; serialized as JSON {@code true}. */
        ENABLED(1),
        /** Explicitly disabled; serialized as JSON {@code false}. */
        DISABLED(2);

        private final int wireValue;

        TriState(int wireValue) {
            this.wireValue = wireValue;
        }

        /** Binding-internal marker: 0 = default, 1 = enabled, 2 = disabled. */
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
    private final long downloadRateLimit;
    private final boolean downloadRateLimitSet;
    private final TriState enablePeers;
    private final TriState enableWebSeeds;
    private final TriState enableTrackers;
    private final SourceFilter sourceFilter;
    private final TriState failFast;
    private final String userAgent;
    private final String clientId;
    private final UploadLimits uploadLimits;
    private final boolean uploadLimitsSet;
    private final UploadPolicy uploadPolicy;
    private final Integer metadataVerification;
    private final String metadataBaseUrl;
    private final Integer metadataTimeoutSeconds;
    private final String[] versionMetadataIds;
    private final Integer webSeedStallTimeoutSeconds;
    private final Integer webSeedStallRateBytes;
    private final Integer webSeedDwellSeconds;
    private final Integer webSeedStallLimit;
    private final Integer stallTimeoutSeconds;
    private final Integer maxParallelTorrents;
    private final String proxyMode;
    private final String proxyUrl;
    private final String proxyNoProxy;
    private final List<String> tlsExtraRootCertificates;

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
        this.downloadRateLimit = builder.downloadRateLimit;
        this.downloadRateLimitSet = builder.downloadRateLimitSet;
        this.enablePeers = builder.enablePeers;
        this.enableWebSeeds = builder.enableWebSeeds;
        this.enableTrackers = builder.enableTrackers;
        this.sourceFilter = builder.sourceFilter;
        this.failFast = builder.failFast;
        this.userAgent = builder.userAgent;
        this.clientId = builder.clientId;
        this.uploadLimits = builder.uploadLimits;
        this.uploadLimitsSet = builder.uploadLimitsSet;
        this.uploadPolicy = builder.uploadPolicy;
        this.metadataVerification = builder.metadataVerification;
        this.metadataBaseUrl = builder.metadataBaseUrl;
        this.metadataTimeoutSeconds = builder.metadataTimeoutSeconds;
        this.versionMetadataIds = builder.versionMetadataIds == null
                ? null
                : builder.versionMetadataIds.clone();
        this.webSeedStallTimeoutSeconds = builder.webSeedStallTimeoutSeconds;
        this.webSeedStallRateBytes = builder.webSeedStallRateBytes;
        this.webSeedDwellSeconds = builder.webSeedDwellSeconds;
        this.webSeedStallLimit = builder.webSeedStallLimit;
        this.stallTimeoutSeconds = builder.stallTimeoutSeconds;
        this.maxParallelTorrents = builder.maxParallelTorrents;
        this.proxyMode = builder.proxyMode;
        this.proxyUrl = builder.proxyUrl;
        this.proxyNoProxy = builder.proxyNoProxy;
        this.tlsExtraRootCertificates = Collections.unmodifiableList(
                new ArrayList<>(builder.tlsExtraRootCertificates));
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
        builder.downloadRateLimit = downloadRateLimit;
        builder.downloadRateLimitSet = downloadRateLimitSet;
        builder.enablePeers = enablePeers;
        builder.enableWebSeeds = enableWebSeeds;
        builder.enableTrackers = enableTrackers;
        builder.sourceFilter = sourceFilter;
        builder.failFast = failFast;
        builder.userAgent = userAgent;
        builder.clientId = clientId;
        builder.uploadLimits = uploadLimits;
        builder.uploadLimitsSet = uploadLimitsSet;
        builder.uploadPolicy = uploadPolicy;
        builder.metadataVerification = metadataVerification;
        builder.metadataBaseUrl = metadataBaseUrl;
        builder.metadataTimeoutSeconds = metadataTimeoutSeconds;
        builder.versionMetadataIds = versionMetadataIds == null ? null : versionMetadataIds.clone();
        builder.webSeedStallTimeoutSeconds = webSeedStallTimeoutSeconds;
        builder.webSeedStallRateBytes = webSeedStallRateBytes;
        builder.webSeedDwellSeconds = webSeedDwellSeconds;
        builder.webSeedStallLimit = webSeedStallLimit;
        builder.stallTimeoutSeconds = stallTimeoutSeconds;
        builder.maxParallelTorrents = maxParallelTorrents;
        builder.proxyMode = proxyMode;
        builder.proxyUrl = proxyUrl;
        builder.proxyNoProxy = proxyNoProxy;
        builder.tlsExtraRootCertificates.addAll(tlsExtraRootCertificates);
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
     * Where libtorrent keeps its session state and upload counters, or null to
     * derive it from the cache directory ({@code <cache_dir>/.nodestone/session}).
     */
    public String sessionStatePath() {
        return sessionStatePath;
    }

    /** First TCP port for the peer listener; 0 = default (6881). */
    public int listenPortStart() {
        return listenPortStart;
    }

    /** Last TCP port for the peer listener; 0 = default range, a value below the start means start only. */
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
     * 0 = default (64).
     *
     * <p>Nodestone torrents are pure-HTTP and expose many URL seeds, so this is
     * the main lever on download throughput: raising it trades bandwidth and
     * socket count for parallelism.
     */
    public int maxWebSeedConnections() {
        return maxWebSeedConnections;
    }

    /**
     * Download rate limit in bytes per second for libtorrent peer and web-seed
     * traffic; 0 means unlimited. Only meaningful when {@link #hasDownloadRateLimit()}
     * is true.
     */
    public long downloadRateLimit() {
        return downloadRateLimit;
    }

    /**
     * Whether {@link Builder#downloadRateLimit(long)} was called. An unset
     * rate limit is omitted from the JSON patch so {@link NodestoneClient#setOptions}
     * leaves the current limit untouched; an explicit 0 clears it.
     */
    public boolean hasDownloadRateLimit() {
        return downloadRateLimitSet;
    }

    /** Whether libtorrent peers may connect; {@link TriState#DEFAULT} keeps the SDK default (enabled). */
    public TriState enablePeers() {
        return enablePeers;
    }

    /** Whether libtorrent web seeds may be used; {@link TriState#DEFAULT} keeps the SDK default (enabled). */
    public TriState enableWebSeeds() {
        return enableWebSeeds;
    }

    /** Whether tracker announces and scrapes are enabled; {@link TriState#DEFAULT} keeps the SDK default (enabled). */
    public TriState enableTrackers() {
        return enableTrackers;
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

    /**
     * Whether {@link Builder#uploadLimits(UploadLimits)} was called. An unset
     * budget is omitted from the JSON patch so {@link NodestoneClient#setOptions}
     * leaves the client's current limits untouched.
     */
    public boolean hasUploadLimits() {
        return uploadLimitsSet;
    }

    /**
     * The upload behaviour policy this client starts with; never null.
     * {@link UploadPolicy#DEFAULT} leaves the SDK defaults in place.
     */
    public UploadPolicy uploadPolicy() {
        return uploadPolicy;
    }

    /**
     * {@link #metadataVerification()} value: metadata verification is off.
     * Serialized as the numeric enum value {@code 1} (the header also accepts
     * the string {@code "disabled"}).
     */
    public static final int VERIFY_DISABLED = 0;

    /**
     * {@link #metadataVerification()} value: verify against Mojang's own
     * metadata. Serialized as the numeric enum value {@code 2} ({@code "mojang"}
     * is also accepted).
     */
    public static final int VERIFY_MOJANG = 1;

    /**
     * {@link #metadataVerification()} value: verify against the BMCLAPI mirror.
     * Serialized as the numeric enum value {@code 3} ({@code "bmclapi"} is also
     * accepted).
     */
    public static final int VERIFY_BMCLAPI = 2;

    /**
     * {@link #metadataVerification()} value: let the SDK pick the endpoint.
     * Serialized as the numeric enum value {@code 4} ({@code "auto"} is also
     * accepted).
     */
    public static final int VERIFY_AUTO = 3;

    /**
     * How downloaded Minecraft metadata is verified, or null to leave it unset
     * (the SDK default, {@code Auto}). Accepted values are the {@code VERIFY_*}
     * constants, sent as the numeric enum values {@code 1} through {@code 4}
     * (disabled, mojang, bmclapi, auto); the SDK rejects anything else.
     */
    public Integer metadataVerification() {
        return metadataVerification;
    }

    /**
     * Root of the metadata endpoint, or null for the SDK default (whichever
     * endpoint {@link #metadataVerification()} selects).
     */
    public String metadataBaseUrl() {
        return metadataBaseUrl;
    }

    /** Metadata fetch timeout in seconds; null or 0 = SDK default (15). */
    public Integer metadataTimeoutSeconds() {
        return metadataTimeoutSeconds;
    }

    /**
     * Restricts metadata work to these manifest version ids, or null to use
     * every version. An empty array is not the same as null: it asks the SDK to
     * drop whatever ids it holds.
     */
    public String[] versionMetadataIds() {
        return versionMetadataIds == null ? null : versionMetadataIds.clone();
    }

    /**
     * Seconds without progress after which a stalled web seed is dropped;
     * null or 0 keeps the SDK default, and a negative value turns stall
     * detection off for this client.
     */
    public Integer webSeedStallTimeoutSeconds() {
        return webSeedStallTimeoutSeconds;
    }

    /** Payload bytes a web seed must deliver in one stall window; null or 0 = default. */
    public Integer webSeedStallRateBytes() {
        return webSeedStallRateBytes;
    }

    /** Grace period after a web seed connects before stall rules apply, in seconds; null or 0 = default. */
    public Integer webSeedDwellSeconds() {
        return webSeedDwellSeconds;
    }

    /** How many times one web seed may be demoted before it is dropped; null or 0 = default. */
    public Integer webSeedStallLimit() {
        return webSeedStallLimit;
    }

    /**
     * Seconds a downloading torrent may go without new payload bytes before it
     * is treated as stalled; null or 0 keeps the SDK default (30), and a
     * negative value turns the check off. Any byte of progress resets the
     * window, so a peer that stays connected without transferring anything
     * still counts as a stall.
     */
    public Integer stallTimeoutSeconds() {
        return stallTimeoutSeconds;
    }

    /**
     * How many torrents one batch call downloads at once; null or 0 keeps the
     * SDK default (8), and a negative value means no limit.
     */
    public Integer maxParallelTorrents() {
        return maxParallelTorrents;
    }

    /** Proxy selection mode ({@code auto}, {@code disabled} or {@code explicit}), or null for the SDK default. */
    public String proxyMode() {
        return proxyMode;
    }

    /** Explicit proxy URL; required when {@link #proxyMode()} is {@code explicit}. */
    public String proxyUrl() {
        return proxyUrl;
    }

    /** Comma-separated no-proxy exemptions; only valid with an explicit proxy. */
    public String proxyNoProxy() {
        return proxyNoProxy;
    }

    /** Additional PEM root certificate files trusted for HTTPS requests. */
    public List<String> tlsExtraRootCertificates() {
        return tlsExtraRootCertificates;
    }

    /**
     * A nullable knob in binding form; 0 means unset (SDK default at creation,
     * keep the current value in {@link NodestoneClient#setOptions(Options)}).
     */
    static int wireValue(Integer value) {
        return value == null ? 0 : value;
    }

    /**
     * {@code metadata_verification} wire value: {@code 0} means unset and the
     * modes are shifted up by one, so {@code VERIFY_DISABLED} travels as
     * {@code 1}, {@code VERIFY_MOJANG} as {@code 2}, {@code VERIFY_BMCLAPI} as
     * {@code 3} and {@code VERIFY_AUTO} as {@code 4}.
     */
    static int verificationWireValue(Integer value) {
        return value == null ? 0 : value + 1;
    }

    /**
     * The JSON {@code options} object for {@code nodestone_client_open} and
     * {@code set_options}. Only fields that differ from the SDK default are
     * emitted.
     */
    String toJson() {
        StringBuilder out = new StringBuilder();
        out.append('{');
        boolean first = true;
        if (enableDht != TriState.DEFAULT) {
            first = appendField(out, first, "enable_dht", enableDht == TriState.ENABLED);
        }
        if (enableLsd != TriState.DEFAULT) {
            first = appendField(out, first, "enable_lsd", enableLsd == TriState.ENABLED);
        }
        if (failFast != TriState.DEFAULT) {
            first = appendField(out, first, "fail_fast", failFast == TriState.ENABLED);
        }
        if (manifestTtlSeconds != 0) {
            first = appendField(out, first, "manifest_ttl_seconds", manifestTtlSeconds);
        }
        if (connectTimeoutSeconds != 0) {
            first = appendField(out, first, "connect_timeout_seconds", connectTimeoutSeconds);
        }
        if (requestTimeoutSeconds != 0) {
            first = appendField(out, first, "request_timeout_seconds", requestTimeoutSeconds);
        }
        if (maxManifestBytes != 0) {
            first = appendField(out, first, "max_manifest_bytes", maxManifestBytes);
        }
        if (maxTorrentBytes != 0) {
            first = appendField(out, first, "max_torrent_bytes", maxTorrentBytes);
        }
        if (maxSourcesToTry != 0) {
            first = appendField(out, first, "max_sources_to_try", maxSourcesToTry);
        }
        if (listenPortStart > 0) {
            first = appendField(out, first, "listen_port_start", listenPortStart);
        }
        if (listenPortEnd > 0) {
            first = appendField(out, first, "listen_port_end", listenPortEnd);
        }
        if (!extraTrackers.isEmpty()) {
            first = appendRawField(out, first, "extra_trackers", Json.array(extraTrackers));
        }
        if (userAgent != null && !userAgent.isEmpty()) {
            first = appendRawField(out, first, "user_agent", Json.quote(userAgent));
        }
        if (sessionStatePath != null && !sessionStatePath.isEmpty()) {
            first = appendRawField(out, first, "session_state_path", Json.quote(sessionStatePath));
        }
        if (clientId != null && !clientId.isEmpty()) {
            first = appendRawField(out, first, "client_id", Json.quote(clientId));
        }
        if (maxWebSeedConnections > 0) {
            first = appendField(out, first, "max_web_seed_connections", maxWebSeedConnections);
        }
        if (downloadRateLimitSet) {
            first = appendField(out, first, "download_rate_limit", downloadRateLimit);
        }
        if (enablePeers != TriState.DEFAULT) {
            first = appendField(out, first, "enable_peers", enablePeers == TriState.ENABLED);
        }
        if (enableWebSeeds != TriState.DEFAULT) {
            first = appendField(out, first, "enable_web_seeds", enableWebSeeds == TriState.ENABLED);
        }
        if (enableTrackers != TriState.DEFAULT) {
            first = appendField(out, first, "enable_trackers", enableTrackers == TriState.ENABLED);
        }
        if (sourceFilter != SourceFilter.ALL) {
            String wire = sourceFilter == SourceFilter.MIRRORS_ONLY ? "mirror" : "origin";
            first = appendRawField(out, first, "source_filter", Json.quote(wire));
        }
        if (stallTimeoutSeconds != null && stallTimeoutSeconds != 0) {
            first = appendField(out, first, "stall_timeout_seconds", stallTimeoutSeconds);
        }
        if (maxParallelTorrents != null && maxParallelTorrents != 0) {
            first = appendField(out, first, "max_parallel_torrents", maxParallelTorrents);
        }
        if (uploadLimitsSet) {
            first = appendRawField(out, first, "upload_limits",
                    "{\"rate_limit\":" + uploadLimits.rateLimit()
                            + ",\"daily_limit\":" + uploadLimits.dailyLimit() + "}");
        }
        if (!uploadPolicy.equals(UploadPolicy.DEFAULT)) {
            first = appendRawField(out, first, "upload_policy", uploadPolicy.toJson());
        }
        if (metadataVerification != null) {
            first = appendField(out, first, "metadata_verification",
                    verificationWireValue(metadataVerification));
        }
        if (metadataBaseUrl != null && !metadataBaseUrl.isEmpty()) {
            first = appendRawField(out, first, "metadata_base_url", Json.quote(metadataBaseUrl));
        }
        if (metadataTimeoutSeconds != null && metadataTimeoutSeconds != 0) {
            first = appendField(out, first, "metadata_timeout_seconds", metadataTimeoutSeconds);
        }
        if (versionMetadataIds != null) {
            first = appendRawField(out, first, "version_metadata_ids",
                    Json.array(versionMetadataIds));
        }
        if (webSeedStallTimeoutSeconds != null && webSeedStallTimeoutSeconds != 0) {
            first = appendField(out, first, "web_seed_stall_timeout_seconds",
                    webSeedStallTimeoutSeconds);
        }
        if (webSeedStallRateBytes != null && webSeedStallRateBytes != 0) {
            first = appendField(out, first, "web_seed_stall_rate_bytes",
                    webSeedStallRateBytes);
        }
        if (webSeedDwellSeconds != null && webSeedDwellSeconds != 0) {
            first = appendField(out, first, "web_seed_dwell_seconds",
                    webSeedDwellSeconds);
        }
        if (webSeedStallLimit != null && webSeedStallLimit != 0) {
            first = appendField(out, first, "web_seed_stall_limit",
                    webSeedStallLimit);
        }
        if (proxyMode != null || proxyUrl != null || proxyNoProxy != null) {
            StringBuilder proxy = new StringBuilder("{");
            boolean proxyFirst = true;
            if (proxyMode != null) {
                proxy.append(Json.quote("mode")).append(':').append(Json.quote(proxyMode));
                proxyFirst = false;
            }
            if (proxyUrl != null) {
                if (!proxyFirst) proxy.append(',');
                proxy.append(Json.quote("url")).append(':').append(Json.quote(proxyUrl));
                proxyFirst = false;
            }
            if (proxyNoProxy != null) {
                if (!proxyFirst) proxy.append(',');
                proxy.append(Json.quote("no_proxy")).append(':').append(Json.quote(proxyNoProxy));
            }
            proxy.append('}');
            first = appendRawField(out, first, "proxy", proxy.toString());
        }
        if (!tlsExtraRootCertificates.isEmpty()) {
            first = appendRawField(out, first, "tls",
                    "{\"extra_root_certificates\":" + Json.array(tlsExtraRootCertificates) + "}");
        }
        out.append('}');
        return out.toString();
    }

    private static boolean appendField(StringBuilder out, boolean first, String name, boolean value) {
        return appendRawField(out, first, name, Boolean.toString(value));
    }

    private static boolean appendField(StringBuilder out, boolean first, String name, long value) {
        return appendRawField(out, first, name, Long.toString(value));
    }

    private static boolean appendRawField(StringBuilder out, boolean first, String name, String raw) {
        if (!first) {
            out.append(',');
        }
        out.append(Json.quote(name)).append(':').append(raw);
        return false;
    }

    @Override
    public String toString() {
        return "Options[ttl=" + manifestTtlSeconds
                + ", timeouts=" + connectTimeoutSeconds + "/" + requestTimeoutSeconds
                + ", dht=" + enableDht + ", lsd=" + enableLsd
                + ", webSeeds=" + maxWebSeedConnections + ", sources=" + sourceFilter
                + ", downloadRateLimit=" + (downloadRateLimitSet ? downloadRateLimit : "unset")
                + ", peers=" + enablePeers + ", webSeedsEnabled=" + enableWebSeeds
                + ", trackersEnabled=" + enableTrackers
                + ", failFast=" + failFast
                + ", trackers=" + extraTrackers.size() + ", upload=" + uploadLimits
                + ", uploadPolicy=" + uploadPolicy
                + ", metadataVerification=" + metadataVerification
                + ", metadataBaseUrl=" + metadataBaseUrl
                + ", metadataTimeout=" + metadataTimeoutSeconds
                + ", versionMetadataIds=" + (versionMetadataIds == null ? "all" : versionMetadataIds.length)
                + ", webSeedStall=" + webSeedStallTimeoutSeconds + "s/" + webSeedStallRateBytes + "B/window"
                + ", webSeedDwell=" + webSeedDwellSeconds + ", webSeedStallLimit=" + webSeedStallLimit
                + ", stallTimeout=" + stallTimeoutSeconds + "s"
                + ", parallelTorrents=" + maxParallelTorrents
                + ", proxy=" + proxyMode + (proxyUrl == null ? "" : ("@" + proxyUrl))
                + ", tlsExtraRoots=" + tlsExtraRootCertificates.size() + "]";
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
        private long downloadRateLimit;
        private boolean downloadRateLimitSet;
        private TriState enablePeers = TriState.DEFAULT;
        private TriState enableWebSeeds = TriState.DEFAULT;
        private TriState enableTrackers = TriState.DEFAULT;
        private SourceFilter sourceFilter = SourceFilter.ALL;
        private TriState failFast = TriState.DEFAULT;
        private String userAgent;
        private String clientId;
        private UploadLimits uploadLimits = UploadLimits.unlimited();
        private boolean uploadLimitsSet;
        private UploadPolicy uploadPolicy = UploadPolicy.DEFAULT;
        private Integer metadataVerification;
        private String metadataBaseUrl;
        private Integer metadataTimeoutSeconds;
        private String[] versionMetadataIds;
        private Integer webSeedStallTimeoutSeconds;
        private Integer webSeedStallRateBytes;
        private Integer webSeedDwellSeconds;
        private Integer webSeedStallLimit;
        private Integer stallTimeoutSeconds;
        private Integer maxParallelTorrents;
        private String proxyMode;
        private String proxyUrl;
        private String proxyNoProxy;
        private final List<String> tlsExtraRootCertificates = new ArrayList<>();

        private Builder() {
        }

        public Builder manifestTtlSeconds(int seconds) {
            // Negative TTLs are accepted by the C ABI options schema (and by
            // the .NET binding) to disable automatic manifest refresh; keep
            // that available to Java callers as well while still rejecting
            // other negative values.
            if (seconds < -1) {
                throw new IllegalArgumentException(
                        "manifestTtlSeconds must be >= 0 or -1 (disable refresh)");
            }
            this.manifestTtlSeconds = seconds;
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

        /** 0 keeps the SDK default (64). */
        public Builder maxWebSeedConnections(int count) {
            this.maxWebSeedConnections = requireNonNegative(count, "maxWebSeedConnections");
            return this;
        }

        /**
         * Download rate limit in bytes per second for libtorrent peer and
         * web-seed traffic. Unlike the "0 means default" knobs, 0 is an
         * explicit unlimited value; callers may leave it untouched to preserve
         * the current limit when applying an options patch.
         */
        public Builder downloadRateLimit(long bytesPerSecond) {
            this.downloadRateLimit = requireNonNegative(bytesPerSecond, "downloadRateLimit");
            this.downloadRateLimitSet = true;
            return this;
        }

        /** Enable or disable libtorrent peer connections; DEFAULT keeps the SDK default (true). */
        public Builder enablePeers(TriState state) {
            this.enablePeers = Objects.requireNonNull(state, "enablePeers");
            return this;
        }

        /** Enable or disable libtorrent web seeds; DEFAULT keeps the SDK default (true). */
        public Builder enableWebSeeds(TriState state) {
            this.enableWebSeeds = Objects.requireNonNull(state, "enableWebSeeds");
            return this;
        }

        /** Enable or disable tracker announces and scrapes; DEFAULT keeps the SDK default (true). */
        public Builder enableTrackers(TriState state) {
            this.enableTrackers = Objects.requireNonNull(state, "enableTrackers");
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
            this.uploadLimitsSet = true;
            return this;
        }

        /** The upload behaviour policy; null means {@link UploadPolicy#DEFAULT}. */
        public Builder uploadPolicy(UploadPolicy policy) {
            this.uploadPolicy = policy == null ? UploadPolicy.DEFAULT : policy;
            return this;
        }

        /** One of the {@code VERIFY_*} constants. */
        public Builder metadataVerification(int mode) {
            if (mode < VERIFY_DISABLED || mode > VERIFY_AUTO) {
                throw new IllegalArgumentException("metadataVerification must be 0..3 (got " + mode + ")");
            }
            this.metadataVerification = mode;
            return this;
        }

        /** Null keeps the endpoint the verification mode selects. */
        public Builder metadataBaseUrl(String url) {
            this.metadataBaseUrl = url;
            return this;
        }

        /** 0 keeps the SDK default (15 s). */
        public Builder metadataTimeoutSeconds(int seconds) {
            this.metadataTimeoutSeconds = requireNonNegative(seconds, "metadataTimeoutSeconds");
            return this;
        }

        /**
         * Limits metadata work to these manifest version ids; no arguments means
         * every version, and an empty array would mean "drop them all".
         */
        public Builder versionMetadataIds(String... ids) {
            this.versionMetadataIds = ids == null ? new String[0] : ids.clone();
            return this;
        }

        /**
         * 0 keeps the SDK default; a negative value disables stall detection,
         * which is what keeps slow-but-alive web seeds in the pool.
         */
        public Builder webSeedStallTimeoutSeconds(int seconds) {
            this.webSeedStallTimeoutSeconds = seconds;
            return this;
        }

        /** Payload bytes required per stall window; 0 keeps the SDK default. */
        public Builder webSeedStallRateBytes(int bytesPerWindow) {
            this.webSeedStallRateBytes = requireNonNegative(bytesPerWindow, "webSeedStallRateBytes");
            return this;
        }

        /** Grace period after a web seed connects; 0 keeps the SDK default. */
        public Builder webSeedDwellSeconds(int seconds) {
            this.webSeedDwellSeconds = requireNonNegative(seconds, "webSeedDwellSeconds");
            return this;
        }

        /** Demotions before a web seed is dropped; 0 keeps the SDK default. */
        public Builder webSeedStallLimit(int count) {
            this.webSeedStallLimit = requireNonNegative(count, "webSeedStallLimit");
            return this;
        }

        /**
         * 0 keeps the SDK default (30); a negative value disables the
         * payload-progress check entirely.
         */
        public Builder stallTimeoutSeconds(int seconds) {
            this.stallTimeoutSeconds = seconds;
            return this;
        }

        /** 0 keeps the SDK default (8); a negative value means no limit. */
        public Builder maxParallelTorrents(int torrents) {
            this.maxParallelTorrents = torrents;
            return this;
        }

        /**
         * Selects the proxy mode. {@code explicit} requires an {@code http},
         * {@code https}, {@code socks5} or {@code socks5h} URL;
         * {@code auto} and {@code disabled} reject a URL and exemptions.
         */
        public Builder proxy(String mode, String url, String noProxy) {
            if (!"auto".equals(mode) && !"disabled".equals(mode) && !"explicit".equals(mode)) {
                throw new IllegalArgumentException("proxy mode must be auto, disabled or explicit");
            }
            if ("explicit".equals(mode)) {
                if (url == null || url.isEmpty()) {
                    throw new IllegalArgumentException("explicit proxy requires a URL");
                }
            } else if (url != null || noProxy != null) {
                throw new IllegalArgumentException("proxy URL and no_proxy require explicit mode");
            }
            this.proxyMode = mode;
            this.proxyUrl = url;
            this.proxyNoProxy = noProxy;
            return this;
        }

        /** Additional PEM root certificate files; null or empty means the native trust store only. */
        public Builder tlsExtraRootCertificates(List<String> paths) {
            this.tlsExtraRootCertificates.clear();
            if (paths != null) {
                for (String path : paths) {
                    this.tlsExtraRootCertificates.add(Objects.requireNonNull(path, "certificate path"));
                }
            }
            return this;
        }

        public Options build() {
            return new Options(this);
        }

        private static int requireNonNegative(int value, String field) {
            if (value < 0) {
                // 0 already means "default"; negative values are invalid here
                // and would otherwise be dropped or coerced by the JSON layer.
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
