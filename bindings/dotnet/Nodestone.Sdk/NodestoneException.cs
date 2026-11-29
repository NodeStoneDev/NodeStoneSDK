/*
 * Nodestone Client SDK — .NET binding: the exception type.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

using System;

namespace Nodestone
{
    /// <summary>
    /// The failure detail the SDK reports for any call that does not return
    /// <see cref="ErrorCode.Ok"/>. Mirrors the C++ <c>nodestone::Error</c> and
    /// the C ABI's <c>NodestoneError</c> struct.
    /// </summary>
    /// <remarks>
    /// <see cref="NodestoneException.OrigUrl"/> and <see cref="NodestoneException.Nsfid"/>
    /// are only meaningful for <see cref="ErrorCode.NotFound"/> and the torrent
    /// failures. <see cref="NodestoneException.LocalRevision"/> is -1 when the
    /// revision was unknown.
    /// </remarks>
    public sealed class NodestoneException : Exception
    {
        /// <summary>Creates an exception carrying the SDK's failure detail.</summary>
        /// <param name="code">The stable SDK error code.</param>
        /// <param name="message">The SDK's human-readable detail.</param>
        /// <param name="origUrl">The Mojang-original URL this failure refers to, or an empty string.</param>
        /// <param name="nsfid">The NSFID that could not be resolved, or an empty string.</param>
        /// <param name="localRevision">The manifest revision at the time of failure, or -1.</param>
        public NodestoneException(
            ErrorCode code,
            string message,
            string origUrl = "",
            string nsfid = "",
            long localRevision = -1)
            : base(string.IsNullOrEmpty(message) ? code.ToString() : message)
        {
            Code = code;
            OrigUrl = origUrl ?? string.Empty;
            Nsfid = nsfid ?? string.Empty;
            LocalRevision = localRevision;
        }

        /// <summary>The stable SDK error code this failure carries.</summary>
        public ErrorCode Code { get; }

        /// <summary>The Mojang-original URL this NSFID stands for, if known.</summary>
        public string OrigUrl { get; }

        /// <summary>The NSFID that could not be resolved, if applicable.</summary>
        public string Nsfid { get; }

        /// <summary>The manifest revision the SDK had at the time of failure, or -1.</summary>
        public long LocalRevision { get; }
    }
}
