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
 * The trust root: which manifest namespace may be used, where it may be fetched
 * from, and who may have signed it.
 *
 * <p>These constants ship with the launcher. A fetched manifest must declare
 * exactly {@link #namespaceId()} and must verify against one of
 * {@link #minisignKeys()}; anything else is rejected by the SDK, which is what
 * makes the protocol's signature check meaningful rather than decorative.
 *
 * <p>Instances are immutable, so one provider can safely be shared between
 * clients. The provider values are copied into the client configuration when
 * the client opens, so nothing is retained natively.
 */
public final class Provider {

    private final String namespaceId;
    private final List<String> urls;
    private final List<String> minisignKeys;
    private final boolean allowLegacySignatures;

    /**
     * Builds a provider.
     *
     * @param namespaceId   the namespace every manifest must declare, e.g.
     *                      {@code "minecraft"}
     * @param urls          ordered manifest base URLs; any one may fail over
     * @param minisignKeys  Base64 minisign public keys ({@code "RW..."}), any
     *                      one of which may sign the manifest
     * @throws IllegalArgumentException when a field is missing, because the SDK
     *         would reject such a provider at {@code create()} time anyway and
     *         failing at construction says which field was forgotten
     */
    public Provider(String namespaceId, List<String> urls, List<String> minisignKeys) {
        this(namespaceId, urls, minisignKeys, false);
    }

    /**
     * Builds a provider that may also accept legacy signatures.
     *
     * @param namespaceId          the namespace every manifest must declare,
     *                             e.g. {@code "minecraft"}
     * @param urls                 ordered manifest base URLs; any one may fail
     *                             over
     * @param minisignKeys         Base64 minisign public keys ({@code "RW..."}),
     *                             any one of which may sign the manifest
     * @param allowLegacySignatures when true, a manifest signed with the legacy
     *                             scheme is accepted as well; leave it false
     *                             unless a publisher still has old clients in
     *                             the field, because the legacy scheme is weaker
     * @throws IllegalArgumentException when a field is missing
     */
    public Provider(String namespaceId, List<String> urls, List<String> minisignKeys,
                    boolean allowLegacySignatures) {
        this.namespaceId = requireText(namespaceId, "namespaceId");
        this.urls = requireNonEmpty(urls, "urls");
        this.minisignKeys = requireNonEmpty(minisignKeys, "minisignKeys");
        this.allowLegacySignatures = allowLegacySignatures;
    }

    /**
     * The provider for the official Minecraft namespace.
     *
     * <p>Mirrors {@code nodestone::Provider::minecraft()} exactly; keep the two
     * in sync, since a key rotation must ship in both.
     */
    public static Provider minecraft() {
        return official("minecraft");
    }

    /**
     * The provider for the official Fabric namespace ({@code modloader_fabric}).
     *
     * <p>Mirrors {@code nodestone::Provider::modloader_fabric()}.
     */
    public static Provider modloaderFabric() {
        return official("modloader_fabric");
    }

    /**
     * The provider for the official Forge namespace ({@code modloader_forge}).
     *
     * <p>Mirrors {@code nodestone::Provider::modloader_forge()}.
     */
    public static Provider modloaderForge() {
        return official("modloader_forge");
    }

    /**
     * The provider for the official NeoForge namespace
     * ({@code modloader_neoforge}).
     *
     * <p>Mirrors {@code nodestone::Provider::modloader_neoforge()}.
     */
    public static Provider modloaderNeoforge() {
        return official("modloader_neoforge");
    }

    private static Provider official(String namespaceId) {
        return new Provider(namespaceId,
                Collections.singletonList("https://compass.nodest.one"),
                Collections.singletonList("RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk"));
    }

    /** A builder, for providers that are not the Minecraft one. */
    public static Builder builder() {
        return new Builder();
    }

    /** The manifest namespace to use. */
    public String namespaceId() {
        return namespaceId;
    }

    /** Ordered manifest base URLs. */
    public List<String> urls() {
        return urls;
    }

    /** Base64 minisign public keys. */
    public List<String> minisignKeys() {
        return minisignKeys;
    }

    /**
     * Whether this provider also accepts manifests signed with the legacy
     * scheme.
     *
     * <p>False for everything that does not explicitly opt in, which keeps the
     * stronger signature check in force by default.
     */
    public boolean allowLegacySignatures() {
        return allowLegacySignatures;
    }

    /** The JSON object used in the client config and the {@code add_provider} op. */
    String toJson() {
        return "{\"namespace\":" + Json.quote(namespaceId)
                + ",\"urls\":" + Json.array(urls)
                + ",\"keys\":" + Json.array(minisignKeys)
                + ",\"allow_legacy_signatures\":" + allowLegacySignatures + "}";
    }

    @Override
    public String toString() {
        return "Provider[" + namespaceId + ", urls=" + urls + ", keys=" + minisignKeys.size() + "]";
    }

    private static String requireText(String value, String field) {
        if (value == null || value.trim().isEmpty()) {
            throw new IllegalArgumentException("provider." + field + " must not be empty");
        }
        return value;
    }

    private static List<String> requireNonEmpty(List<String> values, String field) {
        if (values == null || values.isEmpty()) {
            throw new IllegalArgumentException("provider." + field + " must not be empty");
        }
        List<String> copy = new ArrayList<>(values.size());
        for (String value : values) {
            if (value != null && !value.isEmpty()) {
                copy.add(value);
            }
        }
        if (copy.isEmpty()) {
            throw new IllegalArgumentException("provider." + field + " contains no usable value");
        }
        return Collections.unmodifiableList(copy);
    }

    /** Mutable helper; {@link #build()} validates the same way the constructor does. */
    public static final class Builder {

        private String namespaceId;
        private final List<String> urls = new ArrayList<>();
        private final List<String> minisignKeys = new ArrayList<>();
        private boolean allowLegacySignatures;

        private Builder() {
        }

        public Builder namespaceId(String namespaceId) {
            this.namespaceId = namespaceId;
            return this;
        }

        public Builder url(String url) {
            this.urls.add(Objects.requireNonNull(url, "url"));
            return this;
        }

        public Builder urls(List<String> urls) {
            this.urls.addAll(Objects.requireNonNull(urls, "urls"));
            return this;
        }

        public Builder minisignKey(String key) {
            this.minisignKeys.add(Objects.requireNonNull(key, "key"));
            return this;
        }

        public Builder minisignKeys(List<String> keys) {
            this.minisignKeys.addAll(Objects.requireNonNull(keys, "keys"));
            return this;
        }

        /** Accept legacy-scheme signatures from this provider as well. */
        public Builder allowLegacySignatures(boolean allow) {
            this.allowLegacySignatures = allow;
            return this;
        }

        public Provider build() {
            return new Provider(namespaceId, urls, minisignKeys, allowLegacySignatures);
        }
    }
}
