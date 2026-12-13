/*
 * Nodestone Client SDK
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

#ifndef NODESTONE_DEFAULTS_H
#define NODESTONE_DEFAULTS_H

/*
 * The built-in endpoints.
 *
 * Every URL the SDK would otherwise hardcode lives here, once. The point is not
 * to make the endpoints configurable -- they already are, through
 * `Provider::urls` and `ClientOptions::metadata_base_url` -- but to stop the
 * same literal from being restated in four places (`src/client.cpp`, the Java
 * binding, the .NET binding and the docs), where the first one to be updated
 * silently wins and the rest drift.
 *
 * These are defaults, not policy: a launcher that ships its own publisher, or a
 * deployment that mirrors Minecraft metadata, passes its own values and never
 * reads these. The C ABI exposes them as `nodestone_default_compass_url()` so
 * that a binding can obtain the string from the SDK rather than restating it.
 *
 * Changing one of these is a behaviour change for every deployment that relies
 * on the default, so treat an edit here as a release note.
 */

namespace nodestone {
namespace defaults {

/**
 * The manifest source a launcher gets when it calls `Provider::minecraft()`
 * without overriding anything.
 *
 * The SDK appends "/v011/<namespace>/latest.json" to this value, so it must be
 * a base URL with no trailing slash and no path of its own.
 */
inline constexpr char kCompassSourceUrl[] = "https://compass.nodest.one";

/**
 * Mojang's version metadata host.
 *
 * Used to fetch `<base>/v2/packages/...`-style version documents, the asset
 * index and the per-version `.json` for extra verification and for
 * `Client::seedVersion()`. Not used for downloading game files: those URLs come
 * from the version document itself.
 */
inline constexpr char kMojangMetadataBaseUrl[] = "https://piston-meta.mojang.com";

/** The BMCLAPI mirror of `kMojangMetadataBaseUrl`. */
inline constexpr char kBmclapiMetadataBaseUrl[] = "https://bmclapi2.bangbang93.com";

/** Host serving library JARs; the path after it is the library's Maven path. */
inline constexpr char kMojangLibrariesHost[] = "libraries.minecraft.net";

/** Host serving asset objects; the path after it is `<sha1[0:2]>/<sha1>`. */
inline constexpr char kMojangResourcesHost[] = "resources.download.minecraft.net";

/** Host serving the client/server JARs named by a version document. */
inline constexpr char kMojangClientHost[] = "piston-data.mojang.com";

} // namespace defaults
} // namespace nodestone

#endif // NODESTONE_DEFAULTS_H
