/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk;

import java.util.Collection;

/**
 * Minimal JSON string helpers for the request side of the JSON C ABI.
 *
 * <p>Java only ever needs to <em>write</em> JSON: every response is decoded by
 * the JNI layer straight into the existing Java value objects with
 * nlohmann::json. Keeping this tiny avoids adding a JSON dependency to the
 * binding.
 */
final class Json {

    private Json() {
    }

    /** Quotes a string as a JSON string literal, including the surrounding quotes. */
    static String quote(String value) {
        StringBuilder out = new StringBuilder(value.length() + 2);
        out.append('"');
        for (int i = 0; i < value.length(); i++) {
            char c = value.charAt(i);
            switch (c) {
                case '"':
                    out.append("\\\"");
                    break;
                case '\\':
                    out.append("\\\\");
                    break;
                case '\b':
                    out.append("\\b");
                    break;
                case '\f':
                    out.append("\\f");
                    break;
                case '\n':
                    out.append("\\n");
                    break;
                case '\r':
                    out.append("\\r");
                    break;
                case '\t':
                    out.append("\\t");
                    break;
                default:
                    if (c < 0x20) {
                        appendUnicodeEscape(out, c);
                    } else if (Character.isHighSurrogate(c)) {
                        if (i + 1 < value.length() && Character.isLowSurrogate(value.charAt(i + 1))) {
                            out.append(c).append(value.charAt(++i));
                        } else {
                            // A lone surrogate is not valid UTF-8; escape it so
                            // the native side receives a well-formed string.
                            appendUnicodeEscape(out, c);
                        }
                    } else if (Character.isLowSurrogate(c)) {
                        appendUnicodeEscape(out, c);
                    } else {
                        out.append(c);
                    }
                    break;
            }
        }
        out.append('"');
        return out.toString();
    }

    /** A JSON array of strings, preserving order. */
    static String array(Collection<String> values) {
        StringBuilder out = new StringBuilder();
        out.append('[');
        boolean first = true;
        for (String value : values) {
            if (!first) {
                out.append(',');
            }
            first = false;
            out.append(quote(value));
        }
        out.append(']');
        return out.toString();
    }

    /** A JSON array of strings, preserving order. */
    static String array(String[] values) {
        StringBuilder out = new StringBuilder();
        out.append('[');
        for (int i = 0; i < values.length; i++) {
            if (i > 0) {
                out.append(',');
            }
            out.append(quote(values[i]));
        }
        out.append(']');
        return out.toString();
    }

    private static void appendUnicodeEscape(StringBuilder out, char c) {
        out.append(String.format("\\u%04x", (int) c));
    }
}
