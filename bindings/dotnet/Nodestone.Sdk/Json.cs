/*
 * Nodestone Client SDK — .NET binding: small JSON helper for the opaque C ABI 5.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

using System;
using System.Collections;
using System.Collections.Generic;
using System.Globalization;
using System.Text;

namespace Nodestone
{
    /// <summary>
    /// Minimal JSON reader/writer used by the C ABI 5 binding. The managed
    /// binding targets netstandard2.0 and does not take a package dependency on
    /// System.Text.Json, so this covers exactly the JSON shapes the ABI uses:
    /// null, bool, numbers, strings, arrays and objects.
    /// </summary>
    /// <remarks>
    /// Parsed values are <see cref="Dictionary{TKey,TValue}"/> (string keys),
    /// <see cref="List{T}"/> of objects, <see cref="string"/>,
    /// <see cref="long"/> (or <see cref="double"/> for non-integral numbers),
    /// <see cref="bool"/>, or null.
    /// </remarks>
    internal static class Json
    {
        internal static object? Parse(string text)
        {
            if (text == null) throw new FormatException("JSON input is null.");
            Parser parser = new Parser(text);
            object? value = parser.ParseValue();
            parser.SkipWhitespace();
            if (!parser.AtEnd) throw new FormatException("Trailing data after JSON value.");
            return value;
        }

        internal static Dictionary<string, object?> ParseObject(string text)
        {
            object? value = Parse(text);
            Dictionary<string, object?>? obj = value as Dictionary<string, object?>;
            if (obj == null) throw new FormatException("Expected a JSON object.");
            return obj;
        }

        internal static string Serialize(object? value)
        {
            StringBuilder builder = new StringBuilder();
            Write(builder, value);
            return builder.ToString();
        }

        internal static Dictionary<string, object?> ExpectObject(object? value, string context)
        {
            Dictionary<string, object?>? obj = value as Dictionary<string, object?>;
            if (obj == null) throw new FormatException(context + " must be a JSON object.");
            return obj;
        }

        internal static List<object?> ExpectArray(object? value, string context)
        {
            List<object?>? list = value as List<object?>;
            if (list == null) throw new FormatException(context + " must be a JSON array.");
            return list;
        }

        internal static bool Has(Dictionary<string, object?> obj, string key)
        {
            return obj.ContainsKey(key);
        }

        internal static string GetString(Dictionary<string, object?> obj, string key)
        {
            object? value;
            if (!obj.TryGetValue(key, out value)) throw new FormatException("Missing JSON field '" + key + "'.");
            string? text = value as string;
            if (text == null) throw new FormatException("JSON field '" + key + "' must be a string.");
            return text;
        }

        internal static string GetStringOrNull(Dictionary<string, object?> obj, string key)
        {
            object? value;
            if (!obj.TryGetValue(key, out value) || value == null) return null;
            string? text = value as string;
            if (text == null) throw new FormatException("JSON field '" + key + "' must be a string or null.");
            return text;
        }

        internal static string GetStringOrEmpty(Dictionary<string, object?> obj, string key)
        {
            return GetStringOrNull(obj, key) ?? string.Empty;
        }

        internal static bool GetBool(Dictionary<string, object?> obj, string key)
        {
            object? value;
            if (!obj.TryGetValue(key, out value)) throw new FormatException("Missing JSON field '" + key + "'.");
            if (!(value is bool)) throw new FormatException("JSON field '" + key + "' must be a boolean.");
            return (bool)value;
        }

        internal static long GetInt64(Dictionary<string, object?> obj, string key)
        {
            object? value;
            if (!obj.TryGetValue(key, out value)) throw new FormatException("Missing JSON field '" + key + "'.");
            return ToInt64(value, key);
        }

        internal static int GetInt32(Dictionary<string, object?> obj, string key)
        {
            long value = GetInt64(obj, key);
            if (value < int.MinValue || value > int.MaxValue)
                throw new FormatException("JSON field '" + key + "' is outside the Int32 range.");
            return (int)value;
        }

        internal static double GetDouble(Dictionary<string, object?> obj, string key)
        {
            object? value;
            if (!obj.TryGetValue(key, out value)) throw new FormatException("Missing JSON field '" + key + "'.");
            if (value is long) return (long)value;
            if (value is double) return (double)value;
            throw new FormatException("JSON field '" + key + "' must be a number.");
        }

        internal static long ToInt64(object? value, string context)
        {
            if (value is long) return (long)value;
            if (value is double)
            {
                double number = (double)value;
                if (number < long.MinValue || number > long.MaxValue || Math.Floor(number) != number)
                    throw new FormatException(context + " must be an integer.");
                return (long)number;
            }
            throw new FormatException(context + " must be an integer.");
        }

        private static void Write(StringBuilder builder, object? value)
        {
            if (value == null)
            {
                builder.Append("null");
                return;
            }

            string? text = value as string;
            if (text != null)
            {
                WriteString(builder, text);
                return;
            }

            if (value is bool)
            {
                builder.Append((bool)value ? "true" : "false");
                return;
            }

            if (value is int) { builder.Append(((int)value).ToString(CultureInfo.InvariantCulture)); return; }
            if (value is long) { builder.Append(((long)value).ToString(CultureInfo.InvariantCulture)); return; }
            if (value is uint) { builder.Append(((uint)value).ToString(CultureInfo.InvariantCulture)); return; }
            if (value is ulong) { builder.Append(((ulong)value).ToString(CultureInfo.InvariantCulture)); return; }
            if (value is short) { builder.Append(((short)value).ToString(CultureInfo.InvariantCulture)); return; }
            if (value is ushort) { builder.Append(((ushort)value).ToString(CultureInfo.InvariantCulture)); return; }
            if (value is byte) { builder.Append(((byte)value).ToString(CultureInfo.InvariantCulture)); return; }
            if (value is sbyte) { builder.Append(((sbyte)value).ToString(CultureInfo.InvariantCulture)); return; }
            if (value is double)
            {
                double number = (double)value;
                if (double.IsNaN(number) || double.IsInfinity(number))
                    throw new ArgumentException("JSON cannot represent NaN or infinity.");
                builder.Append(number.ToString("R", CultureInfo.InvariantCulture));
                return;
            }
            if (value is float)
            {
                float number = (float)value;
                if (float.IsNaN(number) || float.IsInfinity(number))
                    throw new ArgumentException("JSON cannot represent NaN or infinity.");
                builder.Append(number.ToString("R", CultureInfo.InvariantCulture));
                return;
            }
            if (value is decimal)
            {
                builder.Append(((decimal)value).ToString(CultureInfo.InvariantCulture));
                return;
            }

            IDictionary<string, object?>? obj = value as IDictionary<string, object?>;
            if (obj != null)
            {
                builder.Append('{');
                bool first = true;
                foreach (KeyValuePair<string, object?> entry in obj)
                {
                    if (!first) builder.Append(',');
                    first = false;
                    WriteString(builder, entry.Key);
                    builder.Append(':');
                    Write(builder, entry.Value);
                }
                builder.Append('}');
                return;
            }

            IEnumerable? enumerable = value as IEnumerable;
            if (enumerable != null)
            {
                builder.Append('[');
                bool first = true;
                foreach (object? item in enumerable)
                {
                    if (!first) builder.Append(',');
                    first = false;
                    Write(builder, item);
                }
                builder.Append(']');
                return;
            }

            throw new ArgumentException("Unsupported JSON value type: " + value.GetType().FullName);
        }

        private static void WriteString(StringBuilder builder, string text)
        {
            builder.Append('"');
            foreach (char c in text)
            {
                switch (c)
                {
                    case '"': builder.Append("\\\""); break;
                    case '\\': builder.Append("\\\\"); break;
                    case '\b': builder.Append("\\b"); break;
                    case '\f': builder.Append("\\f"); break;
                    case '\n': builder.Append("\\n"); break;
                    case '\r': builder.Append("\\r"); break;
                    case '\t': builder.Append("\\t"); break;
                    default:
                        if (c < 0x20)
                            builder.Append("\\u").Append(((int)c).ToString("x4", CultureInfo.InvariantCulture));
                        else
                            builder.Append(c);
                        break;
                }
            }
            builder.Append('"');
        }

        private sealed class Parser
        {
            private readonly string m_text;
            private int m_index;

            internal Parser(string text)
            {
                m_text = text;
                m_index = 0;
            }

            internal bool AtEnd => m_index >= m_text.Length;

            internal void SkipWhitespace()
            {
                while (m_index < m_text.Length)
                {
                    char c = m_text[m_index];
                    if (c == ' ' || c == '\t' || c == '\n' || c == '\r') m_index++;
                    else break;
                }
            }

            internal object? ParseValue(int depth = 0)
            {
                if (depth > 128) throw new FormatException("JSON nesting is too deep.");
                SkipWhitespace();
                if (AtEnd) throw new FormatException("Unexpected end of JSON input.");
                char c = m_text[m_index];
                if (c == '{') return ParseObjectValue(depth);
                if (c == '[') return ParseArrayValue(depth);
                if (c == '"') return ParseStringValue();
                if (c == 't') { ExpectLiteral("true"); return true; }
                if (c == 'f') { ExpectLiteral("false"); return false; }
                if (c == 'n') { ExpectLiteral("null"); return null; }
                if (c == '-' || (c >= '0' && c <= '9')) return ParseNumberValue();
                throw new FormatException("Unexpected JSON character '" + c + "'.");
            }

            private Dictionary<string, object?> ParseObjectValue(int depth)
            {
                Dictionary<string, object?> obj = new Dictionary<string, object?>();
                m_index++;
                SkipWhitespace();
                if (!AtEnd && m_text[m_index] == '}') { m_index++; return obj; }
                while (true)
                {
                    SkipWhitespace();
                    if (AtEnd || m_text[m_index] != '"')
                        throw new FormatException("Expected an object key string.");
                    string key = ParseStringValue();
                    SkipWhitespace();
                    if (AtEnd || m_text[m_index] != ':') throw new FormatException("Expected ':' after object key.");
                    m_index++;
                    object? value = ParseValue(depth + 1);
                    obj[key] = value;
                    SkipWhitespace();
                    if (AtEnd) throw new FormatException("Unterminated JSON object.");
                    char c = m_text[m_index++];
                    if (c == ',') continue;
                    if (c == '}') return obj;
                    throw new FormatException("Expected ',' or '}' in JSON object.");
                }
            }

            private List<object?> ParseArrayValue(int depth)
            {
                List<object?> list = new List<object?>();
                m_index++;
                SkipWhitespace();
                if (!AtEnd && m_text[m_index] == ']') { m_index++; return list; }
                while (true)
                {
                    object? value = ParseValue(depth + 1);
                    list.Add(value);
                    SkipWhitespace();
                    if (AtEnd) throw new FormatException("Unterminated JSON array.");
                    char c = m_text[m_index++];
                    if (c == ',') continue;
                    if (c == ']') return list;
                    throw new FormatException("Expected ',' or ']' in JSON array.");
                }
            }

            private string ParseStringValue()
            {
                if (m_text[m_index] != '"') throw new FormatException("Expected a JSON string.");
                m_index++;
                StringBuilder builder = new StringBuilder();
                while (true)
                {
                    if (AtEnd) throw new FormatException("Unterminated JSON string.");
                    char c = m_text[m_index++];
                    if (c == '"') return builder.ToString();
                    if (c < 0x20) throw new FormatException("Unescaped control character in JSON string.");
                    if (c != '\\')
                    {
                        builder.Append(c);
                        continue;
                    }
                    if (AtEnd) throw new FormatException("Unterminated JSON escape.");
                    char escape = m_text[m_index++];
                    switch (escape)
                    {
                        case '"': builder.Append('"'); break;
                        case '\\': builder.Append('\\'); break;
                        case '/': builder.Append('/'); break;
                        case 'b': builder.Append('\b'); break;
                        case 'f': builder.Append('\f'); break;
                        case 'n': builder.Append('\n'); break;
                        case 'r': builder.Append('\r'); break;
                        case 't': builder.Append('\t'); break;
                        case 'u':
                            if (m_index + 4 > m_text.Length)
                                throw new FormatException("Incomplete \\u escape in JSON string.");
                            int code = 0;
                            for (int i = 0; i < 4; i++)
                            {
                                char hex = m_text[m_index++];
                                int digit;
                                if (hex >= '0' && hex <= '9') digit = hex - '0';
                                else if (hex >= 'a' && hex <= 'f') digit = hex - 'a' + 10;
                                else if (hex >= 'A' && hex <= 'F') digit = hex - 'A' + 10;
                                else throw new FormatException("Invalid \\u escape in JSON string.");
                                code = (code << 4) | digit;
                            }
                            builder.Append((char)code);
                            break;
                        default:
                            throw new FormatException("Invalid JSON escape '\\" + escape + "'.");
                    }
                }
            }

            private object ParseNumberValue()
            {
                int start = m_index;
                if (m_text[m_index] == '-') m_index++;
                if (AtEnd) throw new FormatException("Incomplete JSON number.");
                if (m_text[m_index] == '0') m_index++;
                else if (m_text[m_index] >= '1' && m_text[m_index] <= '9')
                {
                    while (!AtEnd && m_text[m_index] >= '0' && m_text[m_index] <= '9') m_index++;
                }
                else throw new FormatException("Invalid JSON number.");

                bool isFloat = false;
                if (!AtEnd && m_text[m_index] == '.')
                {
                    isFloat = true;
                    m_index++;
                    int digits = 0;
                    while (!AtEnd && m_text[m_index] >= '0' && m_text[m_index] <= '9') { m_index++; digits++; }
                    if (digits == 0) throw new FormatException("Invalid JSON number fraction.");
                }
                if (!AtEnd && (m_text[m_index] == 'e' || m_text[m_index] == 'E'))
                {
                    isFloat = true;
                    m_index++;
                    if (!AtEnd && (m_text[m_index] == '+' || m_text[m_index] == '-')) m_index++;
                    int digits = 0;
                    while (!AtEnd && m_text[m_index] >= '0' && m_text[m_index] <= '9') { m_index++; digits++; }
                    if (digits == 0) throw new FormatException("Invalid JSON number exponent.");
                }

                string token = m_text.Substring(start, m_index - start);
                if (!isFloat)
                {
                    long integer;
                    if (long.TryParse(token, NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out integer))
                        return integer;
                }
                double real;
                if (!double.TryParse(token, NumberStyles.Float, CultureInfo.InvariantCulture, out real))
                    throw new FormatException("JSON number is out of range.");
                return real;
            }

            private void ExpectLiteral(string literal)
            {
                if (m_index + literal.Length > m_text.Length ||
                    string.CompareOrdinal(m_text, m_index, literal, 0, literal.Length) != 0)
                    throw new FormatException("Invalid JSON literal; expected '" + literal + "'.");
                m_index += literal.Length;
            }
        }
    }
}
