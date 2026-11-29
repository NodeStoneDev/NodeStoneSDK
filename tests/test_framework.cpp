/*
 * Nodestone Client SDK — a minimal test framework.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

#include "test_framework.h"

#include <chrono>
#include <cstring>
#include <filesystem>
#include <random>

namespace nstest {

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

TempDir::TempDir(std::string const& label)
{
    std::error_code ec;
    auto const stamp = std::chrono::steady_clock::now().time_since_epoch().count();
    std::random_device device;
    std::uint32_t const salt = device();
    m_path = (std::filesystem::temp_directory_path(ec)
              / ("nodestone-test-" + label + "-" + std::to_string(stamp) + "-"
                 + std::to_string(salt)))
                 .string();
    std::filesystem::create_directories(m_path, ec);
}

TempDir::~TempDir()
{
    std::error_code ec;
    std::filesystem::remove_all(m_path, ec);
}

std::string TempDir::sub(std::string const& name) const
{
    return (std::filesystem::path(m_path) / name).string();
}

} // namespace nstest
