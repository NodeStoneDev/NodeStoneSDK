/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 *
 * JNI glue between io.nodestone.sdk and the Nodestone C ABI.
 *
 * Design notes
 * ------------
 *  - Names are plain JNI-mangled exports (Java_io_nodestone_sdk_...), not
 *    RegisterNatives: there is exactly one native library here, so the extra
 *    wiring would only add a failure mode (a typo in a signature string) that
 *    the linker already catches for us.
 *  - Java strings are converted by hand rather than with GetStringUTFChars.
 *    The latter yields *modified* UTF-8, which encodes U+10000 and above as a
 *    surrogate pair of 3-byte sequences; the SDK converts UTF-8 to wide
 *    characters strictly, so a path containing an emoji or a rare CJK
 *    extension character would be mangled. The converters below are exact.
 *  - Every native call takes the handle as a jlong so the C struct can be
 *    rebuilt on this side; the Java object graph is never mutated reflectively.
 *  - The Java side guarantees that no call is in flight while the handle is
 *    destroyed, but callbacks are still defensive: attaching, clearing a
 *    pending Java exception and detaching are all handled.
 */

#include "nodestone/c_api.h"

#include <jni.h>

#include <cstdint>
#include <cstring>
#include <memory>
#include <mutex>
#include <string>
#include <unordered_map>
#include <utility>
#include <vector>

namespace {

// ---------------------------------------------------------------------------
// Text conversion
// ---------------------------------------------------------------------------

/** Appends one code point as UTF-8. */
void append_utf8(std::string& out, char32_t code_point)
{
    if (code_point < 0x80)
    {
        out.push_back(static_cast<char>(code_point));
    }
    else if (code_point < 0x800)
    {
        out.push_back(static_cast<char>(0xC0 | (code_point >> 6)));
        out.push_back(static_cast<char>(0x80 | (code_point & 0x3F)));
    }
    else if (code_point < 0x10000)
    {
        out.push_back(static_cast<char>(0xE0 | (code_point >> 12)));
        out.push_back(static_cast<char>(0x80 | ((code_point >> 6) & 0x3F)));
        out.push_back(static_cast<char>(0x80 | (code_point & 0x3F)));
    }
    else
    {
        out.push_back(static_cast<char>(0xF0 | (code_point >> 18)));
        out.push_back(static_cast<char>(0x80 | ((code_point >> 12) & 0x3F)));
        out.push_back(static_cast<char>(0x80 | ((code_point >> 6) & 0x3F)));
        out.push_back(static_cast<char>(0x80 | (code_point & 0x3F)));
    }
}

/** Decodes UTF-16 (Java's native form) into UTF-8, joining surrogate pairs. */
std::string utf16_to_utf8(jchar const* text, jsize length)
{
    std::string out;
    if (text == nullptr || length <= 0) return out;
    out.reserve(static_cast<std::size_t>(length));

    for (jsize i = 0; i < length; ++i)
    {
        char32_t unit = static_cast<char16_t>(text[i]);
        if (unit >= 0xD800 && unit <= 0xDBFF && i + 1 < length)
        {
            char32_t const low = static_cast<char16_t>(text[i + 1]);
            if (low >= 0xDC00 && low <= 0xDFFF)
            {
                append_utf8(out, 0x10000 + ((unit - 0xD800) << 10) + (low - 0xDC00));
                ++i;
                continue;
            }
        }
        // A lone surrogate is not representable in UTF-8; U+FFFD is the
        // conventional replacement and keeps the rest of the string usable.
        if (unit >= 0xD800 && unit <= 0xDFFF) unit = 0xFFFD;
        append_utf8(out, unit);
    }
    return out;
}

/** Decodes UTF-8 into UTF-16, emitting surrogate pairs for supplementary code points. */
std::u16string utf8_to_utf16(std::string const& text)
{
    std::u16string out;
    out.reserve(text.size());

    std::size_t i = 0;
    std::size_t const size = text.size();
    while (i < size)
    {
        unsigned char const first = static_cast<unsigned char>(text[i]);
        char32_t code_point = 0;
        std::size_t extra = 0;

        if (first < 0x80)
        {
            code_point = first;
        }
        else if ((first & 0xE0) == 0xC0)
        {
            code_point = first & 0x1F;
            extra = 1;
        }
        else if ((first & 0xF0) == 0xE0)
        {
            code_point = first & 0x0F;
            extra = 2;
        }
        else if ((first & 0xF8) == 0xF0)
        {
            code_point = first & 0x07;
            extra = 3;
        }
        else
        {
            out.push_back(u'\uFFFD');
            ++i;
            continue;
        }

        if (i + extra >= size)
        {
            out.push_back(u'\uFFFD');
            break;
        }
        bool valid = true;
        for (std::size_t k = 1; k <= extra; ++k)
        {
            unsigned char const next = static_cast<unsigned char>(text[i + k]);
            if ((next & 0xC0) != 0x80)
            {
                valid = false;
                break;
            }
            code_point = (code_point << 6) | (next & 0x3F);
        }
        if (!valid)
        {
            out.push_back(u'\uFFFD');
            ++i;
            continue;
        }
        i += extra + 1;

        if (code_point >= 0x10000)
        {
            if (code_point > 0x10FFFF)
            {
                out.push_back(u'\uFFFD');
                continue;
            }
            code_point -= 0x10000;
            out.push_back(static_cast<char16_t>(0xD800 + (code_point >> 10)));
            out.push_back(static_cast<char16_t>(0xDC00 + (code_point & 0x3FF)));
        }
        else
        {
            out.push_back(static_cast<char16_t>(code_point));
        }
    }
    return out;
}

/** Reads a Java string as UTF-8. A null reference yields the empty string. */
std::string to_utf8(JNIEnv* env, jstring text)
{
    if (text == nullptr) return std::string();
    jsize const length = env->GetStringLength(text);
    if (length <= 0) return std::string();

    // GetStringRegion copies into a buffer we own, so the length can be queried
    // first and the whole string read in one call rather than pinning the VM's
    // representation while UTF-8 is built from it.
    std::vector<jchar> buffer(static_cast<std::size_t>(length));
    env->GetStringRegion(text, 0, length, buffer.data());
    if (env->ExceptionCheck()) return std::string();
    return utf16_to_utf8(buffer.data(), length);
}

/**
 * Reads a Java string as UTF-8, distinguishing null from empty.
 *
 * <p>That distinction is load-bearing: throughout the C ABI, null means
 * "derive it for me" while an empty string is an argument the SDK may reject.
 */
bool to_utf8_optional(JNIEnv* env, jstring text, std::string& out)
{
    if (text == nullptr) return false;
    out = to_utf8(env, text);
    return true;
}

/** Builds a Java string from UTF-8; null input yields an empty string. */
jstring make_jstring(JNIEnv* env, std::string const& utf8);

jstring make_jstring(JNIEnv* env, char const* utf8)
{
    if (utf8 == nullptr) return env->NewString(nullptr, 0);
    return make_jstring(env, std::string(utf8));
}

jstring make_jstring(JNIEnv* env, std::string const& utf8)
{
    std::u16string const wide = utf8_to_utf16(utf8);
    return env->NewString(reinterpret_cast<jchar const*>(wide.data()),
                          static_cast<jsize>(wide.size()));
}

/** A C string array that lives as long as this object, NULL-terminated. */
class CStrArray {
public:
    explicit CStrArray(std::vector<std::string> const& values)
    {
        m_pointers.reserve(values.size() + 1);
        for (std::string const& value : values) m_pointers.push_back(value.c_str());
        m_pointers.push_back(nullptr);
    }

    char const** data() { return m_pointers.data(); }

private:
    std::vector<char const*> m_pointers;
};

/** Splits a Java String[] into std::strings, skipping nulls. */
std::vector<std::string> to_string_vector(JNIEnv* env, jobjectArray array)
{
    std::vector<std::string> out;
    if (array == nullptr) return out;

    jsize const count = env->GetArrayLength(array);
    out.reserve(static_cast<std::size_t>(count > 0 ? count : 0));
    for (jsize i = 0; i < count; ++i)
    {
        auto element = static_cast<jstring>(env->GetObjectArrayElement(array, i));
        if (env->ExceptionCheck()) return out;
        if (element == nullptr) continue;
        std::string value = to_utf8(env, element);
        env->DeleteLocalRef(element);
        out.push_back(std::move(value));
    }
    return out;
}

// ---------------------------------------------------------------------------
// Cached Java metadata
// ---------------------------------------------------------------------------

/**
 * jclass/jmethodID cache.
 *
 * <p>Every lookup happens inside a native method call, so FindClass resolves
 * against the application class loader that loaded these classes — which
 * FindClass from an attached thread would not. Nothing here is ever used from
 * the callback path without having been resolved during such a call.
 *
 * <p>The references are intentionally not released: the library lives as long
 * as the JVM that loaded it, and freeing them would only be possible from a
 * shutdown hook that may not run.
 */
struct JavaCache
{
    jclass exception_class = nullptr;
    jmethodID exception_ctor = nullptr;

    jclass delivery_result_class = nullptr;
    jmethodID delivery_of_torrent = nullptr;
    jmethodID delivery_of_file = nullptr;

    jclass torrent_meta_class = nullptr;
    jmethodID torrent_meta_from_native = nullptr;

    jclass torrent_listing_class = nullptr;
    jmethodID torrent_listing_ctor = nullptr;

    jclass batch_result_class = nullptr;
    jmethodID batch_result_from_native = nullptr;

    jclass seed_status_class = nullptr;
    jmethodID seed_status_from_native = nullptr;

    jclass seed_version_result_class = nullptr;
    jmethodID seed_version_result_from_native = nullptr;

    jclass progress_class = nullptr;
    jmethodID progress_ctor = nullptr;

    jclass string_class = nullptr;

    bool ready = false;
    std::string failure;
};

JavaCache g_cache;
std::mutex g_cache_mutex;

/**
 * Resolves everything once.
 *
 * @return true when the cache is usable; on failure the pending Java exception
 *         (a NoClassDefFoundError) is left for the caller to observe.
 */
bool ensure_cache(JNIEnv* env)
{
    std::lock_guard<std::mutex> guard(g_cache_mutex);
    if (g_cache.ready) return true;
    if (!g_cache.failure.empty()) return false;

    auto global = [env](char const* name) -> jclass {
        jclass local = env->FindClass(name);
        if (local == nullptr) return nullptr;
        auto result = static_cast<jclass>(env->NewGlobalRef(local));
        env->DeleteLocalRef(local);
        return result;
    };

    g_cache.exception_class = global("io/nodestone/sdk/NodestoneException");
    g_cache.string_class = global("java/lang/String");
    g_cache.delivery_result_class = global("io/nodestone/sdk/DeliveryResult");
    g_cache.torrent_meta_class = global("io/nodestone/sdk/TorrentMeta");
    g_cache.torrent_listing_class = global("io/nodestone/sdk/TorrentListing");
    g_cache.batch_result_class = global("io/nodestone/sdk/BatchResult");
    g_cache.progress_class = global("io/nodestone/sdk/Progress");
    g_cache.seed_status_class = global("io/nodestone/sdk/SeedStatus");
    g_cache.seed_version_result_class = global("io/nodestone/sdk/SeedVersionResult");

    if (g_cache.exception_class == nullptr || g_cache.string_class == nullptr ||
        g_cache.delivery_result_class == nullptr || g_cache.torrent_meta_class == nullptr ||
        g_cache.torrent_listing_class == nullptr ||
        g_cache.batch_result_class == nullptr || g_cache.progress_class == nullptr ||
        g_cache.seed_status_class == nullptr || g_cache.seed_version_result_class == nullptr)
    {
        // FindClass has thrown; the caller returns to Java with it pending.
        g_cache.failure = "one or more io.nodestone.sdk classes were not found";
        return false;
    }

    g_cache.exception_ctor = env->GetMethodID(g_cache.exception_class, "<init>",
                                              "(ILjava/lang/String;Ljava/lang/String;"
                                              "Ljava/lang/String;J)V");
    g_cache.delivery_of_torrent = env->GetStaticMethodID(
        g_cache.delivery_result_class, "ofTorrent",
        "(Lio/nodestone/sdk/TorrentMeta;)Lio/nodestone/sdk/DeliveryResult;");
    g_cache.delivery_of_file = env->GetStaticMethodID(
        g_cache.delivery_result_class, "ofFile",
        "(Ljava/lang/String;)Lio/nodestone/sdk/DeliveryResult;");
    g_cache.torrent_meta_from_native = env->GetStaticMethodID(
        g_cache.torrent_meta_class, "fromNative",
        "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;IIJZ"
        "[I[J[Z[Ljava/lang/String;[Ljava/lang/String;[Ljava/lang/String;)"
        "Lio/nodestone/sdk/TorrentMeta;");
    g_cache.torrent_listing_ctor = env->GetMethodID(
        g_cache.torrent_listing_class, "<init>",
        "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;"
        "Ljava/lang/String;J)V");
    g_cache.batch_result_from_native = env->GetStaticMethodID(
        g_cache.batch_result_class, "fromNative",
        "([Ljava/lang/String;[Ljava/lang/String;[Ljava/lang/String;[Ljava/lang/String;"
        "[Ljava/lang/String;[III)Lio/nodestone/sdk/BatchResult;");
    g_cache.progress_ctor = env->GetMethodID(g_cache.progress_class, "<init>",
                                             "(IIJJLjava/lang/String;DDDIIIJJ)V");
    g_cache.seed_status_from_native = env->GetStaticMethodID(
        g_cache.seed_status_class, "fromNative",
        "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;FJJJJDDIII)"
        "Lio/nodestone/sdk/SeedStatus;");
    g_cache.seed_version_result_from_native = env->GetStaticMethodID(
        g_cache.seed_version_result_class, "fromNative",
        "(Ljava/lang/String;JJJJ[Ljava/lang/String;[Ljava/lang/String;[Ljava/lang/String;)"
        "Lio/nodestone/sdk/SeedVersionResult;");

    if (g_cache.exception_ctor == nullptr || g_cache.delivery_of_torrent == nullptr ||
        g_cache.delivery_of_file == nullptr || g_cache.torrent_meta_from_native == nullptr ||
        g_cache.batch_result_from_native == nullptr || g_cache.progress_ctor == nullptr ||
        g_cache.torrent_listing_ctor == nullptr ||
        g_cache.seed_status_from_native == nullptr ||
        g_cache.seed_version_result_from_native == nullptr)
    {
        g_cache.failure = "a method of io.nodestone.sdk no longer matches the JNI glue";
        return false;
    }

    g_cache.ready = true;
    return true;
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/** Throws io.nodestone.sdk.NodestoneException, unless one is already pending. */
void throw_nodestone(JNIEnv* env, int code, std::string const& message,
                     std::string const& orig_url, std::string const& nsfid,
                     long long local_revision)
{
    if (env->ExceptionCheck()) return; // An earlier failure is more informative.
    if (!ensure_cache(env)) return;

    jstring jmessage = make_jstring(env, message.empty() ? std::string("Nodestone error")
                                                        : message);
    jstring jorig = orig_url.empty() ? nullptr : make_jstring(env, orig_url);
    jstring jnsfid = nsfid.empty() ? nullptr : make_jstring(env, nsfid);

    auto instance = static_cast<jthrowable>(env->NewObject(
        g_cache.exception_class, g_cache.exception_ctor, static_cast<jint>(code), jmessage, jorig,
        jnsfid, static_cast<jlong>(local_revision)));

    if (jmessage != nullptr) env->DeleteLocalRef(jmessage);
    if (jorig != nullptr) env->DeleteLocalRef(jorig);
    if (jnsfid != nullptr) env->DeleteLocalRef(jnsfid);

    if (instance != nullptr)
    {
        env->Throw(instance);
        env->DeleteLocalRef(instance);
    }
}

/** Throws the exception described by a filled-in {@code NodestoneError}. */
void throw_from_error(JNIEnv* env, NodestoneError const& error)
{
    throw_nodestone(env, error.code, error.message, error.orig_url, error.nsfid,
                    error.local_revision);
}

/** Throws for a call that returned a failing status. */
void throw_status(JNIEnv* env, int status, NodestoneError const& error)
{
    if (status == NS_OK) return;
    if (error.code != NS_OK)
    {
        throw_from_error(env, error);
        return;
    }
    throw_nodestone(env, status, "the SDK failed without reporting a detail", {}, {}, -1);
}

/** A zeroed error struct; the C ABI fills it only on failure. */
NodestoneError fresh_error()
{
    NodestoneError error;
    std::memset(&error, 0, sizeof(error));
    error.local_revision = -1;
    return error;
}

// ---------------------------------------------------------------------------
// Handle translation
// ---------------------------------------------------------------------------

NodestoneClient* to_client(jlong handle)
{
    return reinterpret_cast<NodestoneClient*>(static_cast<std::intptr_t>(handle));
}

jlong to_handle(NodestoneClient* client)
{
    return static_cast<jlong>(reinterpret_cast<std::intptr_t>(client));
}

/**
 * Per-client state that the C ABI cannot hold for us.
 *
 * <p>The log callback needs a Java object reference to call, and the C ABI only
 * carries an opaque {@code void* user} for it, so the reference lives here and
 * is found again by handle. The entry is removed — and the global reference
 * released — after {@code nodestone_client_destroy()} returns, which is after
 * the SDK has stopped emitting.
 */
struct ClientContext
{
    JavaVM* vm = nullptr;
    jobject log_listener = nullptr; // global reference, may be null
    jmethodID log_method = nullptr;
};

std::mutex g_clients_mutex;
std::unordered_map<jlong, ClientContext*> g_clients;

void register_client(jlong handle, ClientContext* context)
{
    std::lock_guard<std::mutex> guard(g_clients_mutex);
    g_clients[handle] = context;
}

/** Looks an entry up; returns null for an unknown handle rather than throwing. */
ClientContext* find_client(jlong handle)
{
    std::lock_guard<std::mutex> guard(g_clients_mutex);
    auto const found = g_clients.find(handle);
    return found == g_clients.end() ? nullptr : found->second;
}

/** Unregisters an entry and releases whatever it holds. Returns whether it existed. */
bool unregister_client(jlong handle, JNIEnv* env)
{
    ClientContext* context = nullptr;
    {
        std::lock_guard<std::mutex> guard(g_clients_mutex);
        auto const found = g_clients.find(handle);
        if (found == g_clients.end()) return false;
        context = found->second;
        g_clients.erase(found);
    }
    if (context != nullptr)
    {
        if (context->log_listener != nullptr && env != nullptr)
            env->DeleteGlobalRef(context->log_listener);
        delete context;
    }
    return true;
}

// ---------------------------------------------------------------------------
// Callback plumbing
// ---------------------------------------------------------------------------

/**
 * Attaches the current thread if it is not already a Java thread.
 *
 * <p>libtorrent drives the progress callback from a thread of its own, so this
 * is the normal case rather than an edge case. Daemon attachment is used so a
 * forgotten detach can never keep the JVM alive at exit.
 */
bool attach_thread(JavaVM* vm, JNIEnv** env, bool& attached)
{
    attached = false;
    if (vm == nullptr) return false;

    void* environment = nullptr;
    jint const status = vm->GetEnv(&environment, JNI_VERSION_1_8);
    if (status == JNI_OK)
    {
        *env = static_cast<JNIEnv*>(environment);
        return true;
    }
    if (status != JNI_EDETACHED) return false;

    if (vm->AttachCurrentThreadAsDaemon(&environment, nullptr) != JNI_OK) return false;
    *env = static_cast<JNIEnv*>(environment);
    attached = true;
    return true;
}

/**
 * Everything the progress callback needs, owned by the caller of one batch.
 *
 * <p>Freed immediately after {@code nodestone_client_*_files()} returns, which
 * is safe because the C ABI clears its progress callback before returning.
 */
struct ProgressContext
{
    JavaVM* vm = nullptr;
    jobject listener = nullptr;        // global reference
    jmethodID method = nullptr;
    jclass progress_class = nullptr;   // global reference
    jmethodID progress_ctor = nullptr;
    // Set when the Java listener threw; the batch is then reported as aborted
    // and the caller re-raises the original exception.
    bool listener_threw = false;
    jthrowable pending = nullptr;      // global reference
};

int callback_progress(NodestoneProgress const* progress, void* user)
{
    auto* context = static_cast<ProgressContext*>(user);
    if (context == nullptr || context->listener == nullptr) return 0;

    JNIEnv* env = nullptr;
    bool attached = false;
    if (!attach_thread(context->vm, &env, attached)) return 1; // Abort: no way to ask Java.

    NodestoneProgress const empty = {};
    NodestoneProgress const& current_values = progress == nullptr ? empty : *progress;

    int result = 0;
    jstring current = make_jstring(env, current_values.current_nsfid);

    jobject snapshot = nullptr;
    if (current != nullptr)
    {
        snapshot = env->NewObject(context->progress_class, context->progress_ctor,
                                  static_cast<jint>(current_values.files_done),
                                  static_cast<jint>(current_values.files_total),
                                  static_cast<jlong>(current_values.bytes_done),
                                  static_cast<jlong>(current_values.bytes_total), current,
                                  static_cast<jdouble>(current_values.rate),
                                  static_cast<jdouble>(current_values.upload_rate),
                                  static_cast<jdouble>(current_values.download_rate),
                                  static_cast<jint>(current_values.num_peers),
                                  static_cast<jint>(current_values.num_seeds),
                                  static_cast<jint>(current_values.torrent_count),
                                  static_cast<jlong>(current_values.total_upload),
                                  static_cast<jlong>(current_values.total_download));
    }

    if (snapshot != nullptr && !env->ExceptionCheck())
    {
        jboolean const keep_going =
            env->CallBooleanMethod(context->listener, context->method, snapshot);
        if (env->ExceptionCheck())
        {
            // A throwing listener is treated as "abort": propagating it across
            // the FFI boundary is undefined behaviour. The throwable is kept so
            // the caller can rethrow it on its own thread, where it belongs.
            if (context->pending == nullptr)
            {
                jthrowable thrown = env->ExceptionOccurred();
                if (thrown != nullptr)
                {
                    context->pending = static_cast<jthrowable>(env->NewGlobalRef(thrown));
                    env->DeleteLocalRef(thrown);
                }
            }
            env->ExceptionClear();
            context->listener_threw = true;
            result = 1;
        }
        else
        {
            result = (keep_going == JNI_FALSE) ? 1 : 0;
        }
    }
    else
    {
        env->ExceptionClear(); // Object construction failed; let the batch run.
    }

    if (snapshot != nullptr) env->DeleteLocalRef(snapshot);
    if (current != nullptr) env->DeleteLocalRef(current);

    if (attached) context->vm->DetachCurrentThread();
    return result;
}

void callback_log(int level, char const* message, void* user)
{
    auto* context = static_cast<ClientContext*>(user);
    if (context == nullptr || context->log_listener == nullptr) return;

    JNIEnv* env = nullptr;
    bool attached = false;
    if (!attach_thread(context->vm, &env, attached)) return;

    jstring text = make_jstring(env, message == nullptr ? std::string() : std::string(message));
    if (text != nullptr && !env->ExceptionCheck())
    {
        env->CallVoidMethod(context->log_listener, context->log_method, static_cast<jint>(level),
                            text);
        if (env->ExceptionCheck())
        {
            // A broken logger must not take the SDK down with it.
            env->ExceptionDescribe();
            env->ExceptionClear();
        }
    }
    else
    {
        env->ExceptionClear();
    }

    if (text != nullptr) env->DeleteLocalRef(text);
    if (attached) context->vm->DetachCurrentThread();
}

// ---------------------------------------------------------------------------
// Result marshalling
// ---------------------------------------------------------------------------

/** Builds an io.nodestone.sdk.TorrentMeta from a filled-in C struct. */
jobject make_torrent_meta(JNIEnv* env, NodestoneTorrentMeta const& meta)
{
    std::size_t const count = meta.files == nullptr ? 0 : meta.file_array_size;

    jintArray indexes = env->NewIntArray(static_cast<jsize>(count));
    jlongArray sizes = env->NewLongArray(static_cast<jsize>(count));
    jbooleanArray pads = env->NewBooleanArray(static_cast<jsize>(count));
    jobjectArray paths = env->NewObjectArray(static_cast<jsize>(count), g_cache.string_class,
                                             nullptr);
    jobjectArray urls = env->NewObjectArray(static_cast<jsize>(count), g_cache.string_class,
                                            nullptr);
    jobjectArray nsfids = env->NewObjectArray(static_cast<jsize>(count), g_cache.string_class,
                                              nullptr);

    if (indexes == nullptr || sizes == nullptr || pads == nullptr || paths == nullptr ||
        urls == nullptr || nsfids == nullptr)
    {
        return nullptr;
    }

    for (std::size_t i = 0; i < count; ++i)
    {
        NodestoneTorrentFile const& file = meta.files[i];
        jint const index = file.file_index;
        jlong const size = file.size;
        jboolean const pad = file.pad_file ? JNI_TRUE : JNI_FALSE;
        env->SetIntArrayRegion(indexes, static_cast<jsize>(i), 1, &index);
        env->SetLongArrayRegion(sizes, static_cast<jsize>(i), 1, &size);
        env->SetBooleanArrayRegion(pads, static_cast<jsize>(i), 1, &pad);

        // Per-element local references are deleted immediately: a torrent can
        // carry tens of thousands of files, which would otherwise overflow the
        // 512-entry local frame on some VMs.
        jstring path = make_jstring(env, file.rel_path);
        jstring url = file.orig_url == nullptr ? nullptr : make_jstring(env, file.orig_url);
        jstring nsfid = file.nsfid == nullptr ? nullptr : make_jstring(env, file.nsfid);
        if (path != nullptr)
        {
            env->SetObjectArrayElement(paths, static_cast<jsize>(i), path);
            env->DeleteLocalRef(path);
        }
        if (url != nullptr)
        {
            env->SetObjectArrayElement(urls, static_cast<jsize>(i), url);
            env->DeleteLocalRef(url);
        }
        if (nsfid != nullptr)
        {
            env->SetObjectArrayElement(nsfids, static_cast<jsize>(i), nsfid);
            env->DeleteLocalRef(nsfid);
        }
    }

    jstring hash = make_jstring(env, meta.torrenthash);
    jstring name = make_jstring(env, meta.name);
    jstring file_path = make_jstring(env, meta.torrent_file);
    jstring kind = make_jstring(env, meta.delivery_kind);

    jobject result = nullptr;
    if (hash != nullptr && name != nullptr && file_path != nullptr && kind != nullptr &&
        !env->ExceptionCheck())
    {
        result = env->CallStaticObjectMethod(
            g_cache.torrent_meta_class, g_cache.torrent_meta_from_native, hash, name, file_path,
            kind, static_cast<jint>(meta.file_count), static_cast<jint>(meta.real_file_count),
            static_cast<jlong>(meta.total_size), meta.from_cache ? JNI_TRUE : JNI_FALSE, indexes,
            sizes, pads, paths, urls, nsfids);
    }

    if (hash != nullptr) env->DeleteLocalRef(hash);
    if (name != nullptr) env->DeleteLocalRef(name);
    if (file_path != nullptr) env->DeleteLocalRef(file_path);
    if (kind != nullptr) env->DeleteLocalRef(kind);
    env->DeleteLocalRef(indexes);
    env->DeleteLocalRef(sizes);
    env->DeleteLocalRef(pads);
    env->DeleteLocalRef(paths);
    env->DeleteLocalRef(urls);
    env->DeleteLocalRef(nsfids);
    return result;
}

/** Builds an io.nodestone.sdk.DeliveryResult from a filled-in C struct. */
jobject make_delivery_result(JNIEnv* env, NodestoneDeliveryResult const& result)
{
    if (result.kind == 1)
    {
        jstring path = make_jstring(env, result.local_path == nullptr ? std::string()
                                                                     : result.local_path);
        if (path == nullptr) return nullptr;
        jobject built =
            env->CallStaticObjectMethod(g_cache.delivery_result_class, g_cache.delivery_of_file,
                                        path);
        env->DeleteLocalRef(path);
        return built;
    }

    jobject meta = make_torrent_meta(env, result.torrent);
    if (meta == nullptr) return nullptr;
    jobject built = env->CallStaticObjectMethod(g_cache.delivery_result_class,
                                                g_cache.delivery_of_torrent, meta);
    env->DeleteLocalRef(meta);
    return built;
}

/** Builds an io.nodestone.sdk.BatchResult from a filled-in C struct. */
jobject make_batch_result(JNIEnv* env, NodestoneBatchResult const& batch)
{
    std::size_t const file_count = batch.files == nullptr ? 0 : batch.file_count;
    std::size_t const failure_count = batch.failed_nsfids == nullptr ? 0 : batch.failure_count;

    jobjectArray nsfids = env->NewObjectArray(static_cast<jsize>(file_count), g_cache.string_class,
                                              nullptr);
    jobjectArray paths = env->NewObjectArray(static_cast<jsize>(file_count), g_cache.string_class,
                                             nullptr);
    jobjectArray urls = env->NewObjectArray(static_cast<jsize>(file_count), g_cache.string_class,
                                            nullptr);
    jobjectArray hashes = env->NewObjectArray(static_cast<jsize>(file_count), g_cache.string_class,
                                              nullptr);
    jobjectArray failed = env->NewObjectArray(static_cast<jsize>(failure_count),
                                              g_cache.string_class, nullptr);
    jintArray codes = env->NewIntArray(static_cast<jsize>(failure_count));

    if (nsfids == nullptr || paths == nullptr || urls == nullptr || hashes == nullptr ||
        failed == nullptr || codes == nullptr)
    {
        return nullptr;
    }

    for (std::size_t i = 0; i < file_count; ++i)
    {
        NodestoneFileResult const& file = batch.files[i];
        jstring nsfid = make_jstring(env, file.nsfid == nullptr ? std::string() : file.nsfid);
        jstring path =
            make_jstring(env, file.local_path == nullptr ? std::string() : file.local_path);
        jstring url = make_jstring(env, file.orig_url == nullptr ? std::string() : file.orig_url);
        jstring hash = make_jstring(env, file.torrenthash == nullptr ? std::string()
                                                                     : file.torrenthash);
        if (nsfid != nullptr)
        {
            env->SetObjectArrayElement(nsfids, static_cast<jsize>(i), nsfid);
            env->DeleteLocalRef(nsfid);
        }
        if (path != nullptr)
        {
            env->SetObjectArrayElement(paths, static_cast<jsize>(i), path);
            env->DeleteLocalRef(path);
        }
        if (url != nullptr)
        {
            env->SetObjectArrayElement(urls, static_cast<jsize>(i), url);
            env->DeleteLocalRef(url);
        }
        if (hash != nullptr)
        {
            env->SetObjectArrayElement(hashes, static_cast<jsize>(i), hash);
            env->DeleteLocalRef(hash);
        }
    }

    for (std::size_t i = 0; i < failure_count; ++i)
    {
        jstring nsfid = make_jstring(env, batch.failed_nsfids[i] == nullptr
                                              ? std::string()
                                              : batch.failed_nsfids[i]);
        if (nsfid != nullptr)
        {
            env->SetObjectArrayElement(failed, static_cast<jsize>(i), nsfid);
            env->DeleteLocalRef(nsfid);
        }
        jint const code = batch.failed_codes == nullptr ? 0 : batch.failed_codes[i];
        env->SetIntArrayRegion(codes, static_cast<jsize>(i), 1, &code);
    }

    jobject result = nullptr;
    if (!env->ExceptionCheck())
    {
        result = env->CallStaticObjectMethod(g_cache.batch_result_class,
                                             g_cache.batch_result_from_native, nsfids, paths, urls,
                                             hashes, failed, codes,
                                             static_cast<jint>(batch.files_verified),
                                             static_cast<jint>(batch.files_unverifiable));
    }

    env->DeleteLocalRef(nsfids);
    env->DeleteLocalRef(paths);
    env->DeleteLocalRef(urls);
    env->DeleteLocalRef(hashes);
    env->DeleteLocalRef(failed);
    env->DeleteLocalRef(codes);
    return result;
}

/**
 * Builds an io.nodestone.sdk.SeedStatus from a filled-in C struct.
 *
 * <p>All three string fields are copied into Java strings here. The C ABI
 * documents them as owned by the client and valid only until the next
 * seed-status or service call on it, so holding on to the pointers — or
 * letting Java hold a String built from them lazily — would be a
 * use-after-reallocate bug the moment a daemon polls twice.
 */
jobject make_seed_status(JNIEnv* env, NodestoneSeedStatus const& status)
{
    if (!ensure_cache(env)) return nullptr;

    jstring hash = make_jstring(env, status.torrenthash == nullptr ? std::string()
                                                                   : status.torrenthash);
    jstring name = make_jstring(env, status.name == nullptr ? std::string() : status.name);
    jstring state = make_jstring(env, status.state == nullptr ? std::string() : status.state);

    jobject result = nullptr;
    if (hash != nullptr && name != nullptr && state != nullptr && !env->ExceptionCheck())
    {
        result = env->CallStaticObjectMethod(
            g_cache.seed_status_class, g_cache.seed_status_from_native, hash, name, state,
            static_cast<jfloat>(status.progress), static_cast<jlong>(status.total_size),
            static_cast<jlong>(status.total_done), static_cast<jlong>(status.total_upload),
            static_cast<jlong>(status.total_download), static_cast<jdouble>(status.upload_rate),
            static_cast<jdouble>(status.download_rate), static_cast<jint>(status.num_peers),
            static_cast<jint>(status.num_seeds), static_cast<jint>(status.num_complete));
    }

    if (hash != nullptr) env->DeleteLocalRef(hash);
    if (name != nullptr) env->DeleteLocalRef(name);
    if (state != nullptr) env->DeleteLocalRef(state);
    return result;
}

/**
 * Copies a C array of strings into a Java {@code String[]}.
 *
 * <p>A NULL entry becomes an empty string: every consumer of these arrays treats
 * them as text, and a NULL element would only move the check somewhere less
 * obvious.
 */
jobjectArray make_string_array(JNIEnv* env, char* const* values, std::size_t count)
{
    jobjectArray result =
        env->NewObjectArray(static_cast<jsize>(count), g_cache.string_class, nullptr);
    if (result == nullptr) return nullptr;

    for (std::size_t i = 0; i < count; ++i)
    {
        jstring element = make_jstring(env, values[i] == nullptr ? std::string() : values[i]);
        if (element == nullptr) return nullptr;
        env->SetObjectArrayElement(result, static_cast<jsize>(i), element);
        env->DeleteLocalRef(element);
    }
    return result;
}

/**
 * Builds an io.nodestone.sdk.SeedVersionResult from a filled-in C struct.
 *
 * <p>Called while the C struct is still owned by the caller, because every
 * string here is copied out of the SDK's own allocations before
 * {@code nodestone_seed_version_result_free} runs.
 */
jobject make_seed_version_result(JNIEnv* env, NodestoneSeedVersionResult const& seeded)
{
    if (!ensure_cache(env)) return nullptr;

    jstring version_id = make_jstring(env, seeded.version_id == nullptr ? std::string()
                                                                       : seeded.version_id);
    jobjectArray hashes = make_string_array(env, seeded.torrent_hashes,
                                            seeded.torrent_hash_count);
    jobjectArray missing = make_string_array(env, seeded.missing, seeded.missing_count);
    jobjectArray unknown = make_string_array(env, seeded.unknown, seeded.unknown_count);

    jobject result = nullptr;
    if (version_id != nullptr && hashes != nullptr && missing != nullptr && unknown != nullptr &&
        !env->ExceptionCheck())
    {
        result = env->CallStaticObjectMethod(
            g_cache.seed_version_result_class, g_cache.seed_version_result_from_native, version_id,
            static_cast<jlong>(seeded.torrents_added), static_cast<jlong>(seeded.files_seeded),
            static_cast<jlong>(seeded.files_missing), static_cast<jlong>(seeded.files_unknown),
            hashes, missing, unknown);
    }

    if (version_id != nullptr) env->DeleteLocalRef(version_id);
    if (hashes != nullptr) env->DeleteLocalRef(hashes);
    if (missing != nullptr) env->DeleteLocalRef(missing);
    if (unknown != nullptr) env->DeleteLocalRef(unknown);
    return result;
}

/**
 * The newest {@code NodestoneOptions} fields, held in one place.
 *
 * <p>These need storage that outlives the {@code NodestoneOptions} they are
 * written into: the version ids become a {@code const char**} borrowed from a
 * vector of strings. Keeping that here means the creation path and the
 * {@code setOptions()} path share one lifetime rule instead of each spelling it
 * out.
 *
 * <p>The Java side distinguishes "not specified" from "specified as empty" for
 * the version ids, and the difference is real: a null array leaves the ids
 * alone while an empty one clears them.
 */
class ExtendedOptions
{
public:
    ExtendedOptions() = default;
    ExtendedOptions(ExtendedOptions const&) = delete;
    ExtendedOptions& operator=(ExtendedOptions const&) = delete;
    ~ExtendedOptions() { delete m_version_id_pointers; }

    /**
     * Reads the Java-level knobs.
     *
     * @return false with a Java exception pending when a string cannot be read
     */
    bool read(JNIEnv* env, jint metadata_verification, jstring metadata_base_url,
              jint metadata_timeout_seconds, jobjectArray version_metadata_ids,
              jint web_seed_stall_timeout_seconds, jint web_seed_stall_rate_bytes,
              jint web_seed_dwell_seconds, jint web_seed_stall_limit,
              jint stall_timeout_seconds, jint max_parallel_torrents)
    {
        m_metadata_verification = metadata_verification;
        m_metadata_timeout_seconds = metadata_timeout_seconds;
        m_web_seed_stall_timeout_seconds = web_seed_stall_timeout_seconds;
        m_web_seed_stall_rate_bytes = web_seed_stall_rate_bytes;
        m_web_seed_dwell_seconds = web_seed_dwell_seconds;
        m_web_seed_stall_limit = web_seed_stall_limit;
        m_stall_timeout_seconds = stall_timeout_seconds;
        m_max_parallel_torrents = max_parallel_torrents;

        if (metadata_base_url != nullptr)
        {
            if (!to_utf8_optional(env, metadata_base_url, m_base_url)) return false;
            m_has_base_url = true;
        }

        if (version_metadata_ids != nullptr)
        {
            m_version_ids = to_string_vector(env, version_metadata_ids);
            if (env->ExceptionCheck()) return false;
            m_version_id_pointers = new CStrArray(m_version_ids);
            m_has_version_ids = true;
        }

        return !env->ExceptionCheck();
    }

    /** Writes what was read into a C options struct, leaving the rest alone. */
    void apply(NodestoneOptions& options) const
    {
        // Zero stays zero on the wire: it is the struct's "unset" marker, which
        // creation reads as "use the default" and set_options reads as "keep
        // the client's current value".
        options.metadata_verification = m_metadata_verification;
        options.metadata_timeout_seconds = m_metadata_timeout_seconds;
        options.web_seed_stall_timeout_seconds = m_web_seed_stall_timeout_seconds;
        options.web_seed_stall_rate_bytes = m_web_seed_stall_rate_bytes;
        options.web_seed_dwell_seconds = m_web_seed_dwell_seconds;
        options.web_seed_stall_limit = m_web_seed_stall_limit;
        options.stall_timeout_seconds = m_stall_timeout_seconds;
        options.max_parallel_torrents = m_max_parallel_torrents;

        if (m_has_base_url) options.metadata_base_url = m_base_url.c_str();
        if (m_has_version_ids)
        {
            options.version_metadata_ids = m_version_id_pointers->data();
            options.version_metadata_id_count = m_version_ids.size();
        }
    }

private:
    std::string m_base_url;
    bool m_has_base_url = false;
    std::vector<std::string> m_version_ids;
    bool m_has_version_ids = false;
    CStrArray* m_version_id_pointers = nullptr;
    int m_metadata_verification = 0;
    int m_metadata_timeout_seconds = 0;
    int m_web_seed_stall_timeout_seconds = 0;
    int m_web_seed_stall_rate_bytes = 0;
    int m_web_seed_dwell_seconds = 0;
    int m_web_seed_stall_limit = 0;
    int m_stall_timeout_seconds = 0;
    int m_max_parallel_torrents = 0;
};

/** Builds the C request array from two parallel Java arrays. */
struct RequestArray
{
    std::vector<NodestoneFileRequest> requests;
    std::vector<std::string> identifiers;
    std::vector<std::string> targets;

    RequestArray(JNIEnv* env, jobjectArray nsfids, jobjectArray paths)
    {
        if (nsfids == nullptr) return;
        jsize const count = env->GetArrayLength(nsfids);
        std::size_t const capacity = count > 0 ? static_cast<std::size_t>(count) : 0;
        identifiers.reserve(capacity);
        targets.reserve(capacity);
        requests.reserve(capacity);

        jsize const path_count = paths == nullptr ? 0 : env->GetArrayLength(paths);

        for (jsize i = 0; i < count; ++i)
        {
            auto element = static_cast<jstring>(env->GetObjectArrayElement(nsfids, i));
            if (env->ExceptionCheck()) return;
            if (element == nullptr) continue;
            identifiers.push_back(to_utf8(env, element));
            env->DeleteLocalRef(element);
            if (env->ExceptionCheck()) return;

            std::string target;
            bool has_target = false;
            if (i < path_count)
            {
                auto path_element = static_cast<jstring>(env->GetObjectArrayElement(paths, i));
                if (env->ExceptionCheck()) return;
                if (path_element != nullptr)
                {
                    target = to_utf8(env, path_element);
                    env->DeleteLocalRef(path_element);
                    if (env->ExceptionCheck()) return;
                    has_target = true;
                }
            }
            // An empty target is the C ABI's "derive it from the URL" signal,
            // so it is normalised to null when the struct is filled in below.
            targets.push_back(has_target ? target : std::string());
        }

        // The pointers reference the vectors above, which are sized up front and
        // never appended to afterwards, so they stay valid for the SDK call.
        for (std::size_t i = 0; i < identifiers.size(); ++i)
        {
            NodestoneFileRequest request;
            request.nsfid_or_url = identifiers[i].c_str();
            request.target_path = targets[i].empty() ? nullptr : targets[i].c_str();
            requests.push_back(request);
        }
    }

    NodestoneFileRequest const* data() const { return requests.empty() ? nullptr : requests.data(); }
    std::size_t size() const { return requests.size(); }
};

/**
 * Makes sure the JVM knows about the classes the callbacks need before the SDK
 * can start firing them, and returns the listener's method id.
 *
 * <p>{@code Progress} and the listener are resolved here, on the caller's
 * thread, because an attached libtorrent thread cannot use FindClass.
 */
bool prepare_progress(JNIEnv* env, jobject listener, ProgressContext& context)
{
    if (listener == nullptr) return true;
    if (!ensure_cache(env)) return false;

    jclass listener_class = env->GetObjectClass(listener);
    if (listener_class == nullptr) return false;
    context.method = env->GetMethodID(listener_class, "onProgress",
                                      "(Lio/nodestone/sdk/Progress;)Z");
    env->DeleteLocalRef(listener_class);
    if (context.method == nullptr) return false;

    // The callback thread must not call FindClass, so keep global references.
    context.listener = env->NewGlobalRef(listener);
    context.progress_class = static_cast<jclass>(env->NewGlobalRef(g_cache.progress_class));
    context.progress_ctor = g_cache.progress_ctor;

    JavaVM* vm = nullptr;
    if (env->GetJavaVM(&vm) != JNI_OK) return false;
    context.vm = vm;
    return context.listener != nullptr && context.progress_class != nullptr;
}

/** Releases a ProgressContext, rethrowing the listener's exception if it threw. */
void clear_progress(JNIEnv* env, ProgressContext& context)
{
    if (context.listener != nullptr) env->DeleteGlobalRef(context.listener);
    if (context.progress_class != nullptr) env->DeleteGlobalRef(context.progress_class);
    context.listener = nullptr;
    context.progress_class = nullptr;

    if (context.pending != nullptr)
    {
        auto pending = static_cast<jthrowable>(env->NewLocalRef(context.pending));
        env->DeleteGlobalRef(context.pending);
        context.pending = nullptr;
        // The listener ran on the SDK's thread; rethrowing here puts the
        // exception back on the thread that called downloadFiles(), where the
        // launcher's own try/catch is.
        if (pending != nullptr && !env->ExceptionCheck())
        {
            env->Throw(pending);
            env->DeleteLocalRef(pending);
        }
    }
}

} // namespace

// ---------------------------------------------------------------------------
// io.nodestone.sdk.Nodestone — static utilities
// ---------------------------------------------------------------------------

extern "C" JNIEXPORT jstring JNICALL Java_io_nodestone_sdk_Nodestone_nativeSdkVersion(JNIEnv* env,
                                                                                jclass)
{
    return make_jstring(env, nodestone_sdk_version());
}

extern "C" JNIEXPORT jstring JNICALL Java_io_nodestone_sdk_Nodestone_nativeNcpVersion(JNIEnv* env,
                                                                                jclass)
{
    return make_jstring(env, nodestone_ncp_version());
}

extern "C" JNIEXPORT jstring JNICALL
Java_io_nodestone_sdk_Nodestone_nativeLibtorrentVersion(JNIEnv* env,
                                                                                       jclass)
{
    return make_jstring(env, nodestone_libtorrent_version());
}

extern "C" JNIEXPORT jstring JNICALL
Java_io_nodestone_sdk_Nodestone_nativeDefaultCompassUrl(JNIEnv* env, jclass)
{
    // Static storage owned by the SDK: nothing to free, and no failure path.
    return make_jstring(env, nodestone_default_compass_url());
}

extern "C" JNIEXPORT jstring JNICALL
Java_io_nodestone_sdk_Nodestone_nativeDefaultMetadataBaseUrl(JNIEnv* env, jclass)
{
    return make_jstring(env, nodestone_default_metadata_base_url());
}

extern "C" JNIEXPORT jstring JNICALL Java_io_nodestone_sdk_Nodestone_nativeNsfidForUrl(JNIEnv* env,
                                                                                jclass,
                                                                                jstring orig_url)
{
    if (orig_url == nullptr)
    {
        throw_nodestone(env, NS_ERROR_INVALID_ARGUMENT, "origUrl must not be null", {}, {}, -1);
        return nullptr;
    }

    std::string const url = to_utf8(env, orig_url);
    if (env->ExceptionCheck()) return nullptr;

    char* nsfid = nullptr;
    NodestoneError error = fresh_error();
    int const status = nodestone_nsfid_for_url(url.c_str(), &nsfid, &error);
    if (status != NS_OK)
    {
        throw_status(env, status, error);
        return nullptr;
    }

    jstring result = make_jstring(env, nsfid == nullptr ? std::string() : nsfid);
    nodestone_string_free(nsfid);
    return result;
}

// ---------------------------------------------------------------------------
// io.nodestone.sdk.NodestoneClient — lifecycle
// ---------------------------------------------------------------------------

extern "C" JNIEXPORT jlong JNICALL Java_io_nodestone_sdk_NodestoneClient_nativeCreateMulti(
    JNIEnv* env, jclass, jobjectArray namespace_ids, jobjectArray url_arrays,
    jobjectArray key_arrays, jbooleanArray allow_legacy, jstring cache_dir, jstring download_dir,
    jint manifest_ttl_seconds, jint connect_timeout_seconds, jint request_timeout_seconds,
    jlong max_manifest_bytes, jlong max_torrent_bytes, jint max_sources_to_try,
    jstring session_state_path, jint listen_port_start, jint listen_port_end,
    jobjectArray extra_trackers, jint enable_dht, jint enable_lsd,
    jint max_web_seed_connections, jint source_filter, jint fail_fast,
    jstring user_agent, jstring client_id, jlong upload_rate_limit, jlong upload_daily_limit,
    jint metadata_verification, jstring metadata_base_url, jint metadata_timeout_seconds,
    jobjectArray version_metadata_ids, jint web_seed_stall_timeout_seconds,
    jint web_seed_stall_rate_bytes, jint web_seed_dwell_seconds, jint web_seed_stall_limit,
    jint stall_timeout_seconds, jint max_parallel_torrents)
{
    if (!ensure_cache(env)) return 0;

    std::string const cache = to_utf8(env, cache_dir);
    std::string const download = to_utf8(env, download_dir);
    if (env->ExceptionCheck()) return 0;

    std::size_t const count =
        namespace_ids == nullptr ? 0 : static_cast<std::size_t>(env->GetArrayLength(namespace_ids));

    std::vector<std::string> names;
    std::vector<std::vector<std::string>> url_values;
    std::vector<std::vector<std::string>> key_values;
    std::vector<jboolean> legacy;
    names.reserve(count);
    url_values.reserve(count);
    key_values.reserve(count);
    legacy.reserve(count);

    for (std::size_t i = 0; i < count; ++i)
    {
        auto const index = static_cast<jsize>(i);

        auto name = static_cast<jstring>(env->GetObjectArrayElement(namespace_ids, index));
        if (env->ExceptionCheck()) return 0;
        names.push_back(name == nullptr ? std::string() : to_utf8(env, name));
        if (name != nullptr) env->DeleteLocalRef(name);
        if (env->ExceptionCheck()) return 0;

        // The arrays are index-aligned with the namespace ids; the Java factories
        // build all four in one loop, so a mismatch here means a programming
        // error on that side and is reported rather than guessed at.
        url_values.push_back({});
        key_values.push_back({});
        if (url_arrays != nullptr && index < env->GetArrayLength(url_arrays))
        {
            auto urls = static_cast<jobjectArray>(env->GetObjectArrayElement(url_arrays, index));
            if (env->ExceptionCheck()) return 0;
            url_values.back() = to_string_vector(env, urls);
            if (urls != nullptr) env->DeleteLocalRef(urls);
            if (env->ExceptionCheck()) return 0;
        }
        if (key_arrays != nullptr && index < env->GetArrayLength(key_arrays))
        {
            auto keys = static_cast<jobjectArray>(env->GetObjectArrayElement(key_arrays, index));
            if (env->ExceptionCheck()) return 0;
            key_values.back() = to_string_vector(env, keys);
            if (keys != nullptr) env->DeleteLocalRef(keys);
            if (env->ExceptionCheck()) return 0;
        }

        jboolean flag = JNI_FALSE;
        if (allow_legacy != nullptr && index < env->GetArrayLength(allow_legacy))
            env->GetBooleanArrayRegion(allow_legacy, index, 1, &flag);
        if (env->ExceptionCheck()) return 0;
        legacy.push_back(flag);
    }

    std::vector<std::string> tracker_list = to_string_vector(env, extra_trackers);
    if (env->ExceptionCheck()) return 0;

    // The C provider borrows these pointers; both vectors are fully built before
    // any address is taken, and neither is touched afterwards.
    std::vector<CStrArray> url_pointers;
    std::vector<CStrArray> key_pointers;
    url_pointers.reserve(count);
    key_pointers.reserve(count);
    for (std::size_t i = 0; i < count; ++i)
    {
        url_pointers.emplace_back(url_values[i]);
        key_pointers.emplace_back(key_values[i]);
    }
    CStrArray tracker_pointers(tracker_list);

    std::vector<NodestoneProvider> providers(count);
    for (std::size_t i = 0; i < count; ++i)
    {
        NodestoneProvider& provider = providers[i];
        std::memset(&provider, 0, sizeof(provider));
        provider.namespace_id = names[i].c_str();
        provider.urls = url_pointers[i].data();
        provider.url_count = url_values[i].size();
        provider.minisign_keys = key_pointers[i].data();
        provider.key_count = key_values[i].size();
        provider.allow_legacy_signatures = legacy[i] != JNI_FALSE ? 1 : 0;
    }

    // Start from the documented defaults so that a zero field really means
    // "default" rather than "zero", then overlay what Java supplied.
    NodestoneOptions options;
    nodestone_options_init(&options);
    options.manifest_ttl_seconds = manifest_ttl_seconds;
    options.connect_timeout_seconds = connect_timeout_seconds;
    options.request_timeout_seconds = request_timeout_seconds;
    options.max_manifest_bytes = max_manifest_bytes;
    options.max_torrent_bytes = max_torrent_bytes;
    options.max_sources_to_try = max_sources_to_try;
    options.listen_port_start = listen_port_start;
    options.listen_port_end = listen_port_end;
    options.extra_trackers = tracker_list.empty() ? nullptr : tracker_pointers.data();
    options.extra_tracker_count = tracker_list.size();
    options.enable_dht = enable_dht;
    options.enable_lsd = enable_lsd;
    options.max_web_seed_connections = max_web_seed_connections;
    options.source_filter = source_filter;
    options.fail_fast = fail_fast;
    options.upload_limits.rate_limit = static_cast<std::int64_t>(upload_rate_limit);
    options.upload_limits.daily_limit = static_cast<std::int64_t>(upload_daily_limit);

    std::string state_path;
    if (to_utf8_optional(env, session_state_path, state_path))
        options.session_state_path = state_path.c_str();
    std::string agent;
    if (to_utf8_optional(env, user_agent, agent)) options.user_agent = agent.c_str();
    std::string client_id_text;
    if (to_utf8_optional(env, client_id, client_id_text))
        options.client_id = client_id_text.c_str();
    if (env->ExceptionCheck()) return 0;

    // The metadata and web-seed fields are overlaid here rather than above
    // because they borrow storage from ExtendedOptions, which has to outlive
    // the call to nodestone_client_create_multi().
    ExtendedOptions extended;
    if (!extended.read(env, metadata_verification, metadata_base_url, metadata_timeout_seconds,
                       version_metadata_ids, web_seed_stall_timeout_seconds,
                       web_seed_stall_rate_bytes, web_seed_dwell_seconds,
                       web_seed_stall_limit, stall_timeout_seconds, max_parallel_torrents))
        return 0;
    extended.apply(options);

    NodestoneError error = fresh_error();
    NodestoneClient* client = nodestone_client_create_multi(
        providers.empty() ? nullptr : providers.data(), count, cache.c_str(), download.c_str(),
        &options, &error);
    if (client == nullptr)
    {
        if (error.code != NS_OK)
            throw_from_error(env, error);
        else
            throw_nodestone(env, NS_ERROR_INTERNAL,
                            "nodestone_client_create_multi returned null without an error", {}, {},
                            -1);
        return 0;
    }

    auto* context = new (std::nothrow) ClientContext();
    if (context == nullptr)
    {
        nodestone_client_destroy(client);
        throw_nodestone(env, NS_ERROR_INTERNAL, "out of memory", {}, {}, -1);
        return 0;
    }
    if (env->GetJavaVM(&context->vm) != JNI_OK) context->vm = nullptr;

    jlong const handle = to_handle(client);
    register_client(handle, context);
    return handle;
}

extern "C" JNIEXPORT void JNICALL Java_io_nodestone_sdk_NodestoneClient_nativeSetOptions(
    JNIEnv* env, jclass, jlong handle, jint manifest_ttl_seconds, jint connect_timeout_seconds,
    jint request_timeout_seconds, jlong max_manifest_bytes, jlong max_torrent_bytes,
    jint max_sources_to_try, jint enable_dht, jint enable_lsd, jint max_web_seed_connections,
    jint source_filter, jint fail_fast, jstring user_agent, jstring client_id,
    jlong upload_rate_limit, jlong upload_daily_limit, jint metadata_verification,
    jstring metadata_base_url, jint metadata_timeout_seconds, jobjectArray version_metadata_ids,
    jint web_seed_stall_timeout_seconds, jint web_seed_stall_rate_bytes,
    jint web_seed_dwell_seconds, jint web_seed_stall_limit, jint stall_timeout_seconds,
    jint max_parallel_torrents)
{
    // Everything stays zero unless Java supplied it: the C ABI reads zero and
    // NULL as "keep the current value", so an unset Java field costs nothing.
    NodestoneOptions options;
    std::memset(&options, 0, sizeof(options));
    options.manifest_ttl_seconds = manifest_ttl_seconds;
    options.connect_timeout_seconds = connect_timeout_seconds;
    options.request_timeout_seconds = request_timeout_seconds;
    options.max_manifest_bytes = max_manifest_bytes;
    options.max_torrent_bytes = max_torrent_bytes;
    options.max_sources_to_try = max_sources_to_try;
    options.enable_dht = enable_dht;
    options.enable_lsd = enable_lsd;
    options.max_web_seed_connections = max_web_seed_connections;
    options.source_filter = source_filter;
    options.fail_fast = fail_fast;
    options.upload_limits.rate_limit = static_cast<std::int64_t>(upload_rate_limit);
    options.upload_limits.daily_limit = static_cast<std::int64_t>(upload_daily_limit);

    std::string agent;
    if (to_utf8_optional(env, user_agent, agent)) options.user_agent = agent.c_str();
    std::string client_id_text;
    if (to_utf8_optional(env, client_id, client_id_text))
        options.client_id = client_id_text.c_str();
    if (env->ExceptionCheck()) return;

    ExtendedOptions extended;
    if (!extended.read(env, metadata_verification, metadata_base_url, metadata_timeout_seconds,
                       version_metadata_ids, web_seed_stall_timeout_seconds,
                       web_seed_stall_rate_bytes, web_seed_dwell_seconds,
                       web_seed_stall_limit, stall_timeout_seconds, max_parallel_torrents))
        return;
    extended.apply(options);

    NodestoneError error = fresh_error();
    int const status = nodestone_client_set_options(to_client(handle), &options, &error);
    if (status != NS_OK) throw_status(env, status, error);
}

extern "C" JNIEXPORT jstring JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeOptionsJson(JNIEnv* env, jclass, jlong handle)
{
    char* json = nullptr;
    NodestoneError error = fresh_error();
    int const status = nodestone_client_options_json(to_client(handle), &json, &error);
    if (status != NS_OK)
    {
        throw_status(env, status, error);
        return nullptr;
    }

    jstring const result = make_jstring(env, json);
    nodestone_string_free(json);
    return result;
}

extern "C" JNIEXPORT jobject JNICALL Java_io_nodestone_sdk_NodestoneClient_nativeSeedVersion(
    JNIEnv* env, jclass, jlong handle, jstring version_json, jstring seed_dir,
    jboolean fetch_missing_metadata)
{
    std::string const version = to_utf8(env, version_json);
    std::string seed_root;
    to_utf8_optional(env, seed_dir, seed_root);
    if (env->ExceptionCheck()) return nullptr;

    NodestoneSeedVersionResult seeded;
    std::memset(&seeded, 0, sizeof(seeded));

    NodestoneError error = fresh_error();
    int const status = nodestone_client_seed_version(
        to_client(handle), version.c_str(),
        seed_dir == nullptr ? nullptr : seed_root.c_str(),
        fetch_missing_metadata != JNI_FALSE ? 1 : 0, &seeded, &error);

    // Built before the free because every Java string is a copy out of the
    // result's own allocations.
    jobject const result =
        status == NS_OK && !env->ExceptionCheck() ? make_seed_version_result(env, seeded) : nullptr;
    nodestone_seed_version_result_free(&seeded);

    if (status != NS_OK)
    {
        throw_status(env, status, error);
        return nullptr;
    }
    return result;
}

extern "C" JNIEXPORT void JNICALL Java_io_nodestone_sdk_NodestoneClient_nativeDestroy(JNIEnv* env,
                                                                                      jclass,
                                                                                      jlong handle)
{
    if (handle == 0) return;
    // Destroy first so the SDK stops emitting before the listener reference goes
    // away; the C ABI guarantees no callback runs after destroy returns.
    nodestone_client_destroy(to_client(handle));
    unregister_client(handle, env);
}

extern "C" JNIEXPORT jlong JNICALL Java_io_nodestone_sdk_NodestoneClient_nativeRefreshManifest(
    JNIEnv* env, jclass, jlong handle)
{
    long long revision = -1;
    NodestoneError error = fresh_error();
    int const status =
        nodestone_client_refresh_manifest(to_client(handle), &revision, &error);
    if (status != NS_OK)
    {
        throw_status(env, status, error);
        return -1;
    }
    return static_cast<jlong>(revision);
}

extern "C" JNIEXPORT jlong JNICALL Java_io_nodestone_sdk_NodestoneClient_nativeLocalRevision(
    JNIEnv*, jclass, jlong handle)
{
    return static_cast<jlong>(nodestone_client_local_revision(to_client(handle)));
}

// ---------------------------------------------------------------------------
// io.nodestone.sdk.NodestoneClient — providers
// ---------------------------------------------------------------------------

extern "C" JNIEXPORT void JNICALL Java_io_nodestone_sdk_NodestoneClient_nativeAddProvider(
    JNIEnv* env, jclass, jlong handle, jstring namespace_id, jobjectArray urls,
    jobjectArray minisign_keys, jboolean allow_legacy)
{
    std::string const name = to_utf8(env, namespace_id);
    if (env->ExceptionCheck()) return;

    std::vector<std::string> url_list = to_string_vector(env, urls);
    std::vector<std::string> key_list = to_string_vector(env, minisign_keys);
    if (env->ExceptionCheck()) return;

    // The C provider borrows these; they outlive the call below.
    CStrArray url_pointers(url_list);
    CStrArray key_pointers(key_list);

    NodestoneProvider provider;
    std::memset(&provider, 0, sizeof(provider));
    provider.namespace_id = name.c_str();
    provider.urls = url_pointers.data();
    provider.url_count = url_list.size();
    provider.minisign_keys = key_pointers.data();
    provider.key_count = key_list.size();
    provider.allow_legacy_signatures = allow_legacy != JNI_FALSE ? 1 : 0;

    NodestoneError error = fresh_error();
    int const status = nodestone_client_add_provider(to_client(handle), &provider, &error);
    if (status != NS_OK) throw_status(env, status, error);
}

/**
 * Reads every provider out of the client, one flattened record per provider.
 *
 * <p>The layout of a record is {namespaceId, legacyFlag, urlCount, urls...,
 * keys...}; the explicit counts are what make the flat form readable again, and
 * decodeProviders() on the Java side is its only reader.
 */
extern "C" JNIEXPORT jobjectArray JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeProviderRecords(JNIEnv* env, jclass, jlong handle)
{
    if (!ensure_cache(env)) return nullptr;

    std::size_t const count = nodestone_client_provider_count(to_client(handle));
    jobjectArray records = env->NewObjectArray(static_cast<jsize>(count), g_cache.string_class,
                                               nullptr);
    if (records == nullptr) return nullptr;

    for (std::size_t i = 0; i < count; ++i)
    {
        NodestoneProviderInfo info;
        std::memset(&info, 0, sizeof(info));

        NodestoneError error = fresh_error();
        int const status = nodestone_client_provider_at(to_client(handle), i, &info, &error);
        if (status != NS_OK)
        {
            nodestone_provider_info_free(&info);
            throw_status(env, status, error);
            return nullptr;
        }

        auto const total = static_cast<jsize>(3 + info.url_count + info.key_count);
        jobjectArray record = env->NewObjectArray(total, g_cache.string_class, nullptr);
        if (record != nullptr)
        {
            auto put = [env, record](jsize position, std::string const& text) {
                jstring element = make_jstring(env, text);
                if (element == nullptr) return;
                env->SetObjectArrayElement(record, position, element);
                env->DeleteLocalRef(element);
            };

            put(0, info.namespace_id == nullptr ? std::string() : std::string(info.namespace_id));
            put(1, info.allow_legacy_signatures != 0 ? "1" : "0");
            put(2, std::to_string(info.url_count));
            jsize position = 3;
            for (std::size_t k = 0; k < info.url_count; ++k, ++position)
                put(position, info.urls[k] == nullptr ? std::string() : std::string(info.urls[k]));
            for (std::size_t k = 0; k < info.key_count; ++k, ++position)
                put(position,
                    info.minisign_keys[k] == nullptr ? std::string()
                                                     : std::string(info.minisign_keys[k]));
        }

        nodestone_provider_info_free(&info);
        if (record == nullptr) return nullptr;
        env->SetObjectArrayElement(records, static_cast<jsize>(i), record);
        env->DeleteLocalRef(record);
        if (env->ExceptionCheck()) return nullptr;
    }

    return records;
}

extern "C" JNIEXPORT jlong JNICALL Java_io_nodestone_sdk_NodestoneClient_nativeProviderRevision(
    JNIEnv* env, jclass, jlong handle, jstring namespace_id)
{
    if (namespace_id == nullptr) return -1;
    std::string const name = to_utf8(env, namespace_id);
    if (env->ExceptionCheck()) return -1;
    return static_cast<jlong>(nodestone_client_provider_revision(to_client(handle), name.c_str()));
}

// ---------------------------------------------------------------------------
// io.nodestone.sdk.NodestoneClient — resolution
// ---------------------------------------------------------------------------

extern "C" JNIEXPORT jobject JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeGetTorrentForUrl(JNIEnv* env, jclass, jlong handle,
                                                             jstring orig_url)
{
    if (!ensure_cache(env)) return nullptr;

    std::string const url = to_utf8(env, orig_url);
    if (env->ExceptionCheck()) return nullptr;

    NodestoneDeliveryResult result;
    std::memset(&result, 0, sizeof(result));
    NodestoneError error = fresh_error();
    int const status = nodestone_client_get_torrent_for_url(to_client(handle), url.c_str(),
                                                            &result, &error);
    if (status != NS_OK)
    {
        nodestone_delivery_result_free(&result);
        throw_status(env, status, error);
        return nullptr;
    }

    jobject built = make_delivery_result(env, result);
    nodestone_delivery_result_free(&result);
    return built;
}

extern "C" JNIEXPORT jobject JNICALL Java_io_nodestone_sdk_NodestoneClient_nativeGetTorrent(
    JNIEnv* env, jclass, jlong handle, jstring torrenthash, jstring target_path)
{
    if (!ensure_cache(env)) return nullptr;

    std::string const hash = to_utf8(env, torrenthash);
    std::string path;
    bool const has_path = to_utf8_optional(env, target_path, path);
    if (env->ExceptionCheck()) return nullptr;

    NodestoneDeliveryResult result;
    std::memset(&result, 0, sizeof(result));
    NodestoneError error = fresh_error();
    int const status =
        nodestone_client_get_torrent(to_client(handle), hash.c_str(),
                                     has_path ? path.c_str() : nullptr, &result, &error);
    if (status != NS_OK)
    {
        nodestone_delivery_result_free(&result);
        throw_status(env, status, error);
        return nullptr;
    }

    jobject built = make_delivery_result(env, result);
    nodestone_delivery_result_free(&result);
    return built;
}

extern "C" JNIEXPORT jobjectArray JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeListTorrents(JNIEnv* env, jclass, jlong handle)
{
    if (!ensure_cache(env)) return nullptr;

    NodestoneTorrentListingResult result;
    std::memset(&result, 0, sizeof(result));
    NodestoneError error = fresh_error();
    int const status = nodestone_client_list_torrents(to_client(handle), &result, &error);
    if (status != NS_OK)
    {
        nodestone_torrent_listing_free(&result);
        throw_status(env, status, error);
        return nullptr;
    }

    auto const count = static_cast<jsize>(result.count);
    jobjectArray listings = env->NewObjectArray(count, g_cache.torrent_listing_class, nullptr);
    if (listings == nullptr)
    {
        // OutOfMemoryError is pending; the C strings still have to go back.
        nodestone_torrent_listing_free(&result);
        return nullptr;
    }

    for (jsize i = 0; i < count; ++i)
    {
        NodestoneTorrentListing const& listing = result.torrents[i];

        // Every string must be copied into Java before the listing array is
        // freed: the C strings belong to the result, not to the JVM.
        jstring hash = make_jstring(env, listing.torrenthash == nullptr
                                                ? std::string()
                                                : std::string(listing.torrenthash));
        jstring name = make_jstring(env, listing.name == nullptr ? std::string()
                                                                 : std::string(listing.name));
        jstring kind = make_jstring(env, listing.delivery_kind == nullptr
                                                ? std::string()
                                                : std::string(listing.delivery_kind));
        jstring url = make_jstring(env, listing.torrent_url == nullptr
                                                ? std::string()
                                                : std::string(listing.torrent_url));
        jstring magnet = make_jstring(env, listing.magnet == nullptr
                                                  ? std::string()
                                                  : std::string(listing.magnet));

        jobject entry = nullptr;
        if (hash != nullptr && name != nullptr && kind != nullptr && url != nullptr &&
            magnet != nullptr)
        {
            entry = env->NewObject(g_cache.torrent_listing_class, g_cache.torrent_listing_ctor,
                                   hash, name, kind, url, magnet,
                                   static_cast<jlong>(listing.total_size));
        }

        if (hash != nullptr) env->DeleteLocalRef(hash);
        if (name != nullptr) env->DeleteLocalRef(name);
        if (kind != nullptr) env->DeleteLocalRef(kind);
        if (url != nullptr) env->DeleteLocalRef(url);
        if (magnet != nullptr) env->DeleteLocalRef(magnet);

        if (entry == nullptr)
        {
            nodestone_torrent_listing_free(&result);
            return nullptr;
        }

        env->SetObjectArrayElement(listings, i, entry);
        env->DeleteLocalRef(entry);
        if (env->ExceptionCheck())
        {
            nodestone_torrent_listing_free(&result);
            return nullptr;
        }
    }

    nodestone_torrent_listing_free(&result);
    return listings;
}

extern "C" JNIEXPORT jstring JNICALL Java_io_nodestone_sdk_NodestoneClient_nativeGetFile(
    JNIEnv* env, jclass, jlong handle, jstring orig_url, jstring target_path)
{
    std::string const url = to_utf8(env, orig_url);
    std::string path;
    bool const has_path = to_utf8_optional(env, target_path, path);
    if (env->ExceptionCheck()) return nullptr;

    char* local_path = nullptr;
    NodestoneError error = fresh_error();
    int const status = nodestone_client_get_file(to_client(handle), url.c_str(),
                                                 has_path ? path.c_str() : nullptr, &local_path,
                                                 &error);
    if (status != NS_OK)
    {
        nodestone_string_free(local_path);
        throw_status(env, status, error);
        return nullptr;
    }

    jstring result = make_jstring(env, local_path == nullptr ? std::string() : local_path);
    nodestone_string_free(local_path);
    return result;
}

extern "C" JNIEXPORT jobject JNICALL Java_io_nodestone_sdk_NodestoneClient_nativeGetFiles(
    JNIEnv* env, jclass, jlong handle, jobjectArray orig_urls)
{
    if (!ensure_cache(env)) return nullptr;

    std::vector<std::string> url_list = to_string_vector(env, orig_urls);
    if (env->ExceptionCheck()) return nullptr;
    CStrArray pointers(url_list);

    NodestoneBatchResult result;
    std::memset(&result, 0, sizeof(result));
    NodestoneError error = fresh_error();
    int const status = nodestone_client_get_files(to_client(handle), pointers.data(),
                                                  url_list.size(), &result, &error);
    if (status != NS_OK)
    {
        nodestone_batch_result_free(&result);
        throw_status(env, status, error);
        return nullptr;
    }

    jobject built = make_batch_result(env, result);
    nodestone_batch_result_free(&result);
    return built;
}

// ---------------------------------------------------------------------------
// io.nodestone.sdk.NodestoneClient — downloads
// ---------------------------------------------------------------------------

extern "C" JNIEXPORT jobject JNICALL Java_io_nodestone_sdk_NodestoneClient_nativeDownloadFiles(
    JNIEnv* env, jclass, jlong handle, jobjectArray identifiers, jobjectArray target_paths,
    jobject listener)
{
    if (!ensure_cache(env)) return nullptr;

    ProgressContext progress;
    if (!prepare_progress(env, listener, progress))
    {
        clear_progress(env, progress);
        if (!env->ExceptionCheck())
            throw_nodestone(env, NS_ERROR_INVALID_ARGUMENT,
                            "the progress listener has no boolean onProgress(Progress)", {}, {},
                            -1);
        return nullptr;
    }

    RequestArray requests(env, identifiers, target_paths);
    if (env->ExceptionCheck())
    {
        clear_progress(env, progress);
        return nullptr;
    }

    NodestoneBatchResult result;
    std::memset(&result, 0, sizeof(result));
    NodestoneError error = fresh_error();
    int const status = nodestone_client_download_files(
        to_client(handle), requests.data(), requests.size(),
        progress.listener == nullptr ? nullptr : callback_progress, &progress,
        nullptr /* cancellation is expressed by returning non-zero from the callback */, &result,
        &error);

    // The SDK has cleared its callback pointer by now, so the context can go.
    bool const listener_threw = progress.listener_threw;
    clear_progress(env, progress);

    if (status != NS_OK)
    {
        nodestone_batch_result_free(&result);
        // A listener that threw produced NS_ERROR_CANCELLED; its own exception
        // is the more useful one and clear_progress() has already thrown it.
        if (!env->ExceptionCheck()) throw_status(env, status, error);
        return nullptr;
    }
    if (listener_threw) return nullptr;

    jobject built = make_batch_result(env, result);
    nodestone_batch_result_free(&result);
    return built;
}

extern "C" JNIEXPORT jobject JNICALL Java_io_nodestone_sdk_NodestoneClient_nativeFetchFiles(
    JNIEnv* env, jclass, jlong handle, jobjectArray orig_urls, jobject listener)
{
    if (!ensure_cache(env)) return nullptr;

    ProgressContext progress;
    if (!prepare_progress(env, listener, progress))
    {
        clear_progress(env, progress);
        if (!env->ExceptionCheck())
            throw_nodestone(env, NS_ERROR_INVALID_ARGUMENT,
                            "the progress listener has no boolean onProgress(Progress)", {}, {},
                            -1);
        return nullptr;
    }

    std::vector<std::string> url_list = to_string_vector(env, orig_urls);
    if (env->ExceptionCheck())
    {
        clear_progress(env, progress);
        return nullptr;
    }
    CStrArray pointers(url_list);

    NodestoneBatchResult result;
    std::memset(&result, 0, sizeof(result));
    NodestoneError error = fresh_error();
    int const status = nodestone_client_fetch_files(
        to_client(handle), pointers.data(), url_list.size(),
        progress.listener == nullptr ? nullptr : callback_progress, &progress, nullptr, &result,
        &error);

    bool const listener_threw = progress.listener_threw;
    clear_progress(env, progress);

    if (status != NS_OK)
    {
        nodestone_batch_result_free(&result);
        if (!env->ExceptionCheck()) throw_status(env, status, error);
        return nullptr;
    }
    if (listener_threw) return nullptr;

    jobject built = make_batch_result(env, result);
    nodestone_batch_result_free(&result);
    return built;
}

// ---------------------------------------------------------------------------
// io.nodestone.sdk.NodestoneClient — seeding
// ---------------------------------------------------------------------------

extern "C" JNIEXPORT jstring JNICALL Java_io_nodestone_sdk_NodestoneClient_nativeSeedTorrent(
    JNIEnv* env, jclass, jlong handle, jstring torrent_file, jstring save_path,
    jstring content_path)
{
    std::string const torrent = to_utf8(env, torrent_file);
    std::string save;
    bool const has_save = to_utf8_optional(env, save_path, save);
    std::string content;
    bool const has_content = to_utf8_optional(env, content_path, content);
    if (env->ExceptionCheck()) return nullptr;

    char* hash = nullptr;
    NodestoneError error = fresh_error();
    int const status = nodestone_client_seed_torrent(
        to_client(handle), torrent.c_str(), has_save ? save.c_str() : nullptr,
        has_content ? content.c_str() : nullptr, &hash, &error);
    if (status != NS_OK)
    {
        nodestone_string_free(hash);
        throw_status(env, status, error);
        return nullptr;
    }

    jstring result = make_jstring(env, hash == nullptr ? std::string() : hash);
    nodestone_string_free(hash);
    return result;
}

extern "C" JNIEXPORT jobject JNICALL Java_io_nodestone_sdk_NodestoneClient_nativeSeedStatus(
    JNIEnv* env, jclass, jlong handle, jstring torrenthash)
{
    std::string const hash = to_utf8(env, torrenthash);
    if (env->ExceptionCheck()) return nullptr;

    NodestoneSeedStatus status_values;
    std::memset(&status_values, 0, sizeof(status_values));
    NodestoneError error = fresh_error();
    int const status = nodestone_client_seed_status(to_client(handle), hash.c_str(),
                                                    &status_values, &error);
    if (status != NS_OK)
    {
        throw_status(env, status, error);
        return nullptr;
    }
    return make_seed_status(env, status_values);
}

extern "C" JNIEXPORT void JNICALL Java_io_nodestone_sdk_NodestoneClient_nativePauseSeed(
    JNIEnv* env, jclass, jlong handle, jstring torrenthash)
{
    std::string const hash = to_utf8(env, torrenthash);
    if (env->ExceptionCheck()) return;

    NodestoneError error = fresh_error();
    int const status = nodestone_client_pause_seed(to_client(handle), hash.c_str(), &error);
    if (status != NS_OK) throw_status(env, status, error);
}

extern "C" JNIEXPORT void JNICALL Java_io_nodestone_sdk_NodestoneClient_nativeResumeSeed(
    JNIEnv* env, jclass, jlong handle, jstring torrenthash)
{
    std::string const hash = to_utf8(env, torrenthash);
    if (env->ExceptionCheck()) return;

    NodestoneError error = fresh_error();
    int const status = nodestone_client_resume_seed(to_client(handle), hash.c_str(), &error);
    if (status != NS_OK) throw_status(env, status, error);
}

extern "C" JNIEXPORT jobject JNICALL Java_io_nodestone_sdk_NodestoneClient_nativeServiceSeed(
    JNIEnv* env, jclass, jlong handle, jstring torrenthash, jint run_for_ms)
{
    std::string const hash = to_utf8(env, torrenthash);
    if (env->ExceptionCheck()) return nullptr;

    NodestoneSeedStatus status_values;
    std::memset(&status_values, 0, sizeof(status_values));
    NodestoneError error = fresh_error();
    int const status = nodestone_client_service_seed(to_client(handle), hash.c_str(),
                                                     static_cast<int>(run_for_ms),
                                                     &status_values, &error);
    if (status != NS_OK)
    {
        throw_status(env, status, error);
        return nullptr;
    }
    return make_seed_status(env, status_values);
}

extern "C" JNIEXPORT void JNICALL Java_io_nodestone_sdk_NodestoneClient_nativeStopSeed(
    JNIEnv* env, jclass, jlong handle, jstring torrenthash)
{
    std::string const hash = to_utf8(env, torrenthash);
    if (env->ExceptionCheck()) return;

    NodestoneError error = fresh_error();
    int const status = nodestone_client_stop_seed(to_client(handle), hash.c_str(), &error);
    if (status != NS_OK) throw_status(env, status, error);

}

extern "C" JNIEXPORT void JNICALL Java_io_nodestone_sdk_NodestoneClient_nativeSetUploadLimits(
    JNIEnv* env, jclass, jlong handle, jlong rate_limit, jlong daily_limit)
{
    NodestoneUploadLimits limits;
    std::memset(&limits, 0, sizeof(limits));
    limits.rate_limit = rate_limit;
    limits.daily_limit = daily_limit;

    NodestoneError error = fresh_error();
    int const status =
        nodestone_client_set_upload_limits(to_client(handle), &limits, &error);
    if (status != NS_OK) throw_status(env, status, error);
}

extern "C" JNIEXPORT jlongArray JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeUploadLimits(JNIEnv* env, jclass, jlong handle)
{
    NodestoneUploadLimits limits;
    std::memset(&limits, 0, sizeof(limits));
    NodestoneError error = fresh_error();
    int const status = nodestone_client_upload_limits(to_client(handle), &limits, &error);
    if (status != NS_OK)
    {
        throw_status(env, status, error);
        return nullptr;
    }


    jlong const values[2] = {static_cast<jlong>(limits.rate_limit),
                             static_cast<jlong>(limits.daily_limit)};
    jlongArray result = env->NewLongArray(2);
    if (result != nullptr) env->SetLongArrayRegion(result, 0, 2, values);
    return result;
}

extern "C" JNIEXPORT jlong JNICALL Java_io_nodestone_sdk_NodestoneClient_nativeUploadedToday(
    JNIEnv*, jclass, jlong handle)
{
    return static_cast<jlong>(nodestone_client_uploaded_today(to_client(handle)));
}

extern "C" JNIEXPORT jlong JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeRemainingDailyUpload(JNIEnv*, jclass, jlong handle)
{
    return static_cast<jlong>(nodestone_client_remaining_daily_upload(to_client(handle)));
}

// ---------------------------------------------------------------------------
// io.nodestone.sdk.NodestoneClient — housekeeping
// ---------------------------------------------------------------------------

extern "C" JNIEXPORT void JNICALL Java_io_nodestone_sdk_NodestoneClient_nativePrune(
    JNIEnv* env, jclass, jlong handle)
{
    NodestoneError error = fresh_error();
    int const status = nodestone_client_prune(to_client(handle), &error);
    if (status != NS_OK) throw_status(env, status, error);
}

extern "C" JNIEXPORT jlong JNICALL Java_io_nodestone_sdk_NodestoneClient_nativeCacheSize(
    JNIEnv*, jclass, jlong handle)
{
    return static_cast<jlong>(nodestone_client_cache_size(to_client(handle)));
}

extern "C" JNIEXPORT jstring JNICALL Java_io_nodestone_sdk_NodestoneClient_nativeDiagnostics(
    JNIEnv* env, jclass, jlong handle)
{
    char* text = nullptr;
    NodestoneError error = fresh_error();
    int const status = nodestone_client_diagnostics(to_client(handle), &text, &error);
    if (status != NS_OK)
    {
        nodestone_string_free(text);
        throw_status(env, status, error);
        return nullptr;
    }

    jstring result = make_jstring(env, text == nullptr ? std::string() : text);
    nodestone_string_free(text);
    return result;
}

extern "C" JNIEXPORT void JNICALL Java_io_nodestone_sdk_NodestoneClient_nativeShutdown(
    JNIEnv*, jclass, jlong handle)
{
    // Documented as best-effort; the C ABI already swallows everything here.
    nodestone_client_shutdown(to_client(handle));
}

extern "C" JNIEXPORT void JNICALL Java_io_nodestone_sdk_NodestoneClient_nativeSetLogCallback(
    JNIEnv* env, jclass, jlong handle, jobject listener)
{
    ClientContext* context = find_client(handle);
    if (context == nullptr) return;

    if (context->log_listener != nullptr)
    {
        env->DeleteGlobalRef(context->log_listener);
        context->log_listener = nullptr;
        context->log_method = nullptr;
    }

    if (listener == nullptr)
    {
        nodestone_client_set_log_callback(to_client(handle), nullptr, context);
        return;
    }

    jclass listener_class = env->GetObjectClass(listener);
    if (listener_class == nullptr) return;
    jmethodID const method =
        env->GetMethodID(listener_class, "onLog", "(ILjava/lang/String;)V");
    env->DeleteLocalRef(listener_class);
    if (method == nullptr)
    {
        if (!env->ExceptionCheck())
            throw_nodestone(env, NS_ERROR_INVALID_ARGUMENT,
                            "the log listener has no void onLog(int, String)", {}, {}, -1);
        return;
    }

    JavaVM* vm = nullptr;
    if (env->GetJavaVM(&vm) == JNI_OK) context->vm = vm;

    context->log_listener = env->NewGlobalRef(listener);
    context->log_method = method;
    if (context->log_listener == nullptr)
    {
        throw_nodestone(env, NS_ERROR_INTERNAL, "could not retain the log listener", {}, {}, -1);
        return;
    }

    nodestone_client_set_log_callback(to_client(handle), callback_log, context);
}
