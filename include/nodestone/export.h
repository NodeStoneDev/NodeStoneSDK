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

/* Version of the SDK itself (not of the Compass protocol). */
#define NODESTONE_SDK_VERSION_MAJOR 0
#define NODESTONE_SDK_VERSION_MINOR 1
#define NODESTONE_SDK_VERSION_PATCH 0
#define NODESTONE_SDK_VERSION_STRING "0.1.0"

/*
 * The Compass protocol revision this SDK implements. The magic string is the
 * value required in the `filetype` field of `latest.json`, and in the URL path
 * segment the manifest is fetched from.
 */
#define NODESTONE_NCP_VERSION "v0.10"
#define NODESTONE_NCP_FILETYPE "nscl/v0.10"

#endif /* NODESTONE_EXPORT_H */
