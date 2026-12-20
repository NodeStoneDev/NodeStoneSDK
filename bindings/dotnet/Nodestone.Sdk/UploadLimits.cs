/*
 * Nodestone Client SDK — .NET binding: the upload budget.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

using System;

namespace Nodestone
{
    /// <summary>
    /// Caps on what this client is allowed to upload.
    /// </summary>
    /// <remarks>
    /// <para>
    /// Upload budgets travel as the <c>upload_limits</c> JSON object with
    /// <c>rate_limit</c> and <c>daily_limit</c> fields, both signed 64-bit byte
    /// counts where 0 means unlimited.
    /// </para>
    /// <para>
    /// Seeding is on by default — a client that downloads a torrent keeps
    /// uploading it. That is the point of the protocol, but it is not always what
    /// the user expects from a launcher on a metered connection, so both a rate
    /// ceiling and a daily byte ceiling can be imposed. Neither ever removes a
    /// torrent or its files: they only stop the uploading.
    /// </para>
    /// <para>
    /// It is a struct rather than a class so that passing it to
    /// <see cref="NodestoneClient.SetUploadLimits"/> cannot fail on a null
    /// reference, and so that a "no limits" value cannot be expressed
    /// ambiguously. Use <see cref="Unlimited"/> rather than
    /// <c>default(UploadLimits)</c> when the intent is "no budget" — they are
    /// equal, but only one says so.
    /// </para>
    /// </remarks>
    public readonly struct UploadLimits : IEquatable<UploadLimits>
    {
        /// <summary>Creates a budget.</summary>
        /// <param name="rateLimit">
        /// Ceiling on upload throughput in bytes per second, applied across all
        /// torrents. 0 = unlimited.
        /// </param>
        /// <param name="dailyLimit">
        /// Ceiling on payload bytes uploaded per calendar day, summed from 00:00
        /// UTC and persisted across restarts. 0 = unlimited.
        /// </param>
        /// <exception cref="ArgumentOutOfRangeException">
        /// Either value is negative. Negative input is rejected here rather than
        /// in the native call so the mistake surfaces with the caller's stack.
        /// </exception>
        public UploadLimits(long rateLimit, long dailyLimit)
        {
            if (rateLimit < 0)
                throw new ArgumentOutOfRangeException(
                    nameof(rateLimit), rateLimit, "The rate limit must not be negative; use 0 for unlimited.");
            if (dailyLimit < 0)
                throw new ArgumentOutOfRangeException(
                    nameof(dailyLimit), dailyLimit, "The daily limit must not be negative; use 0 for unlimited.");

            RateLimit = rateLimit;
            DailyLimit = dailyLimit;
        }

        /// <summary>Upload throughput ceiling in bytes per second; 0 = unlimited.</summary>
        public long RateLimit { get; }

        /// <summary>
        /// Payload bytes allowed per UTC day; 0 = unlimited. The counter behind it
        /// is what <see cref="NodestoneClient.UploadedToday"/> reports and what
        /// <see cref="NodestoneClient.RemainingDailyUpload"/> subtracts from.
        /// </summary>
        public long DailyLimit { get; }

        /// <summary>No cap on either dimension.</summary>
        public static UploadLimits Unlimited => new UploadLimits(0, 0);

        /// <summary>A budget with only a rate ceiling.</summary>
        /// <param name="bytesPerSecond">Ceiling in bytes per second; must not be negative.</param>
        public static UploadLimits RateOnly(long bytesPerSecond) => new UploadLimits(bytesPerSecond, 0);

        /// <summary>A budget with only a daily byte ceiling.</summary>
        /// <param name="bytesPerDay">Ceiling in bytes per UTC day; must not be negative.</param>
        public static UploadLimits DailyOnly(long bytesPerDay) => new UploadLimits(0, bytesPerDay);

        /// <summary>True when neither dimension is capped.</summary>
        public bool IsUnlimited => RateLimit == 0 && DailyLimit == 0;

        /// <summary>Value equality, so budgets can be compared and used as keys.</summary>
        /// <param name="other">The budget to compare against.</param>
        public bool Equals(UploadLimits other) =>
            RateLimit == other.RateLimit && DailyLimit == other.DailyLimit;

        /// <summary>Value equality against an arbitrary object.</summary>
        /// <param name="obj">The object to compare against.</param>
        public override bool Equals(object? obj) => obj is UploadLimits other && Equals(other);

        /// <summary>Hash code consistent with <see cref="Equals(UploadLimits)"/>.</summary>
        public override int GetHashCode()
        {
            unchecked
            {
                return (RateLimit.GetHashCode() * 397) ^ DailyLimit.GetHashCode();
            }
        }

        /// <summary>Two budgets are equal when both dimensions are equal.</summary>
        /// <param name="left">Left operand.</param>
        /// <param name="right">Right operand.</param>
        public static bool operator ==(UploadLimits left, UploadLimits right) => left.Equals(right);

        /// <summary>Two budgets differ when either dimension differs.</summary>
        /// <param name="left">Left operand.</param>
        /// <param name="right">Right operand.</param>
        public static bool operator !=(UploadLimits left, UploadLimits right) => !left.Equals(right);

        /// <summary>Human-readable form, for logs and test output.</summary>
        public override string ToString()
        {
            if (IsUnlimited) return "UploadLimits(unlimited)";

            string rate = RateLimit == 0 ? "unlimited" : RateLimit + " B/s";
            string daily = DailyLimit == 0 ? "unlimited" : DailyLimit + " B/day";
            return "UploadLimits(rate=" + rate + ", daily=" + daily + ")";
        }
    }
}
