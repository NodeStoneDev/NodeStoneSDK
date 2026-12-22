/*
 * Nodestone Client SDK — .NET binding: batch download request entry.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

using System;

namespace Nodestone
{
    /// <summary>One entry of a batch download request.</summary>
    /// <remarks>Serialized as one entry of the <c>requests</c> array in a batch download operation.</remarks>
    public sealed class FileRequest
    {
        /// <summary>Creates a request.</summary>
        /// <param name="nsfidOrUrl">An NSFID or an origin URL; both are accepted.</param>
        /// <param name="targetPath">Absolute destination, or null to derive it from the URL path.</param>
        /// <exception cref="ArgumentNullException"><paramref name="nsfidOrUrl"/> is null.</exception>
        public FileRequest(string nsfidOrUrl, string? targetPath = null)
        {
            if (nsfidOrUrl == null) throw new ArgumentNullException(nameof(nsfidOrUrl));
            NsfidOrUrl = nsfidOrUrl;
            TargetPath = targetPath;
        }

        /// <summary>An NSFID or an origin URL; both are accepted.</summary>
        public string NsfidOrUrl { get; }

        /// <summary>
        /// Absolute destination, or null to derive it from the URL path below the
        /// origin host.
        /// </summary>
        public string? TargetPath { get; }
    }
}
