/*
 * Nodestone Client SDK — the `.nodestone` SQLite state.
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 *
 * Everything that has to survive a restart lives here: the accepted manifest
 * revision, the NSFID -> target-hash index, whether each torrent's file tree
 * has already been expanded into that index, the verified bytes of the v0.11
 * entry-index document, and where the whole-file payloads it points at live.
 *
 * Two invariants drive the design:
 *
 *  1. `torrents_state.is_expanded` and the corresponding `nsci_cache` rows are
 *     written in the *same* transaction. A crash therefore never leaves a
 *     torrent marked as expanded while its rows are missing, which would make
 *     lookups fail permanently with no way to notice.
 *  2. Applying a new manifest drops every row belonging to a torrent hash that
 *     the manifest no longer lists, in the same transaction that records the
 *     new revision. Caches cannot go stale behind a successful refresh.
 */

#include "internal.h"

#include <sqlite3.h>

#include <algorithm>
#include <set>
#include <string_view>

namespace nodestone {
namespace detail {

namespace {

/** Turns a sqlite3 return code into an Error, with the connection's message. */
[[noreturn]] void throw_sqlite(sqlite3* db, int code, std::string const& what)
{
    std::string message = what;
    message += " (sqlite: ";
    message += db ? sqlite3_errmsg(db) : sqlite3_errstr(code);
    message += ")";
    throw Error(ErrorCode::StorageFailure, std::move(message));
}

class Statement {
public:
    Statement(sqlite3* db, char const* sql) : m_db(db)
    {
        if (sqlite3_prepare_v2(db, sql, -1, &m_stmt, nullptr) != SQLITE_OK)
            throw_sqlite(db, SQLITE_ERROR, std::string("cannot prepare: ") + sql);
    }
    ~Statement()
    {
        if (m_stmt) sqlite3_finalize(m_stmt);
    }
    Statement(Statement const&) = delete;
    Statement& operator=(Statement const&) = delete;

    sqlite3_stmt* get() const { return m_stmt; }

    void bind(int index, std::string const& value)
    {
        if (sqlite3_bind_text(m_stmt, index, value.c_str(),
                              static_cast<int>(value.size()), SQLITE_TRANSIENT) != SQLITE_OK)
            throw_sqlite(m_db, SQLITE_ERROR, "cannot bind a text parameter");
    }
    void bind(int index, long long value)
    {
        if (sqlite3_bind_int64(m_stmt, index, value) != SQLITE_OK)
            throw_sqlite(m_db, SQLITE_ERROR, "cannot bind an integer parameter");
    }
    /**
     * Binds raw bytes.
     *
     * A cast is not enough here: `bind()` takes the text length from
     * `strlen()`, so a payload with an embedded NUL would be truncated. SQLite
     * is told the exact length and copies the buffer, so the caller's string
     * may go away immediately.
     */
    void bind_blob(int index, std::string_view value)
    {
        if (sqlite3_bind_blob(m_stmt, index, value.data(), static_cast<int>(value.size()),
                              SQLITE_TRANSIENT) != SQLITE_OK)
            throw_sqlite(m_db, SQLITE_ERROR, "cannot bind a blob parameter");
    }

    /** Steps once. Returns true when a row is available. */
    bool step()
    {
        int const rc = sqlite3_step(m_stmt);
        if (rc == SQLITE_ROW) return true;
        if (rc == SQLITE_DONE) return false;
        throw_sqlite(m_db, rc, "statement execution failed");
    }

    void execute()
    {
        if (step()) throw Error(ErrorCode::StorageFailure, "statement unexpectedly returned rows");
    }

    std::string column_text(int index) const
    {
        auto const* text = reinterpret_cast<char const*>(sqlite3_column_text(m_stmt, index));
        int const bytes = sqlite3_column_bytes(m_stmt, index);
        return text ? std::string(text, static_cast<std::size_t>(bytes)) : std::string();
    }
    long long column_int(int index) const { return sqlite3_column_int64(m_stmt, index); }
    bool column_is_null(int index) const { return sqlite3_column_type(m_stmt, index) == SQLITE_NULL; }

    /** Raw bytes of a blob column. An empty or NULL blob reads back as "". */
    std::string column_blob(int index) const
    {
        auto const* data = static_cast<char const*>(sqlite3_column_blob(m_stmt, index));
        int const bytes = sqlite3_column_bytes(m_stmt, index);
        return data ? std::string(data, static_cast<std::size_t>(bytes)) : std::string();
    }

private:
    sqlite3* m_db = nullptr;
    sqlite3_stmt* m_stmt = nullptr;
};

} // namespace

struct Store::Impl {
    sqlite3* db = nullptr;

    ~Impl()
    {
        if (db) sqlite3_close(db);
    }

    void exec(char const* sql)
    {
        char* error = nullptr;
        if (sqlite3_exec(db, sql, nullptr, nullptr, &error) != SQLITE_OK) {
            std::string message = "cannot execute SQL: ";
            message += error ? error : sqlite3_errmsg(db);
            if (error) sqlite3_free(error);
            throw Error(ErrorCode::StorageFailure, std::move(message));
        }
    }

    /** Runs `body` inside BEGIN IMMEDIATE / COMMIT, rolling back on a throw. */
    template <typename Body>
    void transaction(Body&& body)
    {
        exec("BEGIN IMMEDIATE");
        try {
            body();
        } catch (...) {
            char* error = nullptr;
            sqlite3_exec(db, "ROLLBACK", nullptr, nullptr, &error);
            if (error) sqlite3_free(error);
            throw;
        }
        exec("COMMIT");
    }
};

Store::Store(std::string root) : m_impl(new Impl), m_root(std::move(root))
{
    make_directories(join_path(m_root, "cache"));

    std::string const db_path = join_path(m_root, join_path("cache", "nsci.db"));
    int const rc = sqlite3_open_v2(db_path.c_str(), &m_impl->db,
                                   SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE, nullptr);
    if (rc != SQLITE_OK) {
        std::string message = "cannot open the cache database at " + db_path;
        message += ": ";
        message += m_impl->db ? sqlite3_errmsg(m_impl->db) : sqlite3_errstr(rc);
        if (m_impl->db) {
            sqlite3_close(m_impl->db);
            m_impl->db = nullptr;
        }
        throw Error(ErrorCode::StorageFailure, std::move(message));
    }

    // A concurrent reader (a second launcher instance, an antivirus scan) must
    // not turn into a hard failure, and WAL keeps readers off the writer's back.
    sqlite3_busy_timeout(m_impl->db, 5000);
    m_impl->exec("PRAGMA journal_mode=WAL");
    m_impl->exec("PRAGMA synchronous=NORMAL");
    m_impl->exec("PRAGMA foreign_keys=ON");

    m_impl->exec(R"sql(
        CREATE TABLE IF NOT EXISTS meta_state (
            key   TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS torrents_state (
            torrenthash TEXT PRIMARY KEY,
            is_expanded INTEGER NOT NULL DEFAULT 0,
            updated_at  INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS nsci_cache (
            nsfid       TEXT PRIMARY KEY,
            torrenthash TEXT NOT NULL,
            rel_path    TEXT,
            orig_url    TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_nsci_torrenthash ON nsci_cache(torrenthash);
        CREATE TABLE IF NOT EXISTS entry_index_documents (
            sha256 TEXT PRIMARY KEY,
            bytes  BLOB NOT NULL
        );
        CREATE TABLE IF NOT EXISTS direct_files_state (
            sha256       TEXT PRIMARY KEY,
            size         INTEGER NOT NULL,
            local_path   TEXT NOT NULL,
            last_used_at INTEGER NOT NULL
        );
    )sql");

    make_directories(torrents_dir());
}

Store::~Store() = default;

std::string Store::torrents_dir() const
{
    return join_path(m_root, "torrents");
}

std::string Store::torrent_path(std::string const& torrenthash) const
{
    return join_path(torrents_dir(), torrenthash + ".torrent");
}

// ---------------------------------------------------------------------------
// meta_state
// ---------------------------------------------------------------------------

std::optional<std::string> Store::get_meta(std::string const& key)
{
    Statement statement(m_impl->db, "SELECT value FROM meta_state WHERE key = ?1");
    statement.bind(1, key);
    if (!statement.step()) return std::nullopt;
    return statement.column_text(0);
}

void Store::set_meta(std::string const& key, std::string const& value)
{
    Statement statement(m_impl->db,
                        "INSERT INTO meta_state(key, value) VALUES(?1, ?2) "
                        "ON CONFLICT(key) DO UPDATE SET value = excluded.value");
    statement.bind(1, key);
    statement.bind(2, value);
    statement.execute();
}

long long Store::get_revision()
{
    auto const value = get_meta("revision");
    if (!value) return -1;
    try {
        return std::stoll(*value);
    } catch (std::exception const&) {
        // a corrupt revision must not be treated as "very new": dropping it
        // makes the next manifest acceptable, which is the safe direction
        return -1;
    }
}

void Store::set_revision(long long revision)
{
    m_impl->transaction([&] {
        set_meta("revision", std::to_string(revision));
        set_meta("revision_fetched_at", std::to_string(now_seconds()));
    });
}

// ---------------------------------------------------------------------------
// torrents_state
// ---------------------------------------------------------------------------

bool Store::is_expanded(std::string const& torrenthash)
{
    Statement statement(m_impl->db,
                        "SELECT is_expanded FROM torrents_state WHERE torrenthash = ?1");
    statement.bind(1, torrenthash);
    if (!statement.step()) return false;
    return statement.column_int(0) != 0;
}

void Store::mark_expanded(std::string const& torrenthash)
{
    Statement statement(m_impl->db,
                        "INSERT INTO torrents_state(torrenthash, is_expanded, updated_at) "
                        "VALUES(?1, 1, ?2) "
                        "ON CONFLICT(torrenthash) DO UPDATE SET is_expanded = 1, "
                        "updated_at = excluded.updated_at");
    statement.bind(1, torrenthash);
    statement.bind(2, static_cast<long long>(now_seconds()));
    statement.execute();
}

std::vector<std::string> Store::unexpanded_torrents()
{
    Statement statement(m_impl->db,
                        "SELECT torrenthash FROM torrents_state WHERE is_expanded = 0 "
                        "ORDER BY updated_at DESC");
    std::vector<std::string> out;
    while (statement.step()) out.push_back(statement.column_text(0));
    return out;
}

std::vector<std::string> Store::torrent_hashes()
{
    std::set<std::string> hashes;
    {
        Statement statement(m_impl->db, "SELECT torrenthash FROM torrents_state");
        while (statement.step()) hashes.insert(statement.column_text(0));
    }
    {
        Statement statement(m_impl->db, "SELECT DISTINCT torrenthash FROM nsci_cache");
        while (statement.step()) hashes.insert(statement.column_text(0));
    }
    return {hashes.begin(), hashes.end()};
}

// ---------------------------------------------------------------------------
// nsci_cache
// ---------------------------------------------------------------------------

std::optional<NsciRow> Store::lookup(std::string const& nsfid)
{
    Statement statement(m_impl->db,
                        "SELECT nsfid, torrenthash, rel_path, orig_url FROM nsci_cache "
                        "WHERE nsfid = ?1");
    statement.bind(1, nsfid);
    if (!statement.step()) return std::nullopt;

    NsciRow row;
    row.nsfid = statement.column_text(0);
    row.torrenthash = statement.column_text(1);
    if (!statement.column_is_null(2)) row.rel_path = statement.column_text(2);
    if (!statement.column_is_null(3)) row.orig_url = statement.column_text(3);
    return row;
}

// ---------------------------------------------------------------------------
// manifest application and torrent expansion
// ---------------------------------------------------------------------------

std::vector<std::string> Store::apply_manifest(Manifest const& manifest)
{
    std::vector<std::string> dropped;

    m_impl->transaction([&] {
        // Which hashes existed before this manifest arrived?
        std::set<std::string> previous;
        {
            Statement statement(m_impl->db, "SELECT torrenthash FROM torrents_state");
            while (statement.step()) previous.insert(statement.column_text(0));
        }
        {
            Statement statement(m_impl->db, "SELECT DISTINCT torrenthash FROM nsci_cache");
            while (statement.step()) previous.insert(statement.column_text(0));
        }

        for (auto const& hash : previous) {
            if (manifest.torrents.find(hash) != manifest.torrents.end()) continue;
            // A v0.11 manifest publishes whole files in `assets.direct_file`,
            // and their SHA-256 is a target hash exactly like a v2 info-hash.
            // A row pointing at one of those is still referenced, so it must
            // not be swept just because it is not a torrent.
            if (manifest.direct_files.find(hash) != manifest.direct_files.end()) continue;

            // The torrent is gone from the manifest, so every mapping that
            // could lead a caller to it must go with it.
            {
                Statement statement(m_impl->db,
                                    "DELETE FROM nsci_cache WHERE torrenthash = ?1");
                statement.bind(1, hash);
                statement.execute();
            }
            {
                Statement statement(m_impl->db,
                                    "DELETE FROM torrents_state WHERE torrenthash = ?1");
                statement.bind(1, hash);
                statement.execute();
            }
            dropped.push_back(hash);
        }

        // `raw_kv` only carries NSFID -> hash, so an update must keep whatever
        // rel_path/orig_url an earlier expansion discovered for that NSFID.
        Statement upsert(m_impl->db,
                         "INSERT INTO nsci_cache(nsfid, torrenthash, rel_path, orig_url) "
                         "VALUES(?1, ?2, NULL, NULL) "
                         "ON CONFLICT(nsfid) DO UPDATE SET torrenthash = excluded.torrenthash");
        for (auto const& [nsfid, hash] : manifest.raw_kv) {
            upsert.bind(1, nsfid);
            upsert.bind(2, hash);
            upsert.execute();
            if (sqlite3_reset(upsert.get()) != SQLITE_OK)
                throw_sqlite(m_impl->db, SQLITE_ERROR, "cannot reset the upsert statement");
            sqlite3_clear_bindings(upsert.get());
        }

        // Make sure every referenced torrent has a state row, so that a
        // torrent with no cache rows yet is still visible as "not expanded".
        Statement ensure(m_impl->db,
                         "INSERT INTO torrents_state(torrenthash, is_expanded, updated_at) "
                         "VALUES(?1, 0, ?2) "
                         "ON CONFLICT(torrenthash) DO NOTHING");
        for (auto const& [hash, entry] : manifest.torrents) {
            (void)entry;
            ensure.bind(1, hash);
            ensure.bind(2, static_cast<long long>(now_seconds()));
            ensure.execute();
            if (sqlite3_reset(ensure.get()) != SQLITE_OK)
                throw_sqlite(m_impl->db, SQLITE_ERROR, "cannot reset the ensure statement");
            sqlite3_clear_bindings(ensure.get());
        }

        set_meta("revision", std::to_string(manifest.revision));
        set_meta("revision_fetched_at", std::to_string(now_seconds()));
        set_meta("namespace", manifest.namespace_id);
        set_meta("source_url", manifest.source_url);
        set_meta("generate_date", manifest.generate_date);
    });

    return dropped;
}

void Store::record_expansion(std::string const& torrenthash, std::vector<NsciRow> const& rows)
{
    m_impl->transaction([&] {
        Statement upsert(m_impl->db,
                         "INSERT INTO nsci_cache(nsfid, torrenthash, rel_path, orig_url) "
                         "VALUES(?1, ?2, ?3, ?4) "
                         "ON CONFLICT(nsfid) DO UPDATE SET "
                         "  torrenthash = excluded.torrenthash, "
                         "  rel_path    = excluded.rel_path, "
                         "  orig_url    = excluded.orig_url");
        for (auto const& row : rows) {
            upsert.bind(1, row.nsfid);
            upsert.bind(2, row.torrenthash.empty() ? torrenthash : row.torrenthash);
            upsert.bind(3, row.rel_path);
            upsert.bind(4, row.orig_url);
            upsert.execute();
            if (sqlite3_reset(upsert.get()) != SQLITE_OK)
                throw_sqlite(m_impl->db, SQLITE_ERROR, "cannot reset the upsert statement");
            sqlite3_clear_bindings(upsert.get());
        }

        Statement mark(m_impl->db,
                       "INSERT INTO torrents_state(torrenthash, is_expanded, updated_at) "
                       "VALUES(?1, 1, ?2) "
                       "ON CONFLICT(torrenthash) DO UPDATE SET is_expanded = 1, "
                       "updated_at = excluded.updated_at");
        mark.bind(1, torrenthash);
        mark.bind(2, static_cast<long long>(now_seconds()));
        mark.execute();
    });
}

// ---------------------------------------------------------------------------
// v0.11 entry-index documents
// ---------------------------------------------------------------------------

void Store::replace_nsci(std::map<std::string, std::string> const& kv)
{
    m_impl->transaction([&] {
        // The published mapping is authoritative: an entry that the current
        // manifest no longer lists must stop resolving, so rows outside `kv`
        // are deleted rather than left behind. Collecting them first keeps the
        // read cursor and the delete statement off each other.
        std::vector<std::string> stale;
        {
            Statement statement(m_impl->db, "SELECT nsfid FROM nsci_cache");
            while (statement.step()) {
                std::string const nsfid = statement.column_text(0);
                if (kv.find(nsfid) == kv.end()) stale.push_back(nsfid);
            }
        }
        if (!stale.empty()) {
            Statement statement(m_impl->db, "DELETE FROM nsci_cache WHERE nsfid = ?1");
            for (std::string const& nsfid : stale) {
                statement.bind(1, nsfid);
                statement.execute();
                if (sqlite3_reset(statement.get()) != SQLITE_OK)
                    throw_sqlite(m_impl->db, SQLITE_ERROR, "cannot reset the delete statement");
                sqlite3_clear_bindings(statement.get());
            }
        }

        // `raw_kv` carries only NSFID -> target hash, so an update must keep
        // whatever rel_path/orig_url an earlier expansion discovered.
        Statement upsert(m_impl->db,
                         "INSERT INTO nsci_cache(nsfid, torrenthash, rel_path, orig_url) "
                         "VALUES(?1, ?2, NULL, NULL) "
                         "ON CONFLICT(nsfid) DO UPDATE SET torrenthash = excluded.torrenthash");
        for (auto const& [nsfid, hash] : kv) {
            upsert.bind(1, nsfid);
            upsert.bind(2, hash);
            upsert.execute();
            if (sqlite3_reset(upsert.get()) != SQLITE_OK)
                throw_sqlite(m_impl->db, SQLITE_ERROR, "cannot reset the upsert statement");
            sqlite3_clear_bindings(upsert.get());
        }
    });
}

std::string Store::nsci_document(std::string const& sha256)
{
    Statement statement(m_impl->db, "SELECT bytes FROM entry_index_documents WHERE sha256 = ?1");
    statement.bind(1, sha256);
    if (!statement.step()) return {};
    return statement.column_blob(0);
}

void Store::cache_nsci_document(std::string const& sha256, std::string_view bytes)
{
    Statement statement(m_impl->db,
                        "INSERT INTO entry_index_documents(sha256, bytes) VALUES(?1, ?2) "
                        "ON CONFLICT(sha256) DO UPDATE SET bytes = excluded.bytes");
    statement.bind(1, sha256);
    statement.bind_blob(2, bytes);
    statement.execute();
}

// ---------------------------------------------------------------------------
// direct files
// ---------------------------------------------------------------------------

std::optional<Store::DirectFileState> Store::direct_file_state(std::string const& sha256)
{
    Statement statement(m_impl->db,
                        "SELECT sha256, size, local_path, last_used_at FROM direct_files_state "
                        "WHERE sha256 = ?1");
    statement.bind(1, sha256);
    if (!statement.step()) return std::nullopt;

    DirectFileState state;
    state.sha256 = statement.column_text(0);
    state.size = statement.column_int(1);
    state.local_path = statement.column_text(2);
    state.last_used_at = statement.column_int(3);
    return state;
}

void Store::set_direct_file_state(DirectFileState const& state)
{
    Statement statement(m_impl->db,
                        "INSERT INTO direct_files_state(sha256, size, local_path, last_used_at) "
                        "VALUES(?1, ?2, ?3, ?4) "
                        "ON CONFLICT(sha256) DO UPDATE SET "
                        "  size         = excluded.size, "
                        "  local_path   = excluded.local_path, "
                        "  last_used_at = excluded.last_used_at");
    statement.bind(1, state.sha256);
    statement.bind(2, static_cast<long long>(state.size));
    statement.bind(3, state.local_path);
    statement.bind(4, static_cast<long long>(state.last_used_at));
    statement.execute();
}

std::vector<std::string> Store::prune_direct_files(std::set<std::string> const& keep)
{
    // Only the bookkeeping goes: the payload is the launcher's own file, in the
    // launcher's own directory, and deleting it is never this SDK's call.
    std::vector<std::string> removed;
    m_impl->transaction([&] {
        std::vector<std::string> stale;
        {
            Statement statement(m_impl->db, "SELECT sha256 FROM direct_files_state");
            while (statement.step()) {
                std::string const sha = statement.column_text(0);
                if (keep.find(sha) == keep.end()) stale.push_back(sha);
            }
        }
        if (stale.empty()) return;
        {
            Statement statement(m_impl->db, "DELETE FROM direct_files_state WHERE sha256 = ?1");
            for (std::string const& sha : stale) {
                statement.bind(1, sha);
                statement.execute();
                if (sqlite3_reset(statement.get()) != SQLITE_OK)
                    throw_sqlite(m_impl->db, SQLITE_ERROR, "cannot reset the delete statement");
                sqlite3_clear_bindings(statement.get());
            }
        }
        removed = stale;
    });
    return removed;
}

} // namespace detail
} // namespace nodestone
