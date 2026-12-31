// JNI bridge between the Java binding and the Nodestone JSON C ABI.
// SPDX-License-Identifier: Apache-2.0

#include <jni.h>

#include <nodestone/nodestone.h>
#include <nlohmann/json.hpp>

#include <algorithm>
#include <atomic>
#include <cstdint>
#include <cstring>
#include <memory>
#include <mutex>
#include <optional>
#include <string>
#include <unordered_map>
#include <utility>
#include <vector>

using json = nlohmann::json;

namespace {

// ---------------------------------------------------------------------------
// Java string helpers. JNI's modified UTF-8 cannot represent supplementary
// characters, so conversion goes through UTF-16 / standard UTF-8 explicitly.
// ---------------------------------------------------------------------------

void append_utf8(std::string& out, uint32_t cp) {
    if (cp <= 0x7F) {
        out.push_back(static_cast<char>(cp));
    } else if (cp <= 0x7FF) {
        out.push_back(static_cast<char>(0xC0 | (cp >> 6)));
        out.push_back(static_cast<char>(0x80 | (cp & 0x3F)));
    } else if (cp <= 0xFFFF) {
        out.push_back(static_cast<char>(0xE0 | (cp >> 12)));
        out.push_back(static_cast<char>(0x80 | ((cp >> 6) & 0x3F)));
        out.push_back(static_cast<char>(0x80 | (cp & 0x3F)));
    } else {
        out.push_back(static_cast<char>(0xF0 | (cp >> 18)));
        out.push_back(static_cast<char>(0x80 | ((cp >> 12) & 0x3F)));
        out.push_back(static_cast<char>(0x80 | ((cp >> 6) & 0x3F)));
        out.push_back(static_cast<char>(0x80 | (cp & 0x3F)));
    }
}

std::string jstring_to_string(JNIEnv* env, jstring value) {
    if (value == nullptr) {
        return {};
    }
    const jsize length = env->GetStringLength(value);
    std::vector<jchar> chars(static_cast<size_t>(length));
    if (length > 0) {
        env->GetStringRegion(value, 0, length, chars.data());
    }
    std::string out;
    out.reserve(static_cast<size_t>(length));
    for (jsize i = 0; i < length; ++i) {
        uint32_t cp = static_cast<uint32_t>(chars[static_cast<size_t>(i)]);
        if (cp >= 0xD800 && cp <= 0xDBFF && i + 1 < length) {
            const uint32_t low = static_cast<uint32_t>(chars[static_cast<size_t>(i + 1)]);
            if (low >= 0xDC00 && low <= 0xDFFF) {
                cp = 0x10000 + ((cp - 0xD800) << 10) + (low - 0xDC00);
                ++i;
            } else {
                cp = 0xFFFD;
            }
        } else if (cp >= 0xD800 && cp <= 0xDFFF) {
            cp = 0xFFFD;
        }
        append_utf8(out, cp);
    }
    return out;
}

jstring utf8_to_jstring(JNIEnv* env, const std::string& value) {
    std::vector<jchar> units;
    units.reserve(value.size());
    size_t i = 0;
    while (i < value.size()) {
        const auto b = static_cast<unsigned char>(value[i]);
        uint32_t cp = 0;
        size_t extra = 0;
        if (b < 0x80) {
            cp = b;
        } else if ((b & 0xE0) == 0xC0) {
            cp = b & 0x1F;
            extra = 1;
        } else if ((b & 0xF0) == 0xE0) {
            cp = b & 0x0F;
            extra = 2;
        } else if ((b & 0xF8) == 0xF0) {
            cp = b & 0x07;
            extra = 3;
        } else {
            units.push_back(static_cast<jchar>(0xFFFD));
            ++i;
            continue;
        }
        if (i + extra >= value.size()) {
            units.push_back(static_cast<jchar>(0xFFFD));
            ++i;
            continue;
        }
        bool ok = true;
        for (size_t k = 1; k <= extra; ++k) {
            const auto next = static_cast<unsigned char>(value[i + k]);
            if ((next & 0xC0) != 0x80) {
                ok = false;
                break;
            }
            cp = (cp << 6) | (next & 0x3F);
        }
        if (!ok || cp > 0x10FFFF || (cp >= 0xD800 && cp <= 0xDFFF)
            || (extra == 1 && cp < 0x80) || (extra == 2 && cp < 0x800)
            || (extra == 3 && cp < 0x10000)) {
            units.push_back(static_cast<jchar>(0xFFFD));
            ++i;
            continue;
        }
        i += extra + 1;
        if (cp <= 0xFFFF) {
            units.push_back(static_cast<jchar>(cp));
        } else {
            cp -= 0x10000;
            units.push_back(static_cast<jchar>(0xD800 + (cp >> 10)));
            units.push_back(static_cast<jchar>(0xDC00 + (cp & 0x3FF)));
        }
    }
    static const jchar empty_unit = 0;
    return env->NewString(units.empty() ? &empty_unit : units.data(),
                          static_cast<jsize>(units.size()));
}

std::vector<std::string> jstring_array(JNIEnv* env, jobjectArray array) {
    std::vector<std::string> out;
    if (array == nullptr) {
        return out;
    }
    const jsize length = env->GetArrayLength(array);
    out.reserve(static_cast<size_t>(length));
    for (jsize i = 0; i < length; ++i) {
        auto element = static_cast<jstring>(env->GetObjectArrayElement(array, i));
        out.push_back(jstring_to_string(env, element));
        if (element != nullptr) {
            env->DeleteLocalRef(element);
        }
    }
    return out;
}

std::vector<std::optional<std::string>> joptional_string_array(JNIEnv* env,
                                                               jobjectArray array) {
    std::vector<std::optional<std::string>> out;
    if (array == nullptr) {
        return out;
    }
    const jsize length = env->GetArrayLength(array);
    out.reserve(static_cast<size_t>(length));
    for (jsize i = 0; i < length; ++i) {
        auto element = static_cast<jstring>(env->GetObjectArrayElement(array, i));
        if (element == nullptr) {
            out.emplace_back(std::nullopt);
        } else {
            out.emplace_back(jstring_to_string(env, element));
            env->DeleteLocalRef(element);
        }
    }
    return out;
}

jobjectArray new_string_array(JNIEnv* env, const std::vector<std::string>& values);
jobjectArray new_string_array(JNIEnv* env, jclass cls, const std::vector<std::string>& values);

// ---------------------------------------------------------------------------
// JSON accessors (tolerant of missing fields).
// ---------------------------------------------------------------------------

int json_i32(const json& value, const char* key, int fallback = 0) {
    const auto it = value.find(key);
    if (it == value.end() || it->is_null() || !it->is_number()) {
        return fallback;
    }
    if (it->is_number_unsigned()) {
        return static_cast<int>(it->get<uint64_t>());
    }
    if (it->is_number_integer()) {
        return static_cast<int>(it->get<int64_t>());
    }
    return static_cast<int>(it->get<double>());
}

int64_t json_i64(const json& value, const char* key, int64_t fallback = 0) {
    const auto it = value.find(key);
    if (it == value.end() || it->is_null() || !it->is_number()) {
        return fallback;
    }
    if (it->is_number_unsigned()) {
        return static_cast<int64_t>(it->get<uint64_t>());
    }
    if (it->is_number_integer()) {
        return it->get<int64_t>();
    }
    return static_cast<int64_t>(it->get<double>());
}

uint64_t json_u64(const json& value, const char* key, uint64_t fallback = 0) {
    const auto it = value.find(key);
    if (it == value.end() || it->is_null() || !it->is_number()) {
        return fallback;
    }
    if (it->is_number_unsigned()) {
        return it->get<uint64_t>();
    }
    if (it->is_number_integer()) {
        return static_cast<uint64_t>(it->get<int64_t>());
    }
    return static_cast<uint64_t>(it->get<double>());
}

double json_f64(const json& value, const char* key, double fallback = 0.0) {
    const auto it = value.find(key);
    if (it == value.end() || it->is_null() || !it->is_number()) {
        return fallback;
    }
    return it->get<double>();
}

bool json_bool(const json& value, const char* key, bool fallback = false) {
    const auto it = value.find(key);
    if (it == value.end() || !it->is_boolean()) {
        return fallback;
    }
    return it->get<bool>();
}

std::string json_str(const json& value, const char* key, const std::string& fallback = {}) {
    const auto it = value.find(key);
    if (it == value.end() || !it->is_string()) {
        return fallback;
    }
    return it->get<std::string>();
}

bool json_has_string(const json& value, const char* key) {
    const auto it = value.find(key);
    return it != value.end() && it->is_string();
}

// ---------------------------------------------------------------------------
// Error handling.
// ---------------------------------------------------------------------------

struct JavaError {
    int code = 99;
    std::string message = "Nodestone operation failed";
    std::string orig_url;
    std::string nsfid;
    long long local_revision = -1;
    bool has_orig = false;
    bool has_nsfid = false;

    JavaError() = default;
    JavaError(int c, std::string m) : code(c), message(std::move(m)) {}
};

JavaError error_from_json(const json& value) {
    JavaError error;
    if (!value.is_object()) {
        error.message = value.dump();
        return error;
    }
    error.code = json_i32(value, "code", 99);
    error.message = json_str(value, "message", "Nodestone operation failed");
    if (json_has_string(value, "orig_url")) {
        error.orig_url = json_str(value, "orig_url");
        error.has_orig = true;
    }
    if (json_has_string(value, "nsfid")) {
        error.nsfid = json_str(value, "nsfid");
        error.has_nsfid = true;
    }
    error.local_revision = json_i64(value, "local_revision", -1);
    return error;
}

// ---------------------------------------------------------------------------
// JNI class/method cache.
// ---------------------------------------------------------------------------

struct JavaCache {
    bool ready = false;
    jclass string_class = nullptr;
    jclass string_array_class = nullptr;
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
    jclass seed_version_class = nullptr;
    jmethodID seed_version_from_native = nullptr;
    jclass seed_plan_class = nullptr;
    jmethodID seed_plan_from_native = nullptr;
    jclass progress_class = nullptr;
    jmethodID progress_ctor = nullptr;
    jclass upload_policy_class = nullptr;
    jmethodID upload_policy_of = nullptr;
    jmethodID log_on_log = nullptr;
    jmethodID progress_on_progress = nullptr;
};

JavaCache g_cache;
std::mutex g_cache_mutex;
JavaVM* g_vm = nullptr;

bool init_cache(JNIEnv* env) {
    std::lock_guard<std::mutex> lock(g_cache_mutex);
    if (g_cache.ready) {
        return true;
    }
    if (g_vm == nullptr && env->GetJavaVM(&g_vm) != JNI_OK) {
        g_vm = nullptr;
    }
    std::string failure;

    auto find_global = [&](const char* name) -> jclass {
        jclass local = env->FindClass(name);
        if (local == nullptr) {
            if (env->ExceptionCheck()) {
                env->ExceptionClear();
            }
            failure = std::string("Java class not found: ") + name;
            return nullptr;
        }
        auto global = static_cast<jclass>(env->NewGlobalRef(local));
        env->DeleteLocalRef(local);
        if (global == nullptr) {
            failure = std::string("could not create global reference for ") + name;
        }
        return global;
    };
    auto method = [&](jclass cls, const char* name, const char* signature,
                      bool is_static = false) -> jmethodID {
        if (cls == nullptr) {
            return nullptr;
        }
        jmethodID id = is_static ? env->GetStaticMethodID(cls, name, signature)
                                 : env->GetMethodID(cls, name, signature);
        if (id == nullptr) {
            if (env->ExceptionCheck()) {
                env->ExceptionClear();
            }
            failure = std::string("Java method not found: ") + name + signature;
        }
        return id;
    };

    g_cache.string_class = find_global("java/lang/String");
    g_cache.string_array_class = find_global("[Ljava/lang/String;");
    g_cache.exception_class = find_global("io/nodestone/sdk/NodestoneException");
    g_cache.delivery_result_class = find_global("io/nodestone/sdk/DeliveryResult");
    g_cache.torrent_meta_class = find_global("io/nodestone/sdk/TorrentMeta");
    g_cache.torrent_listing_class = find_global("io/nodestone/sdk/TorrentListing");
    g_cache.batch_result_class = find_global("io/nodestone/sdk/BatchResult");
    g_cache.seed_status_class = find_global("io/nodestone/sdk/SeedStatus");
    g_cache.seed_version_class = find_global("io/nodestone/sdk/SeedVersionResult");
    g_cache.seed_plan_class = find_global("io/nodestone/sdk/SeedPlan");
    g_cache.progress_class = find_global("io/nodestone/sdk/Progress");
    g_cache.upload_policy_class = find_global("io/nodestone/sdk/UploadPolicy");
    jclass log_listener_class = find_global("io/nodestone/sdk/LogListener");
    jclass progress_listener_class = find_global("io/nodestone/sdk/ProgressListener");

    if (!failure.empty()) {
        if (env->ExceptionCheck()) {
            env->ExceptionClear();
        }
        env->ThrowNew(env->FindClass("java/lang/RuntimeException"), failure.c_str());
        return false;
    }

    g_cache.exception_ctor = method(g_cache.exception_class, "<init>",
                                    "(ILjava/lang/String;Ljava/lang/String;Ljava/lang/String;J)V");
    g_cache.delivery_of_torrent = method(
            g_cache.delivery_result_class, "ofTorrent",
            "(Lio/nodestone/sdk/TorrentMeta;)Lio/nodestone/sdk/DeliveryResult;", true);
    g_cache.delivery_of_file = method(
            g_cache.delivery_result_class, "ofFile",
            "(Ljava/lang/String;)Lio/nodestone/sdk/DeliveryResult;", true);
    g_cache.torrent_meta_from_native = method(
            g_cache.torrent_meta_class, "fromNative",
            "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;IIJZ[I[J[Z"
            "[Ljava/lang/String;[Ljava/lang/String;[Ljava/lang/String;)"
            "Lio/nodestone/sdk/TorrentMeta;",
            true);
    g_cache.torrent_listing_ctor = method(
            g_cache.torrent_listing_class, "<init>",
            "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;"
            "Ljava/lang/String;Ljava/lang/String;J)V");
    g_cache.batch_result_from_native = method(
            g_cache.batch_result_class, "fromNative",
            "([Ljava/lang/String;[Ljava/lang/String;[Ljava/lang/String;[Ljava/lang/String;"
            "[Ljava/lang/String;[III)Lio/nodestone/sdk/BatchResult;",
            true);
    g_cache.seed_status_from_native = method(
            g_cache.seed_status_class, "fromNative",
            "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;FJJJJDDIII)"
            "Lio/nodestone/sdk/SeedStatus;",
            true);
    g_cache.seed_version_from_native = method(
            g_cache.seed_version_class, "fromNative",
            "(Ljava/lang/String;JJJJ[Ljava/lang/String;[Ljava/lang/String;[Ljava/lang/String;)"
            "Lio/nodestone/sdk/SeedVersionResult;",
            true);
    g_cache.seed_plan_from_native = method(
            g_cache.seed_plan_class, "fromNative",
            "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;[I"
            "[Ljava/lang/String;[Ljava/lang/String;[J[J[Z[I[I)"
            "Lio/nodestone/sdk/SeedPlan;",
            true);
    g_cache.progress_ctor = method(
            g_cache.progress_class, "<init>",
            "(IIJJLjava/lang/String;DDDIIIJJ)V");
    g_cache.upload_policy_of = method(
            g_cache.upload_policy_class, "of", "(ZZZ)Lio/nodestone/sdk/UploadPolicy;", true);
    g_cache.log_on_log = method(log_listener_class, "onLog", "(ILjava/lang/String;)V");
    g_cache.progress_on_progress = method(
            progress_listener_class, "onProgress", "(Lio/nodestone/sdk/Progress;)Z");

    if (failure.empty()) {
        g_cache.ready = true;
    }
    if (!failure.empty()) {
        if (env->ExceptionCheck()) {
            env->ExceptionClear();
        }
        env->ThrowNew(env->FindClass("java/lang/RuntimeException"), failure.c_str());
    }
    return g_cache.ready;
}

void throw_nodestone(JNIEnv* env, const JavaError& error) {
    if (env->ExceptionCheck()) {
        return;
    }
    jstring message = utf8_to_jstring(env, error.message);
    jstring orig = error.has_orig ? utf8_to_jstring(env, error.orig_url) : nullptr;
    jstring nsfid = error.has_nsfid ? utf8_to_jstring(env, error.nsfid) : nullptr;
    jobject exception = env->NewObject(g_cache.exception_class, g_cache.exception_ctor,
                                       static_cast<jint>(error.code), message, orig, nsfid,
                                       static_cast<jlong>(error.local_revision));
    if (message != nullptr) env->DeleteLocalRef(message);
    if (orig != nullptr) env->DeleteLocalRef(orig);
    if (nsfid != nullptr) env->DeleteLocalRef(nsfid);
    if (exception != nullptr) {
        env->Throw(static_cast<jthrowable>(exception));
        env->DeleteLocalRef(exception);
    }
}

void throw_std(JNIEnv* env, const std::exception& error) {
    throw_nodestone(env, JavaError(99, error.what()));
}

jobjectArray new_string_array(JNIEnv* env, jclass cls, const std::vector<std::string>& values) {
    jobjectArray array = env->NewObjectArray(static_cast<jsize>(values.size()), cls, nullptr);
    if (array == nullptr) {
        return nullptr;
    }
    for (size_t i = 0; i < values.size(); ++i) {
        jstring value = utf8_to_jstring(env, values[i]);
        if (value == nullptr) {
            return array;
        }
        env->SetObjectArrayElement(array, static_cast<jsize>(i), value);
        env->DeleteLocalRef(value);
        if (env->ExceptionCheck()) {
            return array;
        }
    }
    return array;
}

jobjectArray new_string_array(JNIEnv* env, const std::vector<std::string>& values) {
    // Element class must be java.lang.String: passing the String[] class here
    // would build a String[][] and every SetObjectArrayElement(jstring) would
    // throw ArrayStoreException. Callers that need a String[][] outer array
    // (e.g. provider records) use NewObjectArray with g_cache.string_array_class
    // directly and fill rows with this helper.
    return new_string_array(env, g_cache.string_class, values);
}

jintArray new_int_array(JNIEnv* env, const std::vector<jint>& values) {
    jintArray array = env->NewIntArray(static_cast<jsize>(values.size()));
    if (array != nullptr && !values.empty()) {
        env->SetIntArrayRegion(array, 0, static_cast<jsize>(values.size()), values.data());
    }
    return array;
}

jlongArray new_long_array(JNIEnv* env, const std::vector<jlong>& values) {
    jlongArray array = env->NewLongArray(static_cast<jsize>(values.size()));
    if (array != nullptr && !values.empty()) {
        env->SetLongArrayRegion(array, 0, static_cast<jsize>(values.size()), values.data());
    }
    return array;
}

jbooleanArray new_bool_array(JNIEnv* env, const std::vector<jboolean>& values) {
    jbooleanArray array = env->NewBooleanArray(static_cast<jsize>(values.size()));
    if (array != nullptr && !values.empty()) {
        env->SetBooleanArrayRegion(array, 0, static_cast<jsize>(values.size()), values.data());
    }
    return array;
}

// ---------------------------------------------------------------------------
// Client registry.
// ---------------------------------------------------------------------------

struct ClientContext {
    nodestone_client* client = nullptr;
    std::mutex mutex;
    jobject log_listener = nullptr;
    std::vector<nodestone_cancel*> active;
    bool closing = false;
};

std::mutex g_clients_mutex;
std::unordered_map<jlong, ClientContext*> g_clients;

ClientContext* lookup_client(jlong handle) {
    std::lock_guard<std::mutex> lock(g_clients_mutex);
    const auto it = g_clients.find(handle);
    if (it == g_clients.end()) {
        throw JavaError(2, "client handle is not valid");
    }
    return it->second;
}

// ---------------------------------------------------------------------------
// Callback plumbing. The progress callback runs synchronously inside
// nodestone_client_call on the calling thread. The persistent log callback is
// registered with nodestone_client_set_log_callback and may run on any thread
// that emits a core log event, including threads created by the engine; it
// attaches to the JVM for the duration of the callback when necessary.
// ---------------------------------------------------------------------------

struct CallState {
    JNIEnv* env = nullptr;
    jobject progress_listener = nullptr;
    jmethodID progress_method = nullptr;
    nodestone_cancel* cancel = nullptr;
    bool aborted = false;
    jthrowable pending = nullptr;
    std::string internal_error;
};

void capture_callback_exception(CallState* state) {
    if (state->pending != nullptr) {
        state->env->ExceptionClear();
        return;
    }
    state->pending = state->env->ExceptionOccurred();
    state->env->ExceptionClear();
}

void JNICALL progress_callback(void* user, const char* progress_json) {
    auto* state = static_cast<CallState*>(user);
    if (state == nullptr || state->progress_listener == nullptr || state->pending != nullptr
        || state->aborted) {
        return;
    }
    try {
        const json progress = json::parse(progress_json);
        if (!progress.is_object()) {
            return;
        }
        jstring current_nsfid = nullptr;
        if (json_has_string(progress, "current_nsfid")) {
            current_nsfid = utf8_to_jstring(state->env, json_str(progress, "current_nsfid"));
        }
        jobject frame = state->env->NewObject(
                g_cache.progress_class, g_cache.progress_ctor,
                static_cast<jint>(json_i32(progress, "files_done")),
                static_cast<jint>(json_i32(progress, "files_total")),
                static_cast<jlong>(json_i64(progress, "bytes_done")),
                static_cast<jlong>(json_i64(progress, "bytes_total")),
                current_nsfid,
                static_cast<jdouble>(json_f64(progress, "rate")),
                static_cast<jdouble>(json_f64(progress, "upload_rate")),
                static_cast<jdouble>(json_f64(progress, "download_rate")),
                static_cast<jint>(json_i32(progress, "num_peers")),
                static_cast<jint>(json_i32(progress, "num_seeds")),
                static_cast<jint>(json_i32(progress, "torrent_count")),
                static_cast<jlong>(json_i64(progress, "total_upload")),
                static_cast<jlong>(json_i64(progress, "total_download")));
        if (current_nsfid != nullptr) {
            state->env->DeleteLocalRef(current_nsfid);
        }
        if (frame == nullptr) {
            capture_callback_exception(state);
            if (state->cancel != nullptr) nodestone_cancel_cancel(state->cancel);
            return;
        }
        const jboolean keep =
                state->env->CallBooleanMethod(state->progress_listener,
                                              state->progress_method, frame);
        state->env->DeleteLocalRef(frame);
        if (state->env->ExceptionCheck()) {
            capture_callback_exception(state);
            if (state->cancel != nullptr) nodestone_cancel_cancel(state->cancel);
            return;
        }
        if (keep == JNI_FALSE) {
            state->aborted = true;
            if (state->cancel != nullptr) {
                nodestone_cancel_cancel(state->cancel);
            }
        }
    } catch (...) {
        state->internal_error = "failed to decode progress callback JSON";
        if (state->cancel != nullptr) nodestone_cancel_cancel(state->cancel);
    }
}

void deliver_log(JNIEnv* env, jobject listener, const char* log_json) {
    if (env == nullptr || listener == nullptr || log_json == nullptr) {
        return;
    }
    try {
        const json log = json::parse(log_json);
        const int level = json_i32(log, "level", 0);
        const std::string message = json_str(log, "message");
        jstring text = utf8_to_jstring(env, message);
        env->CallVoidMethod(listener, g_cache.log_on_log,
                            static_cast<jint>(level), text);
        if (text != nullptr) {
            env->DeleteLocalRef(text);
        }
        if (env->ExceptionCheck()) {
            // A broken logger must not take down the SDK operation.
            env->ExceptionClear();
        }
    } catch (...) {
        // Malformed log frames are ignored.
    }
}

// Persistent callback registered through nodestone_client_set_log_callback.
// `user` is the ClientContext that owns the Java listener global reference.
// The C ABI guarantees that after nodestone_client_set_log_callback(null) or
// nodestone_client_close() returns, callbacks on other threads have finished
// and no new invocation starts; a callback that itself triggers destroy is
// still on the stack, so this function must not touch `ctx` after calling
// into Java.
void JNICALL java_log_callback(void* user, const char* log_json) {
    auto* ctx = static_cast<ClientContext*>(user);
    if (ctx == nullptr || log_json == nullptr || g_vm == nullptr) {
        return;
    }
    JNIEnv* env = nullptr;
    bool attached = false;
    const jint status =
            g_vm->GetEnv(reinterpret_cast<void**>(&env), JNI_VERSION_1_6);
    if (status == JNI_EDETACHED) {
#if defined(__ANDROID__)
        // The NDK declares JNIEnv** while desktop JDKs declare void**.
        const jint attached_status =
                g_vm->AttachCurrentThreadAsDaemon(reinterpret_cast<JNIEnv**>(&env),
                                                  nullptr);
#else
        const jint attached_status =
                g_vm->AttachCurrentThreadAsDaemon(reinterpret_cast<void**>(&env),
                                                  nullptr);
#endif
        if (attached_status != JNI_OK || env == nullptr) {
            return;
        }
        attached = true;
    } else if (status != JNI_OK || env == nullptr) {
        return;
    }
    jobject listener = nullptr;
    {
        std::lock_guard<std::mutex> lock(ctx->mutex);
        if (ctx->log_listener != nullptr) {
            listener = env->NewLocalRef(ctx->log_listener);
        }
    }
    if (listener != nullptr) {
        deliver_log(env, listener, log_json);
        env->DeleteLocalRef(listener);
    }
    if (attached) {
        g_vm->DetachCurrentThread();
    }
}

struct CallResult {
    int32_t rc = 0;
    json out;
    JavaError error;
    jthrowable pending = nullptr;
    std::string internal_error;
    bool aborted = false;
};

struct CancelGuard {
    ClientContext* ctx = nullptr;
    nodestone_cancel* cancel = nullptr;
    ~CancelGuard() {
        if (ctx != nullptr) {
            std::lock_guard<std::mutex> lock(ctx->mutex);
            const auto it = std::find(ctx->active.begin(), ctx->active.end(), cancel);
            if (it != ctx->active.end()) {
                ctx->active.erase(it);
            }
        }
        if (cancel != nullptr) {
            nodestone_cancel_free(cancel);
        }
    }
};

struct OutStringGuard {
    char* raw = nullptr;
    ~OutStringGuard() {
        if (raw != nullptr) {
            nodestone_string_free(raw);
        }
    }
};

CallResult call_operation(JNIEnv* env, ClientContext* ctx, const std::string& op,
                          const json& args, jobject progress_listener) {
    CallResult result;

    nodestone_cancel* cancel = nodestone_cancel_new();
    if (cancel == nullptr) {
        throw JavaError(99, "nodestone_cancel_new() returned null");
    }
    {
        std::lock_guard<std::mutex> lock(ctx->mutex);
        if (ctx->closing) {
            nodestone_cancel_cancel(cancel);
        }
        ctx->active.push_back(cancel);
    }
    CancelGuard cancel_guard{ctx, cancel};

    CallState state;
    state.env = env;
    state.progress_listener = progress_listener;
    state.progress_method = g_cache.progress_on_progress;
    state.cancel = cancel;

    json envelope;
    envelope["op"] = op;
    envelope["args"] = args.is_null() ? json::object() : args;
    const std::string request = envelope.dump();

    OutStringGuard output;
    const nodestone_progress_callback progress_cb =
            progress_listener != nullptr ? progress_callback : nullptr;
    // Logs are delivered through the persistent C ABI callback registered by
    // nativeSetLogCallback, so the per-call callback is intentionally unused
    // here (passing it too would deliver every event twice).
    result.rc = nodestone_client_call(ctx->client, request.c_str(), progress_cb, nullptr, &state,
                                cancel, &output.raw);

    result.aborted = state.aborted;
    if (state.pending != nullptr) {
        result.pending = state.pending;
    }
    if (!state.internal_error.empty()) {
        result.internal_error = state.internal_error;
    }

    if (output.raw != nullptr) {
        try {
            result.out = json::parse(output.raw);
        } catch (...) {
            if (result.rc == 0) {
                result.error = JavaError(99, "nodestone_client_call returned malformed JSON");
                result.rc = 99;
            }
        }
    }
    if (result.rc != 0) {
        if (output.raw == nullptr) {
            if (result.error.message == "Nodestone operation failed") {
                result.error = JavaError(result.rc, "Nodestone operation failed");
            }
        } else if (result.out.is_null() || !result.out.is_object()
                   || !result.out.contains("code")) {
            if (result.error.message == "Nodestone operation failed") {
                result.error = JavaError(result.rc, "Nodestone operation failed");
            }
        } else {
            result.error = error_from_json(result.out);
        }
    } else if (output.raw == nullptr) {
        result.error = JavaError(99, "nodestone_client_call returned no output JSON");
        result.rc = 99;
    }
    return result;
}

bool check_result(JNIEnv* env, CallResult& result) {
    if (result.pending != nullptr) {
        env->Throw(result.pending);
        return false;
    }
    if (!result.internal_error.empty()) {
        throw_nodestone(env, JavaError(99, result.internal_error));
        return false;
    }
    if (result.rc != 0) {
        throw_nodestone(env, result.error);
        return false;
    }
    if (result.aborted) {
        throw_nodestone(env, JavaError(33, "operation cancelled by progress listener"));
        return false;
    }
    return true;
}

// ---------------------------------------------------------------------------
// Result object factories.
// ---------------------------------------------------------------------------

jobject make_torrent_meta(JNIEnv* env, const json& meta) {
    if (!meta.is_object()) {
        throw JavaError(99, "torrent metadata is not a JSON object");
    }
    std::vector<jint> indexes;
    std::vector<jlong> sizes;
    std::vector<jboolean> pads;
    std::vector<std::string> rel_paths;
    std::vector<std::string> orig_urls;
    std::vector<std::string> nsfids;
    const auto files_it = meta.find("files");
    if (files_it != meta.end() && files_it->is_array()) {
        for (const auto& file : *files_it) {
            if (!file.is_object()) {
                continue;
            }
            indexes.push_back(static_cast<jint>(json_i32(file, "index")));
            sizes.push_back(static_cast<jlong>(json_i64(file, "size")));
            pads.push_back(json_bool(file, "pad_file") ? JNI_TRUE : JNI_FALSE);
            rel_paths.push_back(json_str(file, "rel_path"));
            orig_urls.push_back(json_str(file, "orig_url"));
            nsfids.push_back(json_str(file, "nsfid"));
        }
    }

    jintArray index_array = env->NewIntArray(static_cast<jsize>(indexes.size()));
    jlongArray size_array = env->NewLongArray(static_cast<jsize>(sizes.size()));
    jbooleanArray pad_array = env->NewBooleanArray(static_cast<jsize>(pads.size()));
    if (index_array == nullptr || size_array == nullptr || pad_array == nullptr) {
        return nullptr;
    }
    if (!indexes.empty()) {
        env->SetIntArrayRegion(index_array, 0, static_cast<jsize>(indexes.size()),
                               indexes.data());
        env->SetLongArrayRegion(size_array, 0, static_cast<jsize>(sizes.size()), sizes.data());
        env->SetBooleanArrayRegion(pad_array, 0, static_cast<jsize>(pads.size()), pads.data());
    }
    jobjectArray rel_array = new_string_array(env, rel_paths);
    jobjectArray orig_array = new_string_array(env, orig_urls);
    jobjectArray nsfid_array = new_string_array(env, nsfids);
    if (rel_array == nullptr || orig_array == nullptr || nsfid_array == nullptr) {
        return nullptr;
    }

    jstring torrenthash = utf8_to_jstring(env, json_str(meta, "torrenthash"));
    jstring name = utf8_to_jstring(env, json_str(meta, "name"));
    jstring torrent_file = utf8_to_jstring(env, json_str(meta, "torrent_file"));
    jstring delivery_kind = utf8_to_jstring(env, json_str(meta, "delivery_kind"));
    jobject result = env->CallStaticObjectMethod(
            g_cache.torrent_meta_class, g_cache.torrent_meta_from_native,
            torrenthash, name, torrent_file, delivery_kind,
            static_cast<jint>(json_i32(meta, "file_count")),
            static_cast<jint>(json_i32(meta, "real_file_count")),
            static_cast<jlong>(json_i64(meta, "total_size")),
            json_bool(meta, "from_cache") ? JNI_TRUE : JNI_FALSE,
            index_array, size_array, pad_array, rel_array, orig_array, nsfid_array);

    for (jobject ref : {static_cast<jobject>(torrenthash), static_cast<jobject>(name),
                        static_cast<jobject>(torrent_file), static_cast<jobject>(delivery_kind),
                        static_cast<jobject>(index_array), static_cast<jobject>(size_array),
                        static_cast<jobject>(pad_array), static_cast<jobject>(rel_array),
                        static_cast<jobject>(orig_array), static_cast<jobject>(nsfid_array)}) {
        if (ref != nullptr) {
            env->DeleteLocalRef(ref);
        }
    }
    return result;
}

jobject make_delivery_result(JNIEnv* env, const json& delivery) {
    if (!delivery.is_object()) {
        throw JavaError(99, "delivery is not a JSON object");
    }
    if (json_has_string(delivery, "local_path")) {
        const std::string local_path = json_str(delivery, "local_path");
        jstring path = utf8_to_jstring(env, local_path);
        if (path == nullptr) {
            return nullptr;
        }
        jobject result = env->CallStaticObjectMethod(
                g_cache.delivery_result_class, g_cache.delivery_of_file, path);
        env->DeleteLocalRef(path);
        return result;
    }
    const auto meta_it = delivery.find("meta");
    if (meta_it == delivery.end()) {
        throw JavaError(99, "delivery has neither local_path nor meta");
    }
    jobject meta = make_torrent_meta(env, *meta_it);
    if (meta == nullptr) {
        return nullptr;
    }
    jobject result = env->CallStaticObjectMethod(
            g_cache.delivery_result_class, g_cache.delivery_of_torrent, meta);
    env->DeleteLocalRef(meta);
    return result;
}

jobject make_batch_result(JNIEnv* env, const json& out) {
    std::vector<std::string> nsfids;
    std::vector<std::string> local_paths;
    std::vector<std::string> orig_urls;
    std::vector<std::string> torrenthashes;
    std::vector<std::string> failed_nsfids;
    std::vector<jint> failed_codes;
    const auto results_it = out.find("results");
    if (results_it != out.end() && results_it->is_array()) {
        for (const auto& item : *results_it) {
            if (!item.is_object()) {
                continue;
            }
            if (json_bool(item, "ok", false)) {
                nsfids.push_back(json_str(item, "nsfid"));
                local_paths.push_back(json_str(item, "local_path"));
                orig_urls.push_back(json_str(item, "orig_url"));
                torrenthashes.push_back(json_str(item, "torrenthash"));
            } else {
                failed_nsfids.push_back(json_str(item, "nsfid_or_url"));
                failed_codes.push_back(static_cast<jint>(json_i32(item, "code", 99)));
            }
        }
    }

    jobjectArray nsfid_array = new_string_array(env, nsfids);
    jobjectArray local_array = new_string_array(env, local_paths);
    jobjectArray orig_array = new_string_array(env, orig_urls);
    jobjectArray hash_array = new_string_array(env, torrenthashes);
    jobjectArray failed_array = new_string_array(env, failed_nsfids);
    jintArray code_array = env->NewIntArray(static_cast<jsize>(failed_codes.size()));
    if (nsfid_array == nullptr || local_array == nullptr || orig_array == nullptr
        || hash_array == nullptr || failed_array == nullptr || code_array == nullptr) {
        return nullptr;
    }
    if (!failed_codes.empty()) {
        env->SetIntArrayRegion(code_array, 0, static_cast<jsize>(failed_codes.size()),
                               failed_codes.data());
    }
    jobject result = env->CallStaticObjectMethod(
            g_cache.batch_result_class, g_cache.batch_result_from_native,
            nsfid_array, local_array, orig_array, hash_array, failed_array, code_array,
            static_cast<jint>(json_i32(out, "files_verified", 0)),
            static_cast<jint>(json_i32(out, "files_unverifiable", 0)));
    for (jobject ref : {static_cast<jobject>(nsfid_array), static_cast<jobject>(local_array),
                        static_cast<jobject>(orig_array), static_cast<jobject>(hash_array),
                        static_cast<jobject>(failed_array), static_cast<jobject>(code_array)}) {
        if (ref != nullptr) {
            env->DeleteLocalRef(ref);
        }
    }
    return result;
}

jobject make_seed_status(JNIEnv* env, const json& status) {
    jstring torrenthash = utf8_to_jstring(env, json_str(status, "torrenthash"));
    jstring name = utf8_to_jstring(env, json_str(status, "name"));
    jstring state = utf8_to_jstring(env, json_str(status, "state", "unknown"));
    jobject result = env->CallStaticObjectMethod(
            g_cache.seed_status_class, g_cache.seed_status_from_native,
            torrenthash, name, state,
            static_cast<jfloat>(json_f64(status, "progress")),
            static_cast<jlong>(json_i64(status, "total_size")),
            static_cast<jlong>(json_i64(status, "total_done")),
            static_cast<jlong>(json_i64(status, "total_upload")),
            static_cast<jlong>(json_i64(status, "total_download")),
            static_cast<jdouble>(json_f64(status, "upload_rate")),
            static_cast<jdouble>(json_f64(status, "download_rate")),
            static_cast<jint>(json_i32(status, "num_peers")),
            static_cast<jint>(json_i32(status, "num_seeds")),
            static_cast<jint>(json_i32(status, "num_complete")));
    if (torrenthash != nullptr) env->DeleteLocalRef(torrenthash);
    if (name != nullptr) env->DeleteLocalRef(name);
    if (state != nullptr) env->DeleteLocalRef(state);
    return result;
}

jobject make_seed_version_result(JNIEnv* env, const json& out) {
    std::vector<std::string> torrent_hashes;
    std::vector<std::string> missing;
    std::vector<std::string> unknown;
    auto read_array = [](const json& value, const char* key, std::vector<std::string>& dst) {
        const auto it = value.find(key);
        if (it == value.end() || !it->is_array()) {
            return;
        }
        for (const auto& item : *it) {
            if (item.is_string()) {
                dst.push_back(item.get<std::string>());
            }
        }
    };
    read_array(out, "torrent_hashes", torrent_hashes);
    read_array(out, "missing", missing);
    read_array(out, "unknown", unknown);

    jobjectArray hash_array = new_string_array(env, torrent_hashes);
    jobjectArray missing_array = new_string_array(env, missing);
    jobjectArray unknown_array = new_string_array(env, unknown);
    if (hash_array == nullptr || missing_array == nullptr || unknown_array == nullptr) {
        return nullptr;
    }
    jstring version_id = utf8_to_jstring(env, json_str(out, "version_id"));
    jobject result = env->CallStaticObjectMethod(
            g_cache.seed_version_class, g_cache.seed_version_from_native,
            version_id,
            static_cast<jlong>(json_i64(out, "torrents_added")),
            static_cast<jlong>(json_i64(out, "files_seeded")),
            static_cast<jlong>(json_i64(out, "files_missing")),
            static_cast<jlong>(json_i64(out, "files_unknown")),
            hash_array, missing_array, unknown_array);
    if (version_id != nullptr) env->DeleteLocalRef(version_id);
    env->DeleteLocalRef(hash_array);
    env->DeleteLocalRef(missing_array);
    env->DeleteLocalRef(unknown_array);
    return result;
}

jobject make_seed_plan(JNIEnv* env, const json& plan) {
    std::vector<jint> file_indexes;
    std::vector<std::string> rel_paths;
    std::vector<std::string> expected_paths;
    std::vector<jlong> sizes;
    std::vector<jlong> actual_sizes;
    std::vector<jboolean> presents;
    auto files = plan.find("files");
    if (files != plan.end() && files->is_array()) {
        for (const auto& file : *files) {
            if (!file.is_object()) {
                continue;
            }
            file_indexes.push_back(static_cast<jint>(json_i32(file, "file_index")));
            rel_paths.push_back(json_str(file, "rel_path"));
            expected_paths.push_back(json_str(file, "expected_path"));
            sizes.push_back(static_cast<jlong>(json_i64(file, "size")));
            actual_sizes.push_back(static_cast<jlong>(json_i64(file, "actual_size", -1)));
            presents.push_back(json_bool(file, "present") ? JNI_TRUE : JNI_FALSE);
        }
    }
    std::vector<jint> missing;
    std::vector<jint> size_mismatch;
    for (const char* key : {"missing", "size_mismatch"}) {
        const auto it = plan.find(key);
        if (it == plan.end() || !it->is_array()) {
            continue;
        }
        std::vector<jint>& dst = std::string(key) == "missing" ? missing : size_mismatch;
        for (const auto& item : *it) {
            if (item.is_number_integer()) {
                dst.push_back(static_cast<jint>(item.get<int64_t>()));
            }
        }
    }
    jobjectArray rel_array = new_string_array(env, rel_paths);
    jobjectArray expected_array = new_string_array(env, expected_paths);
    jintArray index_array = new_int_array(env, file_indexes);
    jlongArray size_array = new_long_array(env, sizes);
    jlongArray actual_array = new_long_array(env, actual_sizes);
    jbooleanArray present_array = new_bool_array(env, presents);
    jintArray missing_array = new_int_array(env, missing);
    jintArray mismatch_array = new_int_array(env, size_mismatch);
    if (rel_array == nullptr || expected_array == nullptr || index_array == nullptr
        || size_array == nullptr || actual_array == nullptr || present_array == nullptr
        || missing_array == nullptr || mismatch_array == nullptr) {
        return nullptr;
    }
    jstring hash = utf8_to_jstring(env, json_str(plan, "torrenthash"));
    jstring name = utf8_to_jstring(env, json_str(plan, "name"));
    jstring content = utf8_to_jstring(env, json_str(plan, "content_path"));
    jobject result = env->CallStaticObjectMethod(
            g_cache.seed_plan_class, g_cache.seed_plan_from_native,
            hash, name, content, index_array, rel_array, expected_array,
            size_array, actual_array, present_array, missing_array, mismatch_array);
    for (jobject ref : {static_cast<jobject>(hash), static_cast<jobject>(name),
                        static_cast<jobject>(content), static_cast<jobject>(rel_array),
                        static_cast<jobject>(expected_array), static_cast<jobject>(index_array),
                        static_cast<jobject>(size_array), static_cast<jobject>(actual_array),
                        static_cast<jobject>(present_array),
                        static_cast<jobject>(missing_array),
                        static_cast<jobject>(mismatch_array)}) {
        if (ref != nullptr) {
            env->DeleteLocalRef(ref);
        }
    }
    return result;
}

const json& find_seed_status(const json& out, const std::string& torrenthash) {
    const auto seeds = out.find("seeds");
    if (seeds != out.end() && seeds->is_array()) {
        for (const auto& seed : *seeds) {
            if (seed.is_object() && json_str(seed, "torrenthash") == torrenthash) {
                return seed;
            }
        }
    }
    throw JavaError(30, "torrent is not available: " + torrenthash);
}

// ---------------------------------------------------------------------------
// JNI entry points: static Nodestone helpers.
// ---------------------------------------------------------------------------

}  // namespace

extern "C" {

JNIEXPORT jstring JNICALL
Java_io_nodestone_sdk_Nodestone_nativeSdkVersion(JNIEnv* env, jclass) {
    const char* version = nodestone_version();
    return utf8_to_jstring(env, version != nullptr ? version : "");
}

JNIEXPORT jint JNICALL
Java_io_nodestone_sdk_Nodestone_nativeAbiVersion(JNIEnv*, jclass) {
    return static_cast<jint>(nodestone_abi_version());
}

JNIEXPORT jstring JNICALL
Java_io_nodestone_sdk_Nodestone_nativeLibtorrentVersion(JNIEnv* env, jclass) {
    const char* version = nodestone_libtorrent_version();
    return utf8_to_jstring(env, version != nullptr ? version : "");
}

JNIEXPORT jstring JNICALL
Java_io_nodestone_sdk_Nodestone_nativeNcpVersion(JNIEnv* env, jclass) {
    const char* version = nodestone_ncp_version();
    return utf8_to_jstring(env, version != nullptr ? version : "");
}

JNIEXPORT jstring JNICALL
Java_io_nodestone_sdk_Nodestone_nativeDefaultCompassUrl(JNIEnv* env, jclass) {
    const char* url = nodestone_default_compass_url();
    return utf8_to_jstring(env, url != nullptr ? url : "");
}

JNIEXPORT jstring JNICALL
Java_io_nodestone_sdk_Nodestone_nativeDefaultMetadataBaseUrl(JNIEnv* env, jclass) {
    const char* url = nodestone_default_metadata_base_url();
    return utf8_to_jstring(env, url != nullptr ? url : "");
}

JNIEXPORT jstring JNICALL
Java_io_nodestone_sdk_Nodestone_nativeNsfidForUrl(JNIEnv* env, jclass, jstring orig_url) {
    if (!init_cache(env)) {
        return nullptr;
    }
    try {
        const std::string url = jstring_to_string(env, orig_url);
        char* nsfid = nullptr;
        char* error_raw = nullptr;
        const int32_t code = nodestone_nsfid_for_url(url.c_str(), &nsfid, &error_raw);
        if (error_raw != nullptr) {
            JavaError error(1, "nodestone_nsfid_for_url failed");
            try {
                error = error_from_json(json::parse(error_raw));
            } catch (...) {
                error.message = error_raw;
            }
            nodestone_string_free(error_raw);
            if (nsfid != nullptr) {
                nodestone_string_free(nsfid);
            }
            throw error;
        }
        if (code != 0 || nsfid == nullptr) {
            if (nsfid != nullptr) {
                nodestone_string_free(nsfid);
            }
            throw JavaError(code != 0 ? code : 99, "nodestone_nsfid_for_url failed");
        }
        jstring result = utf8_to_jstring(env, nsfid);
        nodestone_string_free(nsfid);
        return result;
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
        return nullptr;
    } catch (const std::exception& error) {
        throw_std(env, error);
        return nullptr;
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
        return nullptr;
    }
}

// ---------------------------------------------------------------------------
// JNI entry points: NodestoneClient.
// ---------------------------------------------------------------------------

JNIEXPORT jlong JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeCreate(JNIEnv* env, jclass, jstring config_json) {
    if (!init_cache(env)) {
        return 0;
    }
    try {
        const uint32_t abi = nodestone_abi_version();
        if (abi != NODESTONE_ABI_VERSION) {
            throw JavaError(99, "nodestone ABI " + std::to_string(abi)
                                        + " is not supported (expected "
                                        + std::to_string(NODESTONE_ABI_VERSION) + ")");
        }
        const std::string config = jstring_to_string(env, config_json);
        char* error_raw = nullptr;
        nodestone_client* client = nodestone_client_open(config.c_str(), &error_raw);
        if (client == nullptr) {
            JavaError error(1, "nodestone_client_open failed");
            if (error_raw != nullptr) {
                try {
                    error = error_from_json(json::parse(error_raw));
                } catch (...) {
                    error.message = error_raw;
                }
                nodestone_string_free(error_raw);
            }
            throw error;
        }
        if (error_raw != nullptr) {
            nodestone_string_free(error_raw);
        }
        auto* ctx = new ClientContext();
        ctx->client = client;
        const jlong handle = reinterpret_cast<jlong>(ctx);
        {
            std::lock_guard<std::mutex> lock(g_clients_mutex);
            g_clients[handle] = ctx;
        }
        return handle;
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
        return 0;
    } catch (const std::exception& error) {
        throw_std(env, error);
        return 0;
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
        return 0;
    }
}

JNIEXPORT void JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeDestroy(JNIEnv* env, jclass, jlong handle) {
    ClientContext* ctx = nullptr;
    {
        std::lock_guard<std::mutex> lock(g_clients_mutex);
        const auto it = g_clients.find(handle);
        if (it != g_clients.end()) {
            ctx = it->second;
            g_clients.erase(it);
        }
    }
    if (ctx == nullptr) {
        return;
    }
    jobject listener = nullptr;
    {
        std::lock_guard<std::mutex> lock(ctx->mutex);
        listener = ctx->log_listener;
        ctx->log_listener = nullptr;
        ctx->closing = true;
        for (nodestone_cancel* cancel : ctx->active) {
            nodestone_cancel_cancel(cancel);
        }
    }
    // Clear the persistent callback first: this waits for callbacks running
    // on other threads, so the Java global reference and ClientContext can be
    // released safely. `close` then emits no further log events to Java.
    if (ctx->client != nullptr) {
        nodestone_client_set_log_callback(ctx->client, nullptr, nullptr);
    }
    if (listener != nullptr) {
        env->DeleteGlobalRef(listener);
    }
    if (ctx->client != nullptr) {
        nodestone_client_close(ctx->client);
    }
    delete ctx;
}

JNIEXPORT void JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeCancelAll(JNIEnv*, jclass, jlong handle) {
    try {
        ClientContext* ctx = lookup_client(handle);
        std::lock_guard<std::mutex> lock(ctx->mutex);
        ctx->closing = true;
        for (nodestone_cancel* cancel : ctx->active) {
            nodestone_cancel_cancel(cancel);
        }
    } catch (const JavaError&) {
        // close() must look like an idempotent void call even if the handle
        // has already been destroyed.
    }
}

JNIEXPORT jlong JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeRefreshManifest(JNIEnv* env, jclass, jlong handle) {
    if (!init_cache(env)) return 0;
    try {
        ClientContext* ctx = lookup_client(handle);
        CallResult result = call_operation(env, ctx, "refresh_manifest", json::object(), nullptr);
        if (!check_result(env, result)) return 0;
        return static_cast<jlong>(json_i64(result.out, "revision"));
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
        return 0;
    } catch (const std::exception& error) {
        throw_std(env, error);
        return 0;
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
        return 0;
    }
}

JNIEXPORT jlong JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeLocalRevision(JNIEnv* env, jclass, jlong handle) {
    if (!init_cache(env)) return 0;
    try {
        ClientContext* ctx = lookup_client(handle);
        CallResult result = call_operation(env, ctx, "local_revision", json::object(), nullptr);
        if (!check_result(env, result)) return 0;
        return static_cast<jlong>(json_i64(result.out, "revision"));
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
        return 0;
    } catch (const std::exception& error) {
        throw_std(env, error);
        return 0;
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
        return 0;
    }
}

JNIEXPORT void JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeAddProvider(JNIEnv* env, jclass, jlong handle,
                                                         jstring provider_json) {
    if (!init_cache(env)) return;
    try {
        ClientContext* ctx = lookup_client(handle);
        const json provider = json::parse(jstring_to_string(env, provider_json));
        CallResult result = call_operation(env, ctx, "add_provider", provider, nullptr);
        if (!check_result(env, result)) return;
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
    } catch (const std::exception& error) {
        throw_std(env, error);
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
    }
}

JNIEXPORT jobjectArray JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeProviderRecords(JNIEnv* env, jclass, jlong handle) {
    if (!init_cache(env)) return nullptr;
    try {
        ClientContext* ctx = lookup_client(handle);
        CallResult count_result = call_operation(env, ctx, "provider_count", json::object(), nullptr);
        if (!check_result(env, count_result)) return nullptr;
        const int count = json_i32(count_result.out, "count", 0);
        jobjectArray outer = env->NewObjectArray(count, g_cache.string_array_class, nullptr);
        if (outer == nullptr) {
            return nullptr;
        }
        for (int i = 0; i < count; ++i) {
            json args;
            args["index"] = i;
            CallResult provider_result = call_operation(env, ctx, "provider_at", args, nullptr);
            if (!check_result(env, provider_result)) {
                return nullptr;
            }
            const json provider = provider_result.out.contains("provider")
                    ? provider_result.out["provider"] : provider_result.out;
            std::vector<std::string> record;
            record.push_back(json_str(provider, "namespace"));
            record.push_back(json_bool(provider, "allow_legacy_signatures") ? "1" : "0");
            std::vector<std::string> urls;
            std::vector<std::string> keys;
            auto collect = [](const json& value, const char* key, std::vector<std::string>& dst) {
                const auto it = value.find(key);
                if (it != value.end() && it->is_array()) {
                    for (const auto& item : *it) {
                        if (item.is_string()) dst.push_back(item.get<std::string>());
                    }
                }
            };
            collect(provider, "urls", urls);
            collect(provider, "keys", keys);
            record.push_back(std::to_string(urls.size()));
            record.insert(record.end(), urls.begin(), urls.end());
            record.insert(record.end(), keys.begin(), keys.end());
            jobjectArray row = new_string_array(env, record);
            if (row == nullptr) {
                return nullptr;
            }
            env->SetObjectArrayElement(outer, i, row);
            env->DeleteLocalRef(row);
            if (env->ExceptionCheck()) {
                return nullptr;
            }
        }
        return outer;
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
        return nullptr;
    } catch (const std::exception& error) {
        throw_std(env, error);
        return nullptr;
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
        return nullptr;
    }
}

JNIEXPORT jlong JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeProviderRevision(JNIEnv* env, jclass, jlong handle,
                                                              jstring namespace_id) {
    if (!init_cache(env)) return 0;
    try {
        ClientContext* ctx = lookup_client(handle);
        json args;
        args["namespace"] = jstring_to_string(env, namespace_id);
        CallResult result = call_operation(env, ctx, "provider_revision", args, nullptr);
        if (!check_result(env, result)) return 0;
        return static_cast<jlong>(json_i64(result.out, "revision"));
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
        return 0;
    } catch (const std::exception& error) {
        throw_std(env, error);
        return 0;
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
        return 0;
    }
}

JNIEXPORT jobject JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeGetTorrentForUrl(JNIEnv* env, jclass, jlong handle,
                                                              jstring orig_url) {
    if (!init_cache(env)) return nullptr;
    try {
        ClientContext* ctx = lookup_client(handle);
        json args;
        args["orig_url"] = jstring_to_string(env, orig_url);
        CallResult result = call_operation(env, ctx, "get_torrent_for_url", args, nullptr);
        if (!check_result(env, result)) return nullptr;
        const auto delivery = result.out.find("delivery");
        if (delivery == result.out.end()) {
            throw JavaError(99, "get_torrent_for_url response has no delivery");
        }
        return make_delivery_result(env, *delivery);
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
        return nullptr;
    } catch (const std::exception& error) {
        throw_std(env, error);
        return nullptr;
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
        return nullptr;
    }
}

JNIEXPORT jobject JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeGetTorrent(JNIEnv* env, jclass, jlong handle,
                                                        jstring torrenthash,
                                                        jstring target_path) {
    if (!init_cache(env)) return nullptr;
    try {
        ClientContext* ctx = lookup_client(handle);
        json args;
        args["torrenthash"] = jstring_to_string(env, torrenthash);
        const std::string target = jstring_to_string(env, target_path);
        if (!target.empty()) {
            args["target_path"] = target;
        }
        CallResult result = call_operation(env, ctx, "get_torrent", args, nullptr);
        if (!check_result(env, result)) return nullptr;
        const auto delivery = result.out.find("delivery");
        if (delivery == result.out.end()) {
            throw JavaError(99, "get_torrent response has no delivery");
        }
        return make_delivery_result(env, *delivery);
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
        return nullptr;
    } catch (const std::exception& error) {
        throw_std(env, error);
        return nullptr;
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
        return nullptr;
    }
}

JNIEXPORT jobjectArray JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeListTorrents(JNIEnv* env, jclass, jlong handle) {
    if (!init_cache(env)) return nullptr;
    try {
        ClientContext* ctx = lookup_client(handle);
        CallResult result = call_operation(env, ctx, "list_torrents", json::object(), nullptr);
        if (!check_result(env, result)) return nullptr;
        const auto torrents = result.out.find("torrents");
        if (torrents == result.out.end() || !torrents->is_array()) {
            return env->NewObjectArray(0, g_cache.torrent_listing_class, nullptr);
        }
        const jsize count = static_cast<jsize>(torrents->size());
        jobjectArray array = env->NewObjectArray(count, g_cache.torrent_listing_class, nullptr);
        if (array == nullptr) {
            return nullptr;
        }
        for (jsize i = 0; i < count; ++i) {
            const auto& listing = (*torrents)[static_cast<size_t>(i)];
            jstring namespace_name = utf8_to_jstring(env, json_str(listing, "namespace"));
            jstring torrenthash = utf8_to_jstring(env, json_str(listing, "torrenthash"));
            jstring name = utf8_to_jstring(env, json_str(listing, "name"));
            jstring delivery_kind = utf8_to_jstring(env, json_str(listing, "delivery_kind"));
            jstring torrent_url = json_has_string(listing, "torrent_url")
                    ? utf8_to_jstring(env, json_str(listing, "torrent_url")) : nullptr;
            jstring magnet = json_has_string(listing, "magnet")
                    ? utf8_to_jstring(env, json_str(listing, "magnet")) : nullptr;
            jobject item = env->NewObject(
                    g_cache.torrent_listing_class, g_cache.torrent_listing_ctor,
                    namespace_name, torrenthash, name, delivery_kind, torrent_url, magnet,
                    static_cast<jlong>(json_i64(listing, "total_size")));
            if (namespace_name != nullptr) env->DeleteLocalRef(namespace_name);
            if (torrenthash != nullptr) env->DeleteLocalRef(torrenthash);
            if (name != nullptr) env->DeleteLocalRef(name);
            if (delivery_kind != nullptr) env->DeleteLocalRef(delivery_kind);
            if (torrent_url != nullptr) env->DeleteLocalRef(torrent_url);
            if (magnet != nullptr) env->DeleteLocalRef(magnet);
            if (item == nullptr || env->ExceptionCheck()) {
                return array;
            }
            env->SetObjectArrayElement(array, i, item);
            env->DeleteLocalRef(item);
        }
        return array;
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
        return nullptr;
    } catch (const std::exception& error) {
        throw_std(env, error);
        return nullptr;
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
        return nullptr;
    }
}

JNIEXPORT jstring JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeGetFile(JNIEnv* env, jclass, jlong handle,
                                                     jstring orig_url, jstring target_path) {
    if (!init_cache(env)) return nullptr;
    try {
        ClientContext* ctx = lookup_client(handle);
        const std::string url = jstring_to_string(env, orig_url);
        const std::string target = jstring_to_string(env, target_path);
        json args;
        args["nsfid_or_url"] = url;
        if (!target.empty()) {
            args["target_path"] = target;
        }
        CallResult result = call_operation(env, ctx, "get_file", args, nullptr);
        if (!check_result(env, result)) return nullptr;
        return utf8_to_jstring(env, json_str(result.out, "local_path"));
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
        return nullptr;
    } catch (const std::exception& error) {
        throw_std(env, error);
        return nullptr;
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
        return nullptr;
    }
}

JNIEXPORT jobject JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeGetFiles(JNIEnv* env, jclass, jlong handle,
                                                      jobjectArray orig_urls) {
    if (!init_cache(env)) return nullptr;
    try {
        ClientContext* ctx = lookup_client(handle);
        json args;
        args["inputs"] = jstring_array(env, orig_urls);
        CallResult result = call_operation(env, ctx, "get_files", args, nullptr);
        if (!check_result(env, result)) return nullptr;
        return make_batch_result(env, result.out);
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
        return nullptr;
    } catch (const std::exception& error) {
        throw_std(env, error);
        return nullptr;
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
        return nullptr;
    }
}

JNIEXPORT jobject JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeDownloadFiles(JNIEnv* env, jclass, jlong handle,
                                                           jobjectArray identifiers,
                                                           jobjectArray target_paths,
                                                           jobject listener) {
    if (!init_cache(env)) return nullptr;
    try {
        ClientContext* ctx = lookup_client(handle);
        const std::vector<std::string> ids = jstring_array(env, identifiers);
        const std::vector<std::optional<std::string>> targets =
                joptional_string_array(env, target_paths);
        json requests = json::array();
        for (size_t i = 0; i < ids.size(); ++i) {
            json request;
            request["nsfid_or_url"] = ids[i];
            if (i < targets.size() && targets[i].has_value() && !targets[i]->empty()) {
                request["target_path"] = *targets[i];
            }
            requests.push_back(std::move(request));
        }
        json args;
        args["requests"] = std::move(requests);
        CallResult result = call_operation(env, ctx, "download_files", args, listener);
        if (!check_result(env, result)) return nullptr;
        return make_batch_result(env, result.out);
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
        return nullptr;
    } catch (const std::exception& error) {
        throw_std(env, error);
        return nullptr;
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
        return nullptr;
    }
}

JNIEXPORT jobject JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeFetchFiles(JNIEnv* env, jclass, jlong handle,
                                                        jobjectArray orig_urls,
                                                        jobject listener) {
    if (!init_cache(env)) return nullptr;
    try {
        ClientContext* ctx = lookup_client(handle);
        json args;
        args["urls"] = jstring_array(env, orig_urls);
        CallResult result = call_operation(env, ctx, "fetch_files", args, listener);
        if (!check_result(env, result)) return nullptr;
        return make_batch_result(env, result.out);
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
        return nullptr;
    } catch (const std::exception& error) {
        throw_std(env, error);
        return nullptr;
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
        return nullptr;
    }
}

JNIEXPORT jstring JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeSeedTorrent(JNIEnv* env, jclass, jlong handle,
                                                         jstring torrent_file,
                                                         jstring save_path,
                                                         jstring content_path) {
    if (!init_cache(env)) return nullptr;
    try {
        ClientContext* ctx = lookup_client(handle);
        json args;
        args["path"] = jstring_to_string(env, torrent_file);
        const std::string save = jstring_to_string(env, save_path);
        if (!save.empty()) {
            args["save_path"] = save;
        }
        const std::string content = jstring_to_string(env, content_path);
        if (!content.empty()) {
            args["content_path"] = content;
        }
        CallResult result = call_operation(env, ctx, "seed_torrent", args, nullptr);
        if (!check_result(env, result)) return nullptr;
        return utf8_to_jstring(env, json_str(result.out, "torrenthash"));
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
        return nullptr;
    } catch (const std::exception& error) {
        throw_std(env, error);
        return nullptr;
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
        return nullptr;
    }
}

JNIEXPORT jobject JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativePlanSeed(JNIEnv* env, jclass, jlong handle,
                                                      jstring torrenthash) {
    if (!init_cache(env)) return nullptr;
    try {
        ClientContext* ctx = lookup_client(handle);
        json args;
        args["torrenthash"] = jstring_to_string(env, torrenthash);
        CallResult result = call_operation(env, ctx, "plan_seed", args, nullptr);
        if (!check_result(env, result)) return nullptr;
        const auto plan = result.out.find("plan");
        if (plan == result.out.end() || !plan->is_object()) {
            throw JavaError(99, "plan_seed response has no plan object");
        }
        return make_seed_plan(env, *plan);
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
        return nullptr;
    } catch (const std::exception& error) {
        throw_std(env, error);
        return nullptr;
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
        return nullptr;
    }
}

JNIEXPORT jstring JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeSeedDownloaded(JNIEnv* env, jclass, jlong handle,
                                                            jstring torrenthash) {
    if (!init_cache(env)) return nullptr;
    try {
        ClientContext* ctx = lookup_client(handle);
        json args;
        args["torrenthash"] = jstring_to_string(env, torrenthash);
        CallResult result = call_operation(env, ctx, "seed_downloaded", args, nullptr);
        if (!check_result(env, result)) return nullptr;
        return utf8_to_jstring(env, json_str(result.out, "torrenthash"));
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
        return nullptr;
    } catch (const std::exception& error) {
        throw_std(env, error);
        return nullptr;
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
        return nullptr;
    }
}

JNIEXPORT jobject JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeSeedStatus(JNIEnv* env, jclass, jlong handle,
                                                        jstring torrenthash) {
    if (!init_cache(env)) return nullptr;
    try {
        ClientContext* ctx = lookup_client(handle);
        const std::string hash = jstring_to_string(env, torrenthash);
        CallResult result = call_operation(env, ctx, "seed_status", json::object(), nullptr);
        if (!check_result(env, result)) return nullptr;
        return make_seed_status(env, find_seed_status(result.out, hash));
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
        return nullptr;
    } catch (const std::exception& error) {
        throw_std(env, error);
        return nullptr;
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
        return nullptr;
    }
}

JNIEXPORT void JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativePauseSeed(JNIEnv* env, jclass, jlong handle,
                                                       jstring torrenthash) {
    if (!init_cache(env)) return;
    try {
        ClientContext* ctx = lookup_client(handle);
        json args;
        args["torrenthash"] = jstring_to_string(env, torrenthash);
        CallResult result = call_operation(env, ctx, "pause_seed", args, nullptr);
        if (!check_result(env, result)) return;
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
    } catch (const std::exception& error) {
        throw_std(env, error);
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
    }
}

JNIEXPORT void JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeResumeSeed(JNIEnv* env, jclass, jlong handle,
                                                        jstring torrenthash) {
    if (!init_cache(env)) return;
    try {
        ClientContext* ctx = lookup_client(handle);
        json args;
        args["torrenthash"] = jstring_to_string(env, torrenthash);
        CallResult result = call_operation(env, ctx, "resume_seed", args, nullptr);
        if (!check_result(env, result)) return;
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
    } catch (const std::exception& error) {
        throw_std(env, error);
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
    }
}

JNIEXPORT jobject JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeServiceSeed(JNIEnv* env, jclass, jlong handle,
                                                         jstring torrenthash,
                                                         jint run_for_ms) {
    if (!init_cache(env)) return nullptr;
    try {
        ClientContext* ctx = lookup_client(handle);
        const std::string hash = jstring_to_string(env, torrenthash);
        json args;
        args["torrenthash"] = hash;
        args["run_for_ms"] = static_cast<int>(run_for_ms);
        CallResult service = call_operation(env, ctx, "service_seed", args, nullptr);
        if (!check_result(env, service)) return nullptr;
        const auto status = service.out.find("status");
        if (status != service.out.end() && status->is_object()) {
            return make_seed_status(env, *status);
        }
        CallResult queried = call_operation(env, ctx, "seed_status", json::object(), nullptr);
        if (!check_result(env, queried)) return nullptr;
        return make_seed_status(env, find_seed_status(queried.out, hash));
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
        return nullptr;
    } catch (const std::exception& error) {
        throw_std(env, error);
        return nullptr;
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
        return nullptr;
    }
}

JNIEXPORT void JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeStopSeed(JNIEnv* env, jclass, jlong handle,
                                                      jstring torrenthash) {
    if (!init_cache(env)) return;
    try {
        ClientContext* ctx = lookup_client(handle);
        json args;
        args["torrenthash"] = jstring_to_string(env, torrenthash);
        CallResult result = call_operation(env, ctx, "stop_seed", args, nullptr);
        if (!check_result(env, result)) return;
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
    } catch (const std::exception& error) {
        throw_std(env, error);
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
    }
}

JNIEXPORT jobject JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeSeedVersion(JNIEnv* env, jclass, jlong handle,
                                                         jstring version_json,
                                                         jstring seed_dir,
                                                         jstring assets_dir,
                                                         jstring libraries_dir,
                                                         jboolean fetch_missing_metadata) {
    if (!init_cache(env)) return nullptr;
    try {
        ClientContext* ctx = lookup_client(handle);
        json args;
        args["version_json"] = jstring_to_string(env, version_json);
        const std::string dir = jstring_to_string(env, seed_dir);
        if (!dir.empty()) {
            args["seed_dir"] = dir;
        }
        const std::string assets = jstring_to_string(env, assets_dir);
        if (!assets.empty()) {
            args["assets_dir"] = assets;
        }
        const std::string libraries = jstring_to_string(env, libraries_dir);
        if (!libraries.empty()) {
            args["libraries_dir"] = libraries;
        }
        args["fetch_missing_metadata"] = (fetch_missing_metadata == JNI_TRUE);
        CallResult result = call_operation(env, ctx, "seed_version", args, nullptr);
        if (!check_result(env, result)) return nullptr;
        return make_seed_version_result(env, result.out);
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
        return nullptr;
    } catch (const std::exception& error) {
        throw_std(env, error);
        return nullptr;
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
        return nullptr;
    }
}

JNIEXPORT jstring JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeSeedState(JNIEnv* env, jclass, jlong handle,
                                                       jstring torrenthash) {
    if (!init_cache(env)) return nullptr;
    try {
        ClientContext* ctx = lookup_client(handle);
        json args;
        args["torrenthash"] = jstring_to_string(env, torrenthash);
        CallResult result = call_operation(env, ctx, "seed_state", args, nullptr);
        if (!check_result(env, result)) return nullptr;
        return utf8_to_jstring(env, json_str(result.out, "state"));
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
        return nullptr;
    } catch (const std::exception& error) {
        throw_std(env, error);
        return nullptr;
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
        return nullptr;
    }
}

JNIEXPORT jlong JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeCacheSize(JNIEnv* env, jclass, jlong handle) {
    if (!init_cache(env)) return 0;
    try {
        ClientContext* ctx = lookup_client(handle);
        CallResult result = call_operation(env, ctx, "cache_size", json::object(), nullptr);
        if (!check_result(env, result)) return 0;
        return static_cast<jlong>(json_u64(result.out, "bytes"));
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
        return 0;
    } catch (const std::exception& error) {
        throw_std(env, error);
        return 0;
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
        return 0;
    }
}

JNIEXPORT void JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativePrune(JNIEnv* env, jclass, jlong handle) {
    if (!init_cache(env)) return;
    try {
        ClientContext* ctx = lookup_client(handle);
        CallResult result = call_operation(env, ctx, "prune", json::object(), nullptr);
        if (!check_result(env, result)) return;
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
    } catch (const std::exception& error) {
        throw_std(env, error);
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
    }
}

JNIEXPORT jstring JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeDiagnostics(JNIEnv* env, jclass, jlong handle) {
    if (!init_cache(env)) return nullptr;
    try {
        ClientContext* ctx = lookup_client(handle);
        CallResult result = call_operation(env, ctx, "diagnostics", json::object(), nullptr);
        if (!check_result(env, result)) return nullptr;
        const auto it = result.out.find("diagnostics");
        if (it == result.out.end()) return nullptr;
        if (it->is_string()) return utf8_to_jstring(env, it->get<std::string>());
        return utf8_to_jstring(env, it->dump());
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
        return nullptr;
    } catch (const std::exception& error) {
        throw_std(env, error);
        return nullptr;
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
        return nullptr;
    }
}

JNIEXPORT void JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeShutdown(JNIEnv* env, jclass, jlong handle) {
    if (!init_cache(env)) return;
    try {
        ClientContext* ctx = lookup_client(handle);
        CallResult result = call_operation(env, ctx, "shutdown", json::object(), nullptr);
        if (!check_result(env, result)) return;
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
    } catch (const std::exception& error) {
        throw_std(env, error);
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
    }
}

JNIEXPORT void JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeSetLogCallback(JNIEnv* env, jclass, jlong handle,
                                                           jobject listener) {
    if (!init_cache(env)) return;
    try {
        ClientContext* ctx = lookup_client(handle);
        jobject new_ref = listener != nullptr ? env->NewGlobalRef(listener) : nullptr;
        if (listener != nullptr && new_ref == nullptr) {
            throw JavaError(99, "could not retain log listener");
        }
        jobject old_ref = nullptr;
        {
            std::lock_guard<std::mutex> lock(ctx->mutex);
            if (ctx->closing) {
                if (new_ref != nullptr) {
                    env->DeleteGlobalRef(new_ref);
                }
                throw JavaError(2, "client handle is not valid");
            }
            old_ref = ctx->log_listener;
            ctx->log_listener = new_ref;
        }
        if (ctx->client != nullptr) {
            nodestone_client_set_log_callback(
                    ctx->client,
                    listener != nullptr
                            ? static_cast<nodestone_log_callback>(java_log_callback)
                            : nullptr,
                    listener != nullptr ? static_cast<void*>(ctx) : nullptr);
        }
        if (old_ref != nullptr) {
            env->DeleteGlobalRef(old_ref);
        }
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
    } catch (const std::exception& error) {
        throw_std(env, error);
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
    }
}

JNIEXPORT void JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeSetUploadLimits(JNIEnv* env, jclass, jlong handle,
                                                             jlong rate_limit,
                                                             jlong daily_limit) {
    if (!init_cache(env)) return;
    try {
        ClientContext* ctx = lookup_client(handle);
        json args;
        args["rate_limit"] = static_cast<int64_t>(rate_limit);
        args["daily_limit"] = static_cast<int64_t>(daily_limit);
        CallResult result = call_operation(env, ctx, "set_upload_limits", args, nullptr);
        if (!check_result(env, result)) return;
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
    } catch (const std::exception& error) {
        throw_std(env, error);
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
    }
}

JNIEXPORT jlong JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeUploadedToday(JNIEnv* env, jclass, jlong handle) {
    if (!init_cache(env)) return 0;
    try {
        ClientContext* ctx = lookup_client(handle);
        CallResult result = call_operation(env, ctx, "uploaded_today", json::object(), nullptr);
        if (!check_result(env, result)) return 0;
        return static_cast<jlong>(json_i64(result.out, "bytes"));
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
        return 0;
    } catch (const std::exception& error) {
        throw_std(env, error);
        return 0;
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
        return 0;
    }
}

JNIEXPORT void JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeSetUploadPolicy(JNIEnv* env, jclass, jlong handle,
                                                             jboolean seed_on_metered,
                                                             jboolean upload_while_downloading,
                                                             jboolean detect_network_cost) {
    if (!init_cache(env)) return;
    try {
        ClientContext* ctx = lookup_client(handle);
        json args;
        args["seed_on_metered"] = (seed_on_metered == JNI_TRUE);
        args["upload_while_downloading"] = (upload_while_downloading == JNI_TRUE);
        args["detect_network_cost"] = (detect_network_cost == JNI_TRUE);
        CallResult result = call_operation(env, ctx, "set_upload_policy", args, nullptr);
        if (!check_result(env, result)) return;
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
    } catch (const std::exception& error) {
        throw_std(env, error);
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
    }
}

JNIEXPORT jobject JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeUploadPolicy(JNIEnv* env, jclass, jlong handle) {
    if (!init_cache(env)) return nullptr;
    try {
        ClientContext* ctx = lookup_client(handle);
        CallResult result = call_operation(env, ctx, "upload_policy", json::object(), nullptr);
        if (!check_result(env, result)) return nullptr;
        const json policy = result.out.contains("upload_policy")
                ? result.out["upload_policy"] : result.out;
        return env->CallStaticObjectMethod(
                g_cache.upload_policy_class, g_cache.upload_policy_of,
                json_bool(policy, "seed_on_metered", false) ? JNI_TRUE : JNI_FALSE,
                json_bool(policy, "upload_while_downloading", true) ? JNI_TRUE : JNI_FALSE,
                json_bool(policy, "detect_network_cost", true) ? JNI_TRUE : JNI_FALSE);
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
        return nullptr;
    } catch (const std::exception& error) {
        throw_std(env, error);
        return nullptr;
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
        return nullptr;
    }
}

JNIEXPORT jstring JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeNetworkCost(JNIEnv* env, jclass, jlong handle) {
    if (!init_cache(env)) return nullptr;
    try {
        ClientContext* ctx = lookup_client(handle);
        CallResult result = call_operation(env, ctx, "network_cost", json::object(), nullptr);
        if (!check_result(env, result)) return nullptr;
        return utf8_to_jstring(env, json_str(result.out, "network_cost", "unknown"));
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
        return nullptr;
    } catch (const std::exception& error) {
        throw_std(env, error);
        return nullptr;
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
        return nullptr;
    }
}

JNIEXPORT void JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeSetNetworkCost(JNIEnv* env, jclass, jlong handle,
                                                            jstring network_cost) {
    if (!init_cache(env)) return;
    try {
        ClientContext* ctx = lookup_client(handle);
        json args;
        args["network_cost"] = jstring_to_string(env, network_cost);
        CallResult result = call_operation(env, ctx, "set_network_cost", args, nullptr);
        if (!check_result(env, result)) return;
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
    } catch (const std::exception& error) {
        throw_std(env, error);
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
    }
}

JNIEXPORT void JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeSetOptions(JNIEnv* env, jclass, jlong handle,
                                                       jstring options_json) {
    if (!init_cache(env)) return;
    try {
        ClientContext* ctx = lookup_client(handle);
        const std::string text = jstring_to_string(env, options_json);
        json args;
        try {
            args = json::parse(text);
        } catch (const std::exception&) {
            throw JavaError(1, "options JSON is malformed");
        }
        if (!args.is_object()) {
            throw JavaError(1, "options must be a JSON object");
        }
        CallResult result = call_operation(env, ctx, "set_options", args, nullptr);
        if (!check_result(env, result)) return;
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
    } catch (const std::exception& error) {
        throw_std(env, error);
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
    }
}

JNIEXPORT jstring JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeOptionsJson(JNIEnv* env, jclass, jlong handle) {
    if (!init_cache(env)) return nullptr;
    try {
        ClientContext* ctx = lookup_client(handle);
        CallResult result = call_operation(env, ctx, "options_json", json::object(), nullptr);
        if (!check_result(env, result)) return nullptr;
        const auto options = result.out.find("options");
        if (options == result.out.end()) {
            throw JavaError(99, "options_json response has no options object");
        }
        return utf8_to_jstring(env, options->dump());
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
        return nullptr;
    } catch (const std::exception& error) {
        throw_std(env, error);
        return nullptr;
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
        return nullptr;
    }
}

JNIEXPORT void JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeSetDownloadRateLimit(JNIEnv* env, jclass,
                                                                 jlong handle,
                                                                 jlong bytes_per_second) {
    if (!init_cache(env)) return;
    try {
        ClientContext* ctx = lookup_client(handle);
        json args;
        args["rate_limit"] = static_cast<int64_t>(bytes_per_second);
        CallResult result =
                call_operation(env, ctx, "set_download_rate_limit", args, nullptr);
        if (!check_result(env, result)) return;
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
    } catch (const std::exception& error) {
        throw_std(env, error);
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
    }
}

JNIEXPORT void JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeSetDownloadThreads(JNIEnv* env, jclass, jlong handle,
                                                               jint threads) {
    if (!init_cache(env)) return;
    try {
        ClientContext* ctx = lookup_client(handle);
        json args;
        args["threads"] = static_cast<int64_t>(threads);
        CallResult result = call_operation(env, ctx, "set_download_threads", args, nullptr);
        if (!check_result(env, result)) return;
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
    } catch (const std::exception& error) {
        throw_std(env, error);
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
    }
}

JNIEXPORT void JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeSetPeersEnabled(JNIEnv* env, jclass, jlong handle,
                                                            jboolean enabled) {
    if (!init_cache(env)) return;
    try {
        ClientContext* ctx = lookup_client(handle);
        json args;
        args["enabled"] = (enabled == JNI_TRUE);
        CallResult result = call_operation(env, ctx, "set_peers_enabled", args, nullptr);
        if (!check_result(env, result)) return;
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
    } catch (const std::exception& error) {
        throw_std(env, error);
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
    }
}

JNIEXPORT void JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeSetWebSeedsEnabled(JNIEnv* env, jclass, jlong handle,
                                                               jboolean enabled) {
    if (!init_cache(env)) return;
    try {
        ClientContext* ctx = lookup_client(handle);
        json args;
        args["enabled"] = (enabled == JNI_TRUE);
        CallResult result = call_operation(env, ctx, "set_web_seeds_enabled", args, nullptr);
        if (!check_result(env, result)) return;
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
    } catch (const std::exception& error) {
        throw_std(env, error);
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
    }
}

JNIEXPORT void JNICALL
Java_io_nodestone_sdk_NodestoneClient_nativeSetTrackersEnabled(JNIEnv* env, jclass, jlong handle,
                                                               jboolean enabled) {
    if (!init_cache(env)) return;
    try {
        ClientContext* ctx = lookup_client(handle);
        json args;
        args["enabled"] = (enabled == JNI_TRUE);
        CallResult result = call_operation(env, ctx, "set_trackers_enabled", args, nullptr);
        if (!check_result(env, result)) return;
    } catch (const JavaError& error) {
        throw_nodestone(env, error);
    } catch (const std::exception& error) {
        throw_std(env, error);
    } catch (...) {
        throw_nodestone(env, JavaError(99, "unknown native error"));
    }
}

}  // extern "C"
