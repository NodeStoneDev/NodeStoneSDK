/*
 * Nodestone Client SDK — a minimal test framework.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 *
 * Deliberately tiny: the SDK ships its own tests so a packager can run them
 * without pulling in a dependency, and the whole thing is a registry of
 * name/function pairs plus a handful of assertion macros.
 */

#ifndef NODESTONE_TEST_FRAMEWORK_H
#define NODESTONE_TEST_FRAMEWORK_H

#include <cstdio>
#include <exception>
#include <functional>
#include <type_traits>
#include <string>
#include <vector>

namespace nstest {

struct TestCase {
    char const* suite;
    char const* name;
    void (*body)();
};

/** Registry access, filled in by `NSTEST_CASE`. */
std::vector<TestCase>& registry();

/**
 * Registers a test. The suite name groups cases in the output; the name says
 * what behaviour is being pinned down.
 */
struct Registrar {
    Registrar(char const* suite, char const* name, void (*body)())
    {
        registry().push_back(TestCase{suite, name, body});
    }
};

/** Thrown by the assertion macros; caught by the runner. */
class AssertionFailure : public std::exception {
public:
    explicit AssertionFailure(std::string message) : m_message(std::move(message)) {}
    char const* what() const noexcept override { return m_message.c_str(); }

private:
    std::string m_message;
};

/** Renders a value for an assertion message. */
inline std::string show(std::string const& v) { return "\"" + v + "\""; }
inline std::string show(char const* v) { return v ? show(std::string(v)) : "(null)"; }
inline std::string show(bool v) { return v ? "true" : "false"; }

/**
 * Enums are shown by their numeric value, wrapped so the message says which
 * type it was. Without this, an assertion on an `enum class` would fail to
 * compile, which is an unhelpful way to find out a value is wrong.
 */
template <typename T, typename std::enable_if<std::is_enum<T>::value, int>::type = 0>
std::string show(T const& v)
{
    return std::to_string(static_cast<long long>(v));
}

template <typename T, typename std::enable_if<!std::is_enum<T>::value, int>::type = 0>
std::string show(T const& v)
{
    return std::to_string(v);
}

/** Runs every registered test; returns the process exit code. */
int run_all(int argc, char** argv);

} // namespace nstest

#define NSTEST_CASE(suite, name)                                                  \
    static void nstest_body_##suite##_##name();                                   \
    static ::nstest::Registrar nstest_registrar_##suite##_##name(                 \
        #suite, #name, &nstest_body_##suite##_##name);                            \
    static void nstest_body_##suite##_##name()

#define NSTEST_FAIL(message)                                                      \
    throw ::nstest::AssertionFailure(std::string(__FILE__) + ":"                  \
        + std::to_string(__LINE__) + ": " + (message))

#define NSTEST_CHECK(condition)                                                   \
    do {                                                                          \
        if (!(condition)) NSTEST_FAIL("expected: " #condition);                    \
    } while (false)

#define NSTEST_CHECK_EQ(actual, expected)                                         \
    do {                                                                          \
        auto const& nstest_a = (actual);                                           \
        auto const& nstest_e = (expected);                                         \
        if (!(nstest_a == nstest_e))                                               \
            NSTEST_FAIL(std::string("expected " #actual " == " #expected "\n  actual:   ") \
                + ::nstest::show(nstest_a) + "\n  expected: " + ::nstest::show(nstest_e)); \
    } while (false)

#define NSTEST_CHECK_NE(actual, unexpected)                                       \
    do {                                                                          \
        auto const& nstest_a = (actual);                                           \
        auto const& nstest_u = (unexpected);                                       \
        if (nstest_a == nstest_u)                                                  \
            NSTEST_FAIL(std::string("expected " #actual " != " #unexpected ", got ") \
                + ::nstest::show(nstest_a));                                       \
    } while (false)

/**
 * Asserts that `expression` throws a `T` whose `what()` contains `needle`.
 * `what()` is checked because the SDK's error messages carry the diagnostic
 * payload (which URL, which hash) that a launcher is expected to log.
 */
#define NSTEST_CHECK_THROWS(expression, T, needle)                                \
    do {                                                                          \
        bool nstest_caught = false;                                                \
        try {                                                                     \
            (void)(expression);                                                    \
        } catch (T const& nstest_error) {                                          \
            nstest_caught = true;                                                  \
            std::string const nstest_text = nstest_error.what();                    \
            if (nstest_text.find(needle) == std::string::npos)                      \
                NSTEST_FAIL(std::string("exception text did not contain \"")        \
                    + (needle) + "\"\n  actual: " + nstest_text);                   \
        }                                                                         \
        if (!nstest_caught) NSTEST_FAIL("expected " #expression " to throw " #T);   \
    } while (false)

/** A scratch directory that removes itself, so failed tests leave no litter. */
namespace nstest {
class TempDir {
public:
    explicit TempDir(std::string const& label);
    ~TempDir();
    TempDir(TempDir const&) = delete;
    TempDir& operator=(TempDir const&) = delete;

    std::string const& path() const { return m_path; }
    std::string sub(std::string const& name) const;

    /**
     * A path below this one that is at least `min_length` characters long, for
     * the cases that only fail past MAX_PATH. Nothing is created: the caller
     * makes the directories, which is the step under test.
     */
    std::string deep(std::size_t min_length) const;

private:
    std::string m_path;
};
} // namespace nstest

#endif /* NODESTONE_TEST_FRAMEWORK_H */
