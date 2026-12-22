/*
 * Nodestone Client SDK — .NET binding: C ABI (nodestone) interop.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

namespace Nodestone
{
    /// <summary>
    /// P/Invoke declarations for the opaque JSON-based C ABI.
    /// Every call passes configuration and operation arguments as UTF-8 JSON
    /// and receives JSON back; no native structs cross the boundary.
    /// </summary>
    internal static class NativeMethods
    {
        private const string Library = "nodestone";

        [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
        internal delegate void ProgressCallbackNative(IntPtr user, IntPtr progressJson);

        [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
        internal delegate void LogCallbackNative(IntPtr user, IntPtr logJson);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern uint nodestone_abi_version();

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern IntPtr nodestone_version();

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern IntPtr nodestone_libtorrent_version();

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern IntPtr nodestone_ncp_version();

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern IntPtr nodestone_default_compass_url();

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern IntPtr nodestone_default_metadata_base_url();

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern int nodestone_nsfid_for_url(
            IntPtr origUrl, out IntPtr outNsfid, out IntPtr errorJson);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern void nodestone_string_free(IntPtr text);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern IntPtr nodestone_client_open(IntPtr configJson, out IntPtr errorJson);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern void nodestone_client_close(IntPtr client);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern int nodestone_client_call(
            IntPtr client,
            IntPtr opJson,
            ProgressCallbackNative? progressCallback,
            LogCallbackNative? logCallback,
            IntPtr user,
            IntPtr cancel,
            out IntPtr outJson);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern void nodestone_client_set_log_callback(
            IntPtr client,
            LogCallbackNative? callback,
            IntPtr user);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern IntPtr nodestone_cancel_new();

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern void nodestone_cancel_cancel(IntPtr cancel);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern int nodestone_cancel_is_cancelled(IntPtr cancel);

        [DllImport(Library, CallingConvention = CallingConvention.Cdecl, ExactSpelling = true)]
        internal static extern void nodestone_cancel_free(IntPtr cancel);
    }

    /// <summary>UTF-8 allocation and decoding helpers for the C ABI.</summary>
    internal static class Utf8Helper
    {
        internal static IntPtr AllocString(string? text)
        {
            if (text == null) return IntPtr.Zero;
            byte[] bytes = Encoding.UTF8.GetBytes(text);
            IntPtr buffer = Marshal.AllocHGlobal(bytes.Length + 1);
            if (bytes.Length != 0) Marshal.Copy(bytes, 0, buffer, bytes.Length);
            Marshal.WriteByte(buffer, bytes.Length, 0);
            return buffer;
        }

        internal static string ReadUtf8(IntPtr pointer)
        {
            if (pointer == IntPtr.Zero) return string.Empty;
            int length = 0;
            while (Marshal.ReadByte(pointer, length) != 0) length++;
            if (length == 0) return string.Empty;
            byte[] bytes = new byte[length];
            Marshal.Copy(pointer, bytes, 0, length);
            return Encoding.UTF8.GetString(bytes);
        }

        internal static string ReadUtf8OrNull(IntPtr pointer)
        {
            return pointer == IntPtr.Zero ? null! : ReadUtf8(pointer);
        }

        /// <summary>Reads a library-owned output string and frees it with nodestone_string_free.</summary>
        internal static string TakeOutputString(IntPtr pointer)
        {
            if (pointer == IntPtr.Zero) return string.Empty;
            try
            {
                return ReadUtf8(pointer);
            }
            finally
            {
                NativeMethods.nodestone_string_free(pointer);
            }
        }

        /// <summary>Reads a library-owned static string (never freed).</summary>
        internal static string ReadStaticString(IntPtr pointer)
        {
            return ReadUtf8(pointer);
        }
    }
}
