/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk;

/**
 * One entry of {@link NodestoneClient#listTorrents()}, decoded from a
 * {@code torrents} item in the {@code list_torrents} JSON result.
 *
 * <p>A listing is deliberately thinner than {@link TorrentMeta}: the SDK reads
 * it straight out of the verified manifest without expanding the file tree or
 * opening the .torrent, so it is cheap enough to enumerate everything the
 * manifest publishes. That is also why {@link #totalSize()} may be
 * {@code -1} — the size is only known once a torrent has been expanded, which
 * {@link NodestoneClient#getTorrent(String)} does.
 */
public final class TorrentListing {

    private final String namespace;
    private final String torrenthash;
    private final String name;
    private final String deliveryKind;
    private final String torrentUrl;
    private final String magnet;
    private final long totalSize;

    public TorrentListing(String namespace, String torrenthash, String name, String deliveryKind,
                          String torrentUrl, String magnet, long totalSize) {
        this.namespace = namespace == null ? "" : namespace;
        this.torrenthash = torrenthash == null ? "" : torrenthash;
        this.name = name == null ? "" : name;
        this.deliveryKind = deliveryKind == null ? "" : deliveryKind;
        this.torrentUrl = torrentUrl == null ? "" : torrentUrl;
        this.magnet = magnet == null ? "" : magnet;
        this.totalSize = totalSize;
    }

    public TorrentListing(String torrenthash, String name, String deliveryKind, String torrentUrl,
                          String magnet, long totalSize) {
        this("", torrenthash, name, deliveryKind, torrentUrl, magnet, totalSize);
    }

    /**
     * The provider namespace that published the torrent, e.g. {@code "minecraft"}
     * or {@code "modloader_fabric"}; empty when the listing was built without one.
     */
    public String namespace() {
        return namespace;
    }

    /** 64 lowercase hex characters: the BitTorrent v2 info-hash. */
    public String torrentHash() {
        return torrenthash;
    }

    /** The magnet's display name ({@code dn}), or an empty string. */
    public String name() {
        return name;
    }

    /**
     * How the torrent is delivered: {@code "integrated"}, {@code "url"},
     * {@code "magnetic"} or {@code "raw_file"}.
     */
    public String deliveryKind() {
        return deliveryKind;
    }

    /** The first .torrent URL the manifest names, or an empty string. */
    public String torrentUrl() {
        return torrentUrl;
    }

    /** The magnet link, or an empty string. */
    public String magnet() {
        return magnet;
    }

    /** Payload size in bytes, or {@code -1} when the torrent is not expanded yet. */
    public long totalSize() {
        return totalSize;
    }

    @Override
    public String toString() {
        return "TorrentListing[" + namespace + ", " + torrenthash + ", " + name + ", "
                + deliveryKind + ", " + totalSize + " bytes]";
    }
}
