/*
 * Nodestone Client SDK — .NET binding: error exception.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

using System;
using System.Collections.Generic;

namespace Nodestone
{
    /// <summary>An error reported by the native Nodestone SDK.</summary>
    public sealed class NodestoneException : Exception
    {
        /// <summary>Creates an exception with an explicit code and message.</summary>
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
            Phase = "unknown";
            Retryable = false;
        }

        /// <summary>The stable SDK error code this failure carries.</summary>
        public ErrorCode Code { get; }

        /// <summary>The origin URL associated with the failure, or an empty string.</summary>
        public string OrigUrl { get; }

        /// <summary>The NSFID that could not be resolved, or an empty string.</summary>
        public string Nsfid { get; }

        /// <summary>
        /// The manifest revision at the time of failure, or -1 when the failure
        /// does not carry one. C ABI 5 error objects do not include a revision,
        /// so exceptions raised from ABI 5 calls leave this at -1.
        /// </summary>
        public long LocalRevision { get; }

        /// <summary>Failure phase ("parse", "http", "io", "engine", "verify" or "unknown").</summary>
        public string Phase { get; private set; }

        /// <summary>Whether the native core considers the failed operation retryable.</summary>
        public bool Retryable { get; private set; }

        internal static NodestoneException FromErrorJson(string json)
        {
            Dictionary<string, object?> obj;
            try
            {
                obj = Json.ParseObject(json);
            }
            catch (Exception)
            {
                return new NodestoneException(ErrorCode.Internal, "Native library returned an unreadable error object.");
            }

            ErrorCode code = ErrorCode.Internal;
            if (obj.ContainsKey("code"))
            {
                long numeric = Json.GetInt64(obj, "code");
                ErrorCode parsed = (ErrorCode)numeric;
                if (Enum.IsDefined(typeof(ErrorCode), parsed)) code = parsed;
            }
            string message = Json.GetStringOrEmpty(obj, "message");
            if (string.IsNullOrEmpty(message)) message = Json.GetStringOrEmpty(obj, "code_name");
            string origUrl = Json.GetStringOrEmpty(obj, "orig_url");
            string nsfid = Json.GetStringOrEmpty(obj, "nsfid");
            long localRevision = obj.ContainsKey("local_revision")
                ? Json.GetInt64(obj, "local_revision")
                : -1;
            NodestoneException exception = new NodestoneException(code, message, origUrl, nsfid, localRevision);
            exception.Phase = Json.GetStringOrEmpty(obj, "phase");
            if (string.IsNullOrEmpty(exception.Phase)) exception.Phase = "unknown";
            if (obj.ContainsKey("retryable")) exception.Retryable = Json.GetBool(obj, "retryable");
            return exception;
        }
    }
}
