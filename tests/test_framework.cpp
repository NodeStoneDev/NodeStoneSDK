/*
 * Nodestone Client SDK — a minimal test framework.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

#include "test_framework.h"

#include "../src/internal.h"

#include <chrono>
#include <cstring>
#include <cwchar>
#include <filesystem>
#include <random>
#include <vector>

#if defined(_WIN32)
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <windows.h>
#endif

namespace nstest {

namespace fs = std::filesystem;
namespace detail = nodestone::detail;

std::vector<TestCase>& registry()
{
    // Function-local static, so registration order is well defined across
    // translation units without an initialisation-order dependency.
    static std::vector<TestCase> cases;
    return cases;
}

int run_all(int argc, char** argv)
{
    // An optional filter argument keeps the runner usable while iterating on a
    // single failing case.
    std::string filter;
    for (int i = 1; i < argc; ++i)
    {
        std::string const argument = argv[i];
        if (argument == "--filter" && i + 1 < argc)
        {
            filter = argv[++i];
        }
        else if (argument.rfind("--filter=", 0) == 0)
        {
            filter = argument.substr(9);
        }
    }

    int passed = 0;
    int failed = 0;
    std::vector<std::string> failures;

    std::string current_suite;
    for (TestCase const& test : registry())
    {
        std::string const full = std::string(test.suite) + "." + test.name;
        if (!filter.empty() && full.find(filter) == std::string::npos) continue;

        if (current_suite != test.suite)
        {
            current_suite = test.suite;
            std::printf("\n[%s]\n", current_suite.c_str());
        }

        std::printf("  %-52s ", test.name);
        std::fflush(stdout);

        try
        {
            test.body();
            std::printf("ok\n");
            ++passed;
        }
        catch (AssertionFailure const& failure)
        {
            std::printf("FAILED\n      %s\n", failure.what());
            failures.push_back(full + ": " + failure.what());
            ++failed;
        }
        catch (std::exception const& error)
        {
            std::printf("FAILED (unexpected exception)\n      %s\n", error.what());
            failures.push_back(full + ": unexpected exception: " + error.what());
            ++failed;
        }
        catch (...)
        {
            std::printf("FAILED (unknown exception)\n");
            failures.push_back(full + ": unknown exception");
            ++failed;
        }
    }

    std::printf("\n%d passed, %d failed\n", passed, failed);
    if (!failures.empty())
    {
        std::printf("\nfailures:\n");
        for (std::string const& failure : failures)
            std::printf("  %s\n", failure.c_str());
    }
    return failed == 0 ? 0 : 1;
}

namespace {

// fs::remove_all() enumerates through libstdc++, which misreads a \\?\ path:
// handed a 285 character directory it listed the entries of the drive root.
// Win32 understands the prefix, so walk the tree with it and remove each
// directory after its children.
void remove_tree(std::string const& path)
{
#if defined(_WIN32)
    std::vector<std::wstring> pending;
    pending.push_back(detail::native(detail::to_path(path)).native());
    std::vector<std::wstring> directories;
    while (!pending.empty())
    {
        std::wstring const directory = pending.back();
        pending.pop_back();
        directories.push_back(directory);

        WIN32_FIND_DATAW data;
        HANDLE const handle = ::FindFirstFileW((directory + L"\\*").c_str(), &data);
        if (handle == INVALID_HANDLE_VALUE) continue;
        do
        {
            if (std::wcscmp(data.cFileName, L".") == 0 || std::wcscmp(data.cFileName, L"..") == 0)
                continue;
            std::wstring const child = directory + L"\\" + data.cFileName;
            if ((data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0)
                pending.push_back(child);
            else
                ::DeleteFileW(child.c_str());
        } while (::FindNextFileW(handle, &data));
        ::FindClose(handle);
    }
    for (auto it = directories.rbegin(); it != directories.rend(); ++it)
        ::RemoveDirectoryW(it->c_str());
#else
    std::error_code ec;
    fs::remove_all(path, ec);
#endif
}

} // namespace

TempDir::TempDir(std::string const& label)
{
    std::error_code ec;
    auto const stamp = std::chrono::steady_clock::now().time_since_epoch().count();
    std::random_device device;
    std::uint32_t const salt = device();
    m_path = detail::to_utf8(fs::temp_directory_path(ec) /
                             ("nodestone-test-" + label + "-" + std::to_string(stamp) + "-" +
                              std::to_string(salt)));
    fs::create_directories(detail::native(detail::to_path(m_path)), ec);
}

TempDir::~TempDir()
{
    // Not remove_all(): a test may have created a tree longer than MAX_PATH,
    // and libstdc++ misreads those paths here (see remove_tree).
    remove_tree(m_path);
}

std::string TempDir::sub(std::string const& name) const
{
    return detail::to_utf8(detail::to_path(m_path) / detail::to_path(name));
}

std::string TempDir::deep(std::size_t min_length) const
{
    std::string path = m_path;
    for (unsigned i = 1; path.size() < min_length; ++i)
        path = detail::join_path(path, "segment-" + std::to_string(i));
    return path;
}

} // namespace nstest
