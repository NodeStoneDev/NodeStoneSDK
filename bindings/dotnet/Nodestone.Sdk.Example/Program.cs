// Nodestone Client SDK — .NET binding minimal example.
// Copyright (c) Nodestone contributors
// SPDX-License-Identifier: Apache-2.0
//
// Downloads one file and prints what came back. Swap the URL for any file the
// configured provider knows about, or pass several FileRequests at once.

using System;
using System.Collections.Generic;
using System.IO;
using Nodestone;

string cacheDir = Path.Combine(Directory.GetCurrentDirectory(), "cache");
string downloadDir = Path.Combine(Directory.GetCurrentDirectory(), "downloads");
Directory.CreateDirectory(cacheDir);
Directory.CreateDirectory(downloadDir);

const string url = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";

using NodestoneClient client = NodestoneClient.Create(
    Provider.Minecraft(),
    cacheDir,
    downloadDir,
    new NodestoneOptions
    {
        MaxWebSeedConnections = 64,
        EnableLsd = true,
        UploadPolicy = new UploadPolicy
        {
            SeedOnMetered = false,
            UploadWhileDownloading = false,
            DetectNetworkCost = true
        }
    });

BatchResult batch = client.DownloadFiles(
    new[] { new FileRequest(url) },
    (sender, e) =>
    {
        Console.WriteLine($"{e.Progress.FilesDone}/{e.Progress.FilesTotal}  {e.Progress.Fraction:P0}");
        return true; // return false to abort the batch
    });

foreach (FileResult file in batch.Files)
{
    Console.WriteLine($"{file.Nsfid} -> {file.LocalPath}");
}

foreach (KeyValuePair<string, ErrorCode> failure in batch.Failures)
{
    Console.WriteLine($"failed {failure.Key}: {failure.Value}");
}

return batch.HasFailures ? 1 : 0;
