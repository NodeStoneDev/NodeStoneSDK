/*
 * Nodestone Client SDK — gzip/deflate response decoding.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 *
 * Every request carries `Accept-Encoding: gzip, deflate`, because the traffic
 * this SDK produces is highly repetitive — an NSCI payload is mostly derived
 * artefacts of the same few inputs, and the JSON a manifest source serves is
 * text that compresses by an order of magnitude — while a mirror's throughput
 * is the part of a session that actually varies. Offering compression is only
 * honest if every response can be decoded, so:
 *
 *   * zlib is a hard build dependency (CMakeLists.txt fails configuration
 *     without it). A build that quietly stopped offering compression would be
 *     indistinguishable from one that works, and the loss would show up as
 *     "the CDN is slow" with nothing to point at.
 *   * Verification is part of decoding. zlib checks the gzip CRC32 and ISIZE
 *     trailer itself, and finish() refuses a stream that ended before
 *     Z_STREAM_END, so a truncated or corrupted response fails here rather
 *     than reaching the manifest parser or a piece cache as plausible bytes.
 *
 * `Content-Encoding: deflate` is ambiguous in the wild: RFC 9110 says the zlib
 * wrapper (RFC 1950), and a fair number of servers send bare deflate (RFC 1951)
 * regardless. Those two are told apart from the first two bytes rather than by
 * guessing, and both are accepted. A `gzip` label is not sniffed: the header
 * says gzip, so a body that is not gzip is a fault worth reporting as one.
 */

#include "internal.h"

#include <zlib.h>

#include <algorithm>
#include <string>
#include <string_view>
#include <vector>

namespace nodestone {
namespace detail {
namespace {

/** Output slot per inflate() call. Large enough to keep the loop cheap. */
constexpr std::size_t kInflateChunk = 32 * 1024;

/** One decode stage. A chain of `gzip, gzip` is two of these. */
struct Stage {
    std::string encoding;
    z_stream stream{};
    bool initialised = false;
    bool ended = false;
    /**
     * Whether the window size is still to be decided from the data. Only
     * `deflate` sets this: zlib-wrapped and raw streams need different window
     * bits and there is no header field that says which one arrived.
     */
    bool sniff = false;
    /** Bytes held back while the sniff is undecided. Never more than one. */
    std::string held;

    Stage() = default;
    /**
     * Owning a z_stream means a Stage cannot be copied: the copies would share
     * one inflater and the second destructor would free it again. The vector in
     * Impl therefore holds pointers, and nothing here is movable either, so no
     * accidental copy can be conjured by a future `std::move`.
     */
    Stage(Stage const&) = delete;
    Stage& operator=(Stage const&) = delete;
    Stage(Stage&&) = delete;
    Stage& operator=(Stage&&) = delete;

    ~Stage()
    {
        if (initialised) inflateEnd(&stream);
    }
};

/** zlib's own explanation of a failure, for the error message. */
std::string zlib_text(Stage const& stage, int code)
{
    std::string text;
    switch (code) {
    case Z_DATA_ERROR: text = "Z_DATA_ERROR"; break;
    case Z_MEM_ERROR: text = "Z_MEM_ERROR"; break;
    case Z_BUF_ERROR: text = "Z_BUF_ERROR"; break;
    case Z_NEED_DICT: text = "Z_NEED_DICT"; break;
    default: text = "error " + std::to_string(code); break;
    }
    if (stage.stream.msg != nullptr) text += std::string(" (") + stage.stream.msg + ")";
    return text;
}

/**
 * RFC 1950 header test: CM must be 8 (deflate), CINFO at most 7, and the two
 * bytes read as a big-endian word must be a multiple of 31.
 *
 * This decides which window size a `deflate` body is opened with, and it is a
 * heuristic: a bare RFC 1951 stream only satisfies it when it opens with a
 * non-final *stored* block whose padding bit happens to be set and whose next
 * byte satisfies FCHECK. That is rare enough that no compressor produces it by
 * accident, and the two mistakes are not symmetric. Guessing "zlib" for a bare
 * stream fails loudly on the first inflate with a data error the caller sees;
 * guessing "bare" for a zlib stream would inflate the two header bytes as
 * compressed data and could quietly produce garbage. So the sniff is one-way:
 * when it says zlib, only zlib is tried, and a body that disagreed with it is
 * reported rather than reinterpreted.
 */
bool looks_like_zlib(std::string const& bytes)
{
    if (bytes.size() < 2) return false;
    auto const cmf = static_cast<unsigned char>(bytes[0]);
    auto const flg = static_cast<unsigned char>(bytes[1]);
    if ((cmf & 0x0F) != 8) return false;
    if ((cmf >> 4) > 7) return false;
    return ((static_cast<unsigned>(cmf) << 8) | flg) % 31u == 0;
}

/** The window bits a gzip stage opens with. */
int gzip_window_bits()
{
    // 15 + 16: gzip framing only, so a zlib or raw body under a gzip label is
    // refused instead of being silently accepted.
    return 15 + 16;
}

bool stage_begin(Stage& stage, int bits, std::string& detail)
{
    stage.stream.zalloc = Z_NULL;
    stage.stream.zfree = Z_NULL;
    stage.stream.opaque = Z_NULL;
    stage.stream.next_in = Z_NULL;
    stage.stream.avail_in = 0;
    stage.stream.next_out = Z_NULL;
    stage.stream.avail_out = 0;

    int const rc = inflateInit2(&stage.stream, bits);
    if (rc != Z_OK) {
        detail = "cannot start a " + stage.encoding + " decoder: " + zlib_text(stage, rc);
        return false;
    }
    stage.initialised = true;
    return true;
}

bool stage_inflate(Stage& stage, std::string const& buffer, std::string& out, std::string& detail);

/**
 * Opens the stream if needed and then feeds `input` through it.
 *
 * `held` exists for the one case where two bytes are not yet available to tell
 * a zlib wrapper from a bare deflate stream; that is at most a single byte of
 * delay on the first chunk of a response.
 */
bool stage_feed(Stage& stage, std::string const& input, std::string& out, std::string& detail)
{
    std::string buffer;
    if (!stage.initialised) {
        if (!stage.sniff) {
            if (!stage_begin(stage, gzip_window_bits(), detail)) return false;
            buffer = input;
        } else {
            stage.held.append(input);
            if (stage.held.size() < 2) return true; // undecided, keep waiting
            // 15 accepts the zlib wrapper, -15 a bare deflate stream.
            int const bits = looks_like_zlib(stage.held) ? 15 : -15;
            if (!stage_begin(stage, bits, detail)) return false;
            buffer.swap(stage.held);
        }
    } else {
        buffer = input;
    }

    if (stage.ended) {
        if (!buffer.empty()) {
            detail = "the response carried bytes after the end of its " + stage.encoding +
                " stream";
            return false;
        }
        return true;
    }
    return stage_inflate(stage, buffer, out, detail);
}

bool stage_inflate(Stage& stage, std::string const& buffer, std::string& out, std::string& detail)
{
    std::size_t offset = 0;
    char chunk[kInflateChunk];
    for (;;) {
        if (stage.stream.avail_in == 0 && offset < buffer.size()) {
            // uInt is 32 bits on every supported platform, so a whole buffer
            // cannot be handed over at once in the general case; a chunk this
            // size can.
            std::size_t const slice = std::min<std::size_t>(buffer.size() - offset, 1u << 24);
            stage.stream.next_in =
                reinterpret_cast<Bytef*>(const_cast<char*>(buffer.data() + offset));
            stage.stream.avail_in = static_cast<uInt>(slice);
            offset += slice;
        }

        stage.stream.next_out = reinterpret_cast<Bytef*>(chunk);
        stage.stream.avail_out = static_cast<uInt>(sizeof chunk);

        int const rc = inflate(&stage.stream, Z_NO_FLUSH);
        std::size_t const produced = sizeof chunk - stage.stream.avail_out;
        if (produced > 0) out.append(chunk, produced);

        if (rc == Z_STREAM_END) {
            if (stage.stream.avail_in > 0 || offset < buffer.size()) {
                detail = "the response carried bytes after the end of its " + stage.encoding +
                    " stream";
                return false;
            }
            stage.ended = true;
            return true;
        }
        if (rc == Z_OK) continue;
        if (rc == Z_BUF_ERROR) {
            // "No progress possible, more input needed" is the normal way a
            // streaming decode pauses. With input still queued it is not that.
            if (stage.stream.avail_in > 0) {
                detail = "cannot decode the " + stage.encoding + "-encoded body: " +
                    zlib_text(stage, rc);
                return false;
            }
            return true;
        }
        detail = "cannot decode the " + stage.encoding + "-encoded body: " + zlib_text(stage, rc);
        return false;
    }
}

/** Drains a stage at end of body and requires that its stream actually ended. */
bool stage_flush(Stage& stage, std::string& out, std::string& detail)
{
    if (!stage.initialised) {
        // A stage that never saw a byte. For an empty body that is correct --
        // there is nothing to finish. For a `deflate` stage still holding the
        // one byte it was waiting on, the body was truncated below the size of
        // any valid stream, which must not pass as an empty success.
        if (!stage.held.empty()) {
            detail = "the " + stage.encoding + "-encoded body is too short to be a stream";
            return false;
        }
        return true;
    }
    if (stage.ended) return true;

    char chunk[kInflateChunk];
    for (;;) {
        stage.stream.next_in = Z_NULL;
        stage.stream.avail_in = 0;
        stage.stream.next_out = reinterpret_cast<Bytef*>(chunk);
        stage.stream.avail_out = static_cast<uInt>(sizeof chunk);

        int const rc = inflate(&stage.stream, Z_FINISH);
        std::size_t const produced = sizeof chunk - stage.stream.avail_out;
        if (produced > 0) out.append(chunk, produced);

        if (rc == Z_STREAM_END) {
            stage.ended = true;
            return true;
        }
        if (rc == Z_OK) continue;
        if (rc == Z_BUF_ERROR) {
            // Out of input with output still owed, or vice versa; either way the
            // stream did not reach its end.
            detail = "the " + stage.encoding + "-encoded body ended before the stream did";
            return false;
        }
        detail = "cannot finish the " + stage.encoding + "-encoded body: " + zlib_text(stage, rc);
        return false;
    }
}

} // namespace

std::vector<std::string> parse_content_encodings(std::string_view value)
{
    std::vector<std::string> encodings;
    std::size_t at = 0;
    while (at <= value.size()) {
        std::size_t const comma = value.find(',', at);
        std::string_view const piece =
            value.substr(at, comma == std::string_view::npos ? std::string_view::npos : comma - at);
        std::string token = ascii_lower(trim(piece));
        // Drop any parameters ("gzip; q=1" is not what a server sends back, but
        // it costs one branch) and ignore identity, which is the absence of a
        // transformation rather than one.
        if (auto const semi = token.find(';'); semi != std::string::npos) {
            token = trim(std::string_view(token).substr(0, semi));
        }
        if (!token.empty() && token != "identity") encodings.push_back(token);
        if (comma == std::string_view::npos) break;
        at = comma + 1;
    }
    return encodings;
}

struct ContentDecoder::Impl {
    // Holds Stages by pointer because a Stage owns an inflater and is therefore
    // neither copyable nor movable (see the class comment).
    std::vector<std::unique_ptr<Stage>> stages;
    std::size_t decoded = 0;
};

ContentDecoder::ContentDecoder() : m_impl(new Impl) {}

ContentDecoder::~ContentDecoder() = default;

bool ContentDecoder::configure(std::vector<std::string> const& encodings, std::string& detail)
{
    m_impl->stages.clear();
    m_impl->decoded = 0;

    for (std::string const& encoding : encodings) {
        if (encoding != "gzip" && encoding != "x-gzip" && encoding != "deflate") {
            detail = "the server sent a " + encoding +
                "-encoded body, which this client never offered to decode";
            return false;
        }
        auto stage = std::make_unique<Stage>();
        stage->encoding = encoding;
        stage->sniff = encoding == "deflate";
        m_impl->stages.push_back(std::move(stage));
    }
    return true;
}

bool ContentDecoder::active() const
{
    return !m_impl->stages.empty();
}

bool ContentDecoder::push(char const* data, std::size_t size, std::string& out,
                          std::string& detail)
{
    if (size == 0) return true;

    // Layers were applied by the sender in header order, so they come off in
    // reverse: `gzip, gzip` means the body was gzipped twice, outer layer first.
    std::string buffer(data, size);
    for (std::size_t i = m_impl->stages.size(); i-- > 0;) {
        std::string next;
        if (!stage_feed(*m_impl->stages[i], buffer, next, detail)) return false;
        buffer.swap(next);
    }
    m_impl->decoded += buffer.size();
    out.append(buffer);
    return true;
}

bool ContentDecoder::finish(std::string& out, std::string& detail)
{
    std::size_t const before = out.size();
    for (std::size_t i = m_impl->stages.size(); i-- > 0;) {
        std::string produced;
        if (!stage_flush(*m_impl->stages[i], produced, detail)) return false;
        for (std::size_t j = i; j-- > 0;) {
            std::string next;
            if (!stage_feed(*m_impl->stages[j], produced, next, detail)) return false;
            produced.swap(next);
        }
        out.append(produced);
    }
    m_impl->decoded += out.size() - before;
    return true;
}

std::size_t ContentDecoder::decoded_bytes() const
{
    return m_impl->decoded;
}

} // namespace detail
} // namespace nodestone
