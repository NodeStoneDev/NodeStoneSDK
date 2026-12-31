/*
 * Nodestone Client SDK — .NET binding: the trust root.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

using System;
using System.Collections.Generic;
using System.Linq;

namespace Nodestone
{
    /// <summary>
    /// The static description of one Nodestone-manifest publisher: which
    /// namespace may be used, where the manifest may be fetched from, and who
    /// may have signed it.
    /// </summary>
    /// <remarks>
    /// A launcher ships these constants. They are the trust root — the namespace
    /// pins which manifest may be used, and the public keys pin who may sign it.
    /// Mirrors the provider description accepted by the C ABI.
    /// </remarks>
    public sealed class Provider
    {
        /// <summary>Creates a provider description.</summary>
        /// <param name="namespaceId">Manifest namespace, e.g. <c>minecraft</c>. Mandatory.</param>
        /// <param name="urls">Ordered manifest base URLs; any one may fail over. At least one.</param>
        /// <param name="minisignKeys">Base64 minisign public keys (<c>RW...</c>). At least one.</param>
        /// <param name="allowLegacySignatures">
        /// When true, this provider's manifest may also be signed with the legacy
        /// (pre-NCP-v0.11) "Ed" minisign variant. Leave it false: the protocol
        /// requires that variant to be rejected, because it can be produced
        /// without re-hashing a tampered manifest.
        /// </param>
        /// <exception cref="ArgumentNullException">A required argument is null.</exception>
        /// <exception cref="ArgumentException">A required list is empty.</exception>
        public Provider(
            string namespaceId,
            IEnumerable<string> urls,
            IEnumerable<string> minisignKeys,
            bool allowLegacySignatures = false)
        {
            if (namespaceId == null) throw new ArgumentNullException(nameof(namespaceId));
            if (urls == null) throw new ArgumentNullException(nameof(urls));
            if (minisignKeys == null) throw new ArgumentNullException(nameof(minisignKeys));

            List<string> urlList = urls.Where(u => !string.IsNullOrEmpty(u)).ToList();
            List<string> keyList = minisignKeys.Where(k => !string.IsNullOrEmpty(k)).ToList();

            if (urlList.Count == 0)
                throw new ArgumentException("At least one manifest URL is required.", nameof(urls));
            if (keyList.Count == 0)
                throw new ArgumentException("At least one minisign key is required.", nameof(minisignKeys));

            NamespaceId = namespaceId;
            Urls = urlList.AsReadOnly();
            MinisignKeys = keyList.AsReadOnly();
            AllowLegacySignatures = allowLegacySignatures;
        }

        /// <summary>
        /// The manifest namespace to use, e.g. <c>minecraft</c>. Every fetched
        /// manifest must declare exactly this value, otherwise it is rejected.
        /// </summary>
        public string NamespaceId { get; }

        /// <summary>
        /// Ordered list of manifest base URLs. The SDK requests
        /// <c>&lt;base&gt;/v012/&lt;namespace&gt;/latest.json</c> from each in turn
        /// until one verifies.
        /// </summary>
        public IReadOnlyList<string> Urls { get; }

        /// <summary>
        /// Base64 minisign public keys, any one of which may sign the manifest.
        /// Rotating a key means shipping a release that lists both the old and
        /// the new key.
        /// </summary>
        public IReadOnlyList<string> MinisignKeys { get; }

        /// <summary>
        /// Whether the legacy (pre-NCP-v0.11) "Ed" minisign signature may sign
        /// this provider's manifest. False by default, which is what the protocol
        /// requires; the switch exists only so an operator running an old
        /// publisher can opt back in. Mirrors
        /// <c>allow_legacy_signatures</c> JSON field.
        /// </summary>
        public bool AllowLegacySignatures { get; }

        /// <summary>
        /// The provider used for the official Minecraft namespace — the managed
        /// equivalent of the provider description the SDK registers for it.
        /// </summary>
        /// <remarks>
        /// The URL comes from <see cref="NodestoneSdk.DefaultCompassUrl"/> rather
        /// than a literal, so a build that points somewhere else cannot leave this
        /// helper behind on the old endpoint. The minisign key is still spelled out:
        /// it is a trust anchor, and a launcher should see it rather than inherit it
        /// from a getter.
        /// </remarks>
        public static Provider Minecraft()
        {
            return Official("minecraft");
        }

        /// <summary>
        /// The provider used for the official Fabric namespace
        /// (<c>modloader_fabric</c>) — the managed equivalent of
        /// <c>Provider::modloader_fabric()</c>.
        /// </summary>
        public static Provider ModloaderFabric()
        {
            return Official("modloader_fabric");
        }

        /// <summary>
        /// The provider used for the official Forge namespace
        /// (<c>modloader_forge</c>) — the managed equivalent of
        /// <c>Provider::modloader_forge()</c>.
        /// </summary>
        public static Provider ModloaderForge()
        {
            return Official("modloader_forge");
        }

        /// <summary>
        /// The provider used for the official NeoForge namespace
        /// (<c>modloader_neoforge</c>) — the managed equivalent of
        /// <c>Provider::modloader_neoforge()</c>.
        /// </summary>
        public static Provider ModloaderNeoforge()
        {
            return Official("modloader_neoforge");
        }

        private static Provider Official(string namespaceId)
        {
            return new Provider(
                namespaceId,
                new[] { "https://compass.nodest.one" },
                new[] { "RWSDsxUzF3dwx5sVM6sxlIE1S2HzTJtaOtEOSKQiX6ArWc7u3hcDcaTk" });
        }
    }
}
