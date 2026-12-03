/*
 * Nodestone Client SDK
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

#ifndef NODESTONE_EXPORT_H
#define NODESTONE_EXPORT_H

/*
 * Symbol visibility.
 *
 *  - Windows, shared build : dllexport while building the SDK, dllimport for
 *                            consumers.
 *  - Windows, static build : nothing (define NODESTONE_STATIC).
 *  - Everywhere else       : default visibility.
 */

#if defined(_WIN32) || defined(__CYGWIN__)
#  if defined(NODESTONE_STATIC)
#    define NS_API
#  elif defined(NODESTONE_BUILDING)
#    define NS_API __declspec(dllexport)
#  else
#    define NS_API __declspec(dllimport)
#  endif
#  define NS_LOCAL
#else
#  if defined(__GNUC__) && __GNUC__ >= 4
#    define NS_API __attribute__((visibility("default")))
#    define NS_LOCAL __attribute__((visibility("hidden")))
#  else
#    define NS_API
#    define NS_LOCAL
#  endif
#endif

/* The SDK is written in C++17. The C ABI header is C89-compatible. */
#if defined(__cplusplus)
#  define NS_EXTERN_C extern "C"
#else
#  define NS_EXTERN_C
#endif

#if defined(__cplusplus)
#  define NS_EXTERN_C_BEGIN extern "C" {
#  define NS_EXTERN_C_END }
#else
#  define NS_EXTERN_C_BEGIN
#  define NS_EXTERN_C_END
#endif

/*
 * The SDK version.
 *
 * The macros come from nodestone_version.h, which CMake generates from the
 * `project(NodestoneSDK VERSION ...)` line in the top-level CMakeLists.txt.
 * That line is the single source of truth: the generated header is installed
 * next to this one, so a consumer always sees the version the library was
 * actually built as. Nothing here may hardcode a version number again.
 *
 * The path is spelled in full because while building the SDK the generated
 * header lives in the build tree (its own directory), not next to this file.
 */
#include "nodestone/nodestone_version.h"

/*
 * The Compass protocol revision this SDK implements. The magic string is the
 * value required in the `filetype` field of `latest.json`.
 *
 * NCP v0.11 replaced the inline entry index with the `nsci` pointer, split the
 * asset containers into `torrents` and `direct_file`, and tightened NCP-URL.
 * `filetype` must therefore be `nscl/v0.11`; a bare `nscl` is still accepted on
 * the read path because every v0.10 source in the wild publishes it, and the
 * two documents are structurally distinguishable.
 */
#define NODESTONE_NCP_VERSION "v0.11"
#define NODESTONE_NCP_FILETYPE "nscl/v0.11"
#define NODESTONE_NCP_FILETYPE_LEGACY "nscl"

/*
 * The revision as it is spelled in the manifest URL path, `<base>/v011/<ns>/`.
 * It is a different string from NODESTONE_NCP_VERSION on purpose: the protocol
 * has always dropped the dot in the path segment (v0.10 was fetched from
 * `/v010/`), so deriving the path from the display version would publish a
 * path no server answers.
 */
#define NODESTONE_NCP_PATH_VERSION "v011"

#endif /* NODESTONE_EXPORT_H */
