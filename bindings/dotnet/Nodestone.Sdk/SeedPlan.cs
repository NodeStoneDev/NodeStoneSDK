/*
 * Nodestone Client SDK — .NET binding: seed plan for a cached torrent.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

using System;
using System.Collections.Generic;

namespace Nodestone
{
    /// <summary>Which local files a cached torrent would seed.</summary>
    public sealed class SeedPlan
    {
        /// <summary>One file in a <see cref="SeedPlan"/>.</summary>
        public sealed class FilePlan
        {
            public FilePlan(int fileIndex, string relPath, string expectedPath, long size,
                long actualSize, bool present)
            {
                FileIndex = fileIndex;
                RelPath = relPath ?? string.Empty;
                ExpectedPath = expectedPath ?? string.Empty;
                Size = size;
                ActualSize = actualSize;
                Present = present;
            }

            public int FileIndex { get; }
            public string RelPath { get; }
            public string ExpectedPath { get; }
            public long Size { get; }
            public long ActualSize { get; }
            public bool Present { get; }
        }

        private SeedPlan(string torrentHash, string name, string contentPath,
            IReadOnlyList<FilePlan> files, IReadOnlyList<int> missing,
            IReadOnlyList<int> sizeMismatch)
        {
            TorrentHash = torrentHash;
            Name = name;
            ContentPath = contentPath;
            Files = files;
            Missing = missing;
            SizeMismatch = sizeMismatch;
        }

        public string TorrentHash { get; }
        public string Name { get; }
        public string ContentPath { get; }
        public IReadOnlyList<FilePlan> Files { get; }
        public IReadOnlyList<int> Missing { get; }
        public IReadOnlyList<int> SizeMismatch { get; }
        public bool Complete => Missing.Count == 0 && SizeMismatch.Count == 0;

        internal static SeedPlan FromJson(Dictionary<string, object?> obj)
        {
            List<FilePlan> files = new List<FilePlan>();
            foreach (object? item in Json.ExpectArray(obj["files"], "files"))
            {
                Dictionary<string, object?> file = Json.ExpectObject(item, "file plan");
                files.Add(new FilePlan(
                    Json.GetInt32(file, "file_index"),
                    Json.GetStringOrEmpty(file, "rel_path"),
                    Json.GetStringOrEmpty(file, "expected_path"),
                    Json.GetInt64(file, "size"),
                    Json.GetInt64(file, "actual_size"),
                    Json.GetBool(file, "present")));
            }
            List<int> missing = new List<int>();
            foreach (object? item in Json.ExpectArray(obj["missing"], "missing"))
                missing.Add(checked((int)Json.ToInt64(item, "missing")));
            List<int> sizeMismatch = new List<int>();
            foreach (object? item in Json.ExpectArray(obj["size_mismatch"], "size_mismatch"))
                sizeMismatch.Add(checked((int)Json.ToInt64(item, "size_mismatch")));
            return new SeedPlan(
                Json.GetStringOrEmpty(obj, "torrenthash"),
                Json.GetStringOrEmpty(obj, "name"),
                Json.GetStringOrEmpty(obj, "content_path"),
                files.AsReadOnly(),
                missing.AsReadOnly(),
                sizeMismatch.AsReadOnly());
        }
    }
}
