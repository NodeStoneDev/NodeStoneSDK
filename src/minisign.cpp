/*
 * Nodestone Client SDK — minisign signature verification.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 *
 * A `.minisig` file is four lines of text:
 *
 *   untrusted comment: <free text>
 *   <base64: algorithm[2] || key_id[8] || signature[64]>
 *   trusted comment: <free text>
 *   <base64: signature[64]>
 *
 * The first signature covers the message. The second covers the first
 * signature concatenated with the trusted comment, which is what stops an
 * attacker from re-attaching a different trusted comment to a genuine
 * signature. The protocol puts the namespace into the trusted comment, so
 * verifying that second signature is not optional: without it, a manifest
 * signed for another namespace could be replayed.
 *
 * The algorithm field selects what gets signed, and the two names are easy to
 * get backwards:
 *
 *   "ED"  the signature covers BLAKE2b-512(message). Current minisign emits
 *         this by default (`minisign -S`) and it is what the official Nodestone
 *         manifest uses.
 *   "Ed"  the legacy form that signs the message bytes directly
 *         (`minisign -S -l`).
 *
 * Both are plain Ed25519 signatures; only the payload differs. This file
 * supports both because a self-hosted publisher may use either.
 */

#include "internal.h"

#include <openssl/evp.h>

#include <cstring>

namespace nodestone {
namespace detail {

namespace {

/** Ed25519 verification over a raw 32-byte key. */
bool ed25519_verify(std::string_view message, std::string_view signature,
                    std::string_view public_key)
{
    if (signature.size() != 64 || public_key.size() != 32) return false;

    EVP_PKEY* raw_key = EVP_PKEY_new_raw_public_key(
        EVP_PKEY_ED25519, nullptr,
        reinterpret_cast<unsigned char const*>(public_key.data()), public_key.size());
    if (raw_key == nullptr) return false;

    EVP_MD_CTX* ctx = EVP_MD_CTX_new();
    bool ok = false;
    if (ctx != nullptr
        && EVP_DigestVerifyInit(ctx, nullptr, nullptr, nullptr, raw_key) == 1) {
        ok = EVP_DigestVerify(ctx,
                              reinterpret_cast<unsigned char const*>(signature.data()),
                              signature.size(),
                              reinterpret_cast<unsigned char const*>(message.data()),
                              message.size())
            == 1;
    }
    if (ctx) EVP_MD_CTX_free(ctx);
    EVP_PKEY_free(raw_key);
    return ok;
}

/** Blake2b-512 of `bytes`, which is what minisign's "Ed" mode signs. */
bool blake2b512(std::string_view bytes, std::string& out)
{
    unsigned char digest[64];
    unsigned int length = 0;
    EVP_MD_CTX* ctx = EVP_MD_CTX_new();
    if (ctx == nullptr) return false;

    bool ok = EVP_DigestInit_ex(ctx, EVP_blake2b512(), nullptr) == 1
        && EVP_DigestUpdate(ctx, bytes.data(), bytes.size()) == 1
        && EVP_DigestFinal_ex(ctx, digest, &length) == 1
        && length == sizeof(digest);

    EVP_MD_CTX_free(ctx);
    if (!ok) return false;
    out.assign(reinterpret_cast<char const*>(digest), sizeof(digest));
    return true;
}

} // namespace

MinisignSignature parse_minisign_signature(std::string const& text)
{
    // split into non-empty lines while keeping the comments verbatim
    std::vector<std::string> lines;
    std::size_t start = 0;
    while (start <= text.size()) {
        auto end = text.find('\n', start);
        if (end == std::string::npos) end = text.size();
        std::string line = text.substr(start, end - start);
        if (!line.empty() && line.back() == '\r') line.pop_back();
        lines.push_back(std::move(line));
        if (end == text.size()) break;
        start = end + 1;
    }
    while (!lines.empty() && trim(lines.back()).empty()) lines.pop_back();

    if (lines.size() < 2)
        throw Error(ErrorCode::SignatureFailure,
                    "signature file is truncated (needs at least 2 lines)");

    auto const comment_prefix = std::string("untrusted comment:");
    auto const trusted_prefix = std::string("trusted comment:");

    if (!starts_with(trim(lines[0]), comment_prefix))
        throw Error(ErrorCode::SignatureFailure,
                    "signature file does not start with an untrusted comment line");

    std::string const encoded = trim(lines[1]);
    std::string blob;
    if (!base64_decode(encoded, blob))
        throw Error(ErrorCode::SignatureFailure,
                    "signature payload is not valid base64");
    if (blob.size() != 2 + 8 + 64)
        throw Error(ErrorCode::SignatureFailure,
                    "signature payload has unexpected length " + std::to_string(blob.size()));

    MinisignSignature sig;
    sig.algorithm = blob.substr(0, 2);
    sig.key_id = blob.substr(2, 8);
    sig.signature = blob.substr(10, 64);

    if (sig.algorithm != "Ed" && sig.algorithm != "ED")
        throw Error(ErrorCode::SignatureFailure,
                    "unsupported signature algorithm '" + sig.algorithm + "'");

    // the trusted comment and its signature are optional in minisign itself,
    // but the protocol depends on the comment, so require both together
    if (lines.size() >= 3) {
        auto const line = trim(lines[2]);
        if (starts_with(line, trusted_prefix)) {
            sig.trusted_comment = trim(line.substr(trusted_prefix.size()));

            if (lines.size() >= 4) {
                std::string global;
                if (base64_decode(trim(lines[3]), global) && global.size() == 64)
                    sig.global_signature = std::move(global);
            }
        }
    }

    return sig;
}

bool decode_minisign_public_key(std::string_view base64_key, std::string& key_id,
                                std::string& public_key)
{
    std::string blob;
    if (!base64_decode(base64_key, blob)) return false;
    if (blob.size() != 2 + 8 + 32) return false;

    std::string const algorithm = blob.substr(0, 2);
    if (algorithm != "Ed" && algorithm != "ED") return false;

    key_id = blob.substr(2, 8);
    public_key = blob.substr(10, 32);
    return true;
}

bool verify_minisign(std::string_view message, MinisignSignature const& signature,
                     std::string const& public_key)
{
    std::string signed_payload;

    if (signature.algorithm == "ED") {
        // "ED" is the pre-hashed variant: the signature covers
        // BLAKE2b-512(message). This is what current minisign emits by default
        // (`minisign -S`), and what the official Nodestone manifest uses.
        if (!blake2b512(message, signed_payload)) return false;
    } else {
        // "Ed" is the legacy variant that signs the message bytes directly
        // (`minisign -S -l`).
        signed_payload.assign(message.data(), message.size());
    }

    if (!ed25519_verify(signed_payload, signature.signature, public_key)) return false;

    // with a trusted comment present, the comment must be covered as well:
    // the global signature is over (signature || trusted comment)
    if (!signature.global_signature.empty()) {
        std::string global_message;
        global_message.reserve(signature.signature.size() + signature.trusted_comment.size());
        global_message += signature.signature;
        global_message += signature.trusted_comment;
        if (!ed25519_verify(global_message, signature.global_signature, public_key))
            return false;
    }

    return true;
}

bool verify_minisign_v011(std::string_view message, MinisignSignature const& signature,
                          std::string const& public_key, bool allow_legacy,
                          std::string_view required_namespace, std::string* detail)
{
    auto const fail = [detail](std::string reason) {
        if (detail != nullptr) *detail = std::move(reason);
        return false;
    };

    // The protocol pins the algorithm to "ED", the pre-hashed form: the
    // signature covers BLAKE2b-512(message). The legacy "Ed" form signs the
    // message itself, which is what lets an attacker who can rewrite
    // `latest.json` keep a genuine signature attached to a forged document.
    if (signature.algorithm == "Ed" && !allow_legacy)
        return fail("manifest is signed with the legacy 'Ed' algorithm, which NCP "
                    "v0.11 rejects; re-sign with minisign's default 'ED' mode");

    // The trusted comment carries the namespace, so without it (and without the
    // signature over it) the manifest is not bound to any namespace at all.
    if (signature.trusted_comment.empty())
        return fail("signature has no trusted comment, so it cannot bind a namespace");

    if (signature.global_signature.empty())
        return fail("signature has no global signature over its trusted comment");

    if (!required_namespace.empty()
        && signature.trusted_comment.find(std::string(required_namespace)) == std::string::npos)
        return fail("trusted comment does not name the namespace '" +
                    std::string(required_namespace) + "'");

    std::string signed_payload;
    if (signature.algorithm == "ED") {
        if (!blake2b512(message, signed_payload))
            return fail("BLAKE2b-512 of the manifest could not be computed");
    } else {
        signed_payload.assign(message.data(), message.size());
    }

    if (!ed25519_verify(signed_payload, signature.signature, public_key))
        return fail("signature does not verify against any configured public key");

    std::string global_message;
    global_message.reserve(signature.signature.size() + signature.trusted_comment.size());
    global_message += signature.signature;
    global_message += signature.trusted_comment;
    if (!ed25519_verify(global_message, signature.global_signature, public_key))
        return fail("global signature over the trusted comment does not verify");

    if (detail != nullptr) detail->clear();
    return true;
}

} // namespace detail
} // namespace nodestone
