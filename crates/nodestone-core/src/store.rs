//! Durable client state: the SQLite schema backing the persistent cache.
//!
//! The client keeps its state under `<cache_dir>/.nodestone`: the SQLite
//! database is `<cache_dir>/.nodestone/cache/nsci.db` and cached torrents
//! live in `<cache_dir>/.nodestone/torrents`. When `Store::open` is called
//! with a state root, the database is `<root>/cache/nsci.db` and cached
//! torrents live in `<root>/torrents`. The layout and table names are stable
//! across runs of the same generation.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OptionalExtension, Transaction};

use crate::error::{Error, ErrorCode, ErrorPhase, Result};
use crate::protocol::manifest::Manifest;

fn storage_error(context: &str, error: impl std::fmt::Display) -> Error {
    Error::new(ErrorCode::StorageFailure, format!("{context}: {error}")).with_phase(ErrorPhase::Io)
}

fn now_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

fn io_error(context: &str, error: std::io::Error) -> Error {
    storage_error(context, error)
}

/// Upgrades the pre-source `nsci_cache` table in place. The old table keyed
/// mappings only by NSFID and could not distinguish the manifest entry index
/// from torrent expansion rows. The new table keeps one row per
/// `(nsfid, torrenthash)` pair plus a `source` column, and resets expansion
/// markers so every cached torrent can rebuild its rows once.
fn migrate_nsci_cache(conn: &mut Connection) -> Result<()> {
    let mut has_source = false;
    let mut nsfid_pk = 0;
    let mut torrenthash_pk = 0;
    {
        let mut statement = conn
            .prepare("PRAGMA table_info(nsci_cache)")
            .map_err(|error| storage_error("cannot inspect the nsci cache schema", error))?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(1)?, row.get::<_, i64>(5)?))
            })
            .map_err(|error| storage_error("cannot inspect the nsci cache schema", error))?;
        for row in rows {
            let (name, pk) =
                row.map_err(|error| storage_error("cannot inspect the nsci cache schema", error))?;
            match name.as_str() {
                "source" => has_source = true,
                "nsfid" => nsfid_pk = pk,
                "torrenthash" => torrenthash_pk = pk,
                _ => {}
            }
        }
    }
    if has_source && nsfid_pk == 1 && torrenthash_pk == 2 {
        return Ok(());
    }

    let source_expr = if has_source { "source" } else { "'manifest'" };
    let tx = conn
        .transaction()
        .map_err(|error| storage_error("cannot start the nsci cache migration", error))?;
    tx.execute_batch(
        "ALTER TABLE nsci_cache RENAME TO nsci_cache_legacy;
         CREATE TABLE nsci_cache (
             nsfid       TEXT NOT NULL,
             torrenthash TEXT NOT NULL,
             rel_path    TEXT,
             orig_url    TEXT,
             source      TEXT NOT NULL DEFAULT 'manifest'
                         CHECK(source IN ('manifest', 'expansion')),
             PRIMARY KEY (nsfid, torrenthash)
         );",
    )
    .map_err(|error| storage_error("cannot rebuild the nsci cache table", error))?;
    let copy = format!(
        "INSERT INTO nsci_cache(nsfid, torrenthash, rel_path, orig_url, source) \
         SELECT nsfid, torrenthash, rel_path, orig_url, {source_expr} FROM nsci_cache_legacy"
    );
    tx.execute_batch(&copy)
        .map_err(|error| storage_error("cannot copy cached nsci rows", error))?;
    tx.execute_batch(
        "DROP TABLE nsci_cache_legacy;
         CREATE INDEX IF NOT EXISTS idx_nsci_torrenthash ON nsci_cache(torrenthash);
         UPDATE torrents_state SET is_expanded = 0;",
    )
    .map_err(|error| storage_error("cannot finish the nsci cache migration", error))?;
    tx.commit()
        .map_err(|error| storage_error("cannot commit the nsci cache migration", error))?;
    Ok(())
}

/// One NSFID mapping row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NsciRow {
    pub nsfid: String,
    pub torrenthash: String,
    pub rel_path: Option<String>,
    pub orig_url: Option<String>,
}

/// A verified direct file remembered on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectFileState {
    pub sha256: String,
    pub size: i64,
    pub local_path: String,
    pub last_used_at: i64,
}

/// SQLite-backed cache store.
pub struct Store {
    conn: Mutex<Connection>,
    root: PathBuf,
}

/// Name of the directory the client creates under `cache_dir` for its state.
pub const STATE_DIR_NAME: &str = ".nodestone";

/// Makes the manifest-sourced NSFID rows match `kv`. Rows produced by torrent
/// expansion are deliberately untouched: only `apply_manifest`'s torrent sweep
/// may remove them when a torrent is revoked.
fn sync_manifest_nsci_tx(tx: &Transaction<'_>, kv: &BTreeMap<String, String>) -> Result<()> {
    let mut stale = Vec::new();
    {
        let mut statement = tx
            .prepare("SELECT nsfid, torrenthash FROM nsci_cache WHERE source = 'manifest'")
            .map_err(|error| storage_error("cannot query manifest nsci state", error))?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|error| storage_error("cannot query manifest nsci state", error))?;
        for row in rows {
            let (nsfid, hash) =
                row.map_err(|error| storage_error("cannot read manifest nsci state", error))?;
            if kv.get(&nsfid).map(String::as_str) != Some(hash.as_str()) {
                stale.push((nsfid, hash));
            }
        }
    }
    for (nsfid, hash) in stale {
        tx.execute(
            "DELETE FROM nsci_cache \
             WHERE nsfid = ?1 AND torrenthash = ?2 AND source = 'manifest'",
            params![nsfid, hash],
        )
        .map_err(|error| storage_error("cannot delete stale manifest nsci rows", error))?;
    }
    {
        let mut statement = tx
            .prepare(
                "INSERT INTO nsci_cache(nsfid, torrenthash, rel_path, orig_url, source) \
                 VALUES(?1, ?2, NULL, NULL, 'manifest') \
                 ON CONFLICT(nsfid, torrenthash) DO NOTHING",
            )
            .map_err(|error| storage_error("cannot prepare the nsci upsert", error))?;
        for (nsfid, hash) in kv {
            statement
                .execute(params![nsfid, hash])
                .map_err(|error| storage_error("cannot update the nsci cache", error))?;
        }
    }
    Ok(())
}

impl Store {
    /// Opens (creating if needed) `<root>/cache/nsci.db`.
    pub fn open(root: impl AsRef<Path>) -> Result<Store> {
        let root = root.as_ref().to_path_buf();
        let cache_dir = root.join("cache");
        std::fs::create_dir_all(&cache_dir)
            .map_err(|error| io_error("cannot create the cache directory", error))?;
        std::fs::create_dir_all(root.join("torrents"))
            .map_err(|error| io_error("cannot create the torrent cache directory", error))?;

        let db_path = cache_dir.join("nsci.db");
        let mut conn = Connection::open(sqlite_path(&db_path)).map_err(|error| {
            storage_error(
                &format!("cannot open the cache database at {}", db_path.display()),
                error,
            )
        })?;

        // A concurrent reader (a second launcher instance, an antivirus scan)
        // must not turn into a hard failure, and WAL keeps readers off the
        // writer's back.
        conn.busy_timeout(Duration::from_secs(5))
            .map_err(|error| storage_error("cannot set the sqlite busy timeout", error))?;
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(|error| storage_error("cannot enable WAL", error))?;
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(|error| storage_error("cannot set synchronous mode", error))?;
        conn.pragma_update(None, "foreign_keys", "ON")
            .map_err(|error| storage_error("cannot enable foreign keys", error))?;
        conn.execute_batch(
            r#"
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
                nsfid       TEXT NOT NULL,
                torrenthash TEXT NOT NULL,
                rel_path    TEXT,
                orig_url    TEXT,
                source      TEXT NOT NULL DEFAULT 'manifest'
                            CHECK(source IN ('manifest', 'expansion')),
                PRIMARY KEY (nsfid, torrenthash)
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
            "#,
        )
        .map_err(|error| storage_error("cannot create the cache schema", error))?;
        migrate_nsci_cache(&mut conn)?;

        Ok(Store {
            conn: Mutex::new(conn),
            root,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn torrents_dir(&self) -> PathBuf {
        self.root.join("torrents")
    }

    pub fn torrent_path(&self, torrenthash: &str) -> PathBuf {
        self.torrents_dir().join(format!("{torrenthash}.torrent"))
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| Error::new(ErrorCode::StorageFailure, "cache database lock poisoned"))
    }

    fn transaction<T>(&self, body: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction()
            .map_err(|error| storage_error("cannot start a transaction", error))?;
        let value = body(&tx)?;
        tx.commit()
            .map_err(|error| storage_error("cannot commit a transaction", error))?;
        Ok(value)
    }

    // ------------------------------------------------------------------
    // meta_state
    // ------------------------------------------------------------------

    pub fn get_meta(&self, key: &str) -> Result<Option<String>> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT value FROM meta_state WHERE key = ?1",
            params![key],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| storage_error("cannot read cache metadata", error))
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.transaction(|tx| set_meta_tx(tx, key, value))
    }

    pub fn get_revision(&self) -> Result<i64> {
        match self.get_meta("revision")? {
            Some(value) => Ok(value.parse::<i64>().unwrap_or(-1)),
            None => Ok(-1),
        }
    }

    pub fn get_revision_fetched_at(&self) -> Result<i64> {
        match self.get_meta("revision_fetched_at")? {
            Some(value) => Ok(value.parse::<i64>().unwrap_or(0)),
            None => Ok(0),
        }
    }

    /// Payload bytes already uploaded on one UTC day number.
    pub fn uploaded_bytes(&self, utc_day: i64) -> Result<i64> {
        let key = format!("upload_used:{utc_day}");
        match self.get_meta(&key)? {
            Some(value) => Ok(value.parse::<i64>().unwrap_or(0).max(0)),
            None => Ok(0),
        }
    }

    /// Adds a measured upload delta to one UTC day, returning the new total.
    pub fn add_uploaded_bytes(&self, utc_day: i64, delta: u64) -> Result<i64> {
        let key = format!("upload_used:{utc_day}");
        if delta == 0 {
            return self.uploaded_bytes(utc_day);
        }
        self.transaction(|tx| {
            let current: Option<String> = tx
                .query_row(
                    "SELECT value FROM meta_state WHERE key = ?1",
                    params![key],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|error| storage_error("cannot read upload usage", error))?;
            let total = current
                .and_then(|value| value.parse::<i64>().ok())
                .unwrap_or(0)
                .max(0)
                .saturating_add(i64::try_from(delta).unwrap_or(i64::MAX));
            set_meta_tx(tx, &key, &total.to_string())?;
            Ok(total)
        })
    }

    // ------------------------------------------------------------------
    // torrents_state
    // ------------------------------------------------------------------

    pub fn is_expanded(&self, torrenthash: &str) -> Result<bool> {
        let conn = self.lock()?;
        let value: Option<i64> = conn
            .query_row(
                "SELECT is_expanded FROM torrents_state WHERE torrenthash = ?1",
                params![torrenthash],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| storage_error("cannot read torrent state", error))?;
        Ok(value.unwrap_or(0) != 0)
    }

    pub fn mark_expanded(&self, torrenthash: &str) -> Result<()> {
        self.transaction(|tx| mark_expanded_tx(tx, torrenthash))
    }

    pub fn unexpanded_torrents(&self) -> Result<Vec<String>> {
        let conn = self.lock()?;
        let mut statement = conn
            .prepare(
                "SELECT torrenthash FROM torrents_state WHERE is_expanded = 0 \
                 ORDER BY updated_at DESC",
            )
            .map_err(|error| storage_error("cannot query unexpanded torrents", error))?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|error| storage_error("cannot query unexpanded torrents", error))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|error| storage_error("cannot read torrent state", error))?);
        }
        Ok(out)
    }

    pub fn torrent_hashes(&self) -> Result<Vec<String>> {
        let conn = self.lock()?;
        let mut hashes = BTreeSet::new();
        {
            let mut statement = conn
                .prepare("SELECT torrenthash FROM torrents_state")
                .map_err(|error| storage_error("cannot query torrent state", error))?;
            let rows = statement
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|error| storage_error("cannot query torrent state", error))?;
            for row in rows {
                hashes.insert(
                    row.map_err(|error| storage_error("cannot read torrent state", error))?,
                );
            }
        }
        {
            let mut statement = conn
                .prepare("SELECT DISTINCT torrenthash FROM nsci_cache")
                .map_err(|error| storage_error("cannot query nsci state", error))?;
            let rows = statement
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|error| storage_error("cannot query nsci state", error))?;
            for row in rows {
                hashes.insert(row.map_err(|error| storage_error("cannot read nsci state", error))?);
            }
        }
        Ok(hashes.into_iter().collect())
    }

    // ------------------------------------------------------------------
    // nsci_cache
    // ------------------------------------------------------------------

    pub fn lookup(&self, nsfid: &str) -> Result<Option<NsciRow>> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT nsfid, torrenthash, rel_path, orig_url FROM nsci_cache \
             WHERE nsfid = ?1 \
             ORDER BY CASE source WHEN 'manifest' THEN 0 ELSE 1 END, torrenthash \
             LIMIT 1",
            params![nsfid],
            |row| {
                Ok(NsciRow {
                    nsfid: row.get(0)?,
                    torrenthash: row.get(1)?,
                    rel_path: row.get(2)?,
                    orig_url: row.get(3)?,
                })
            },
        )
        .optional()
        .map_err(|error| storage_error("cannot read the nsci cache", error))
    }

    /// Replaces the manifest-sourced NSFID map with the authoritative v0.12
    /// entry index. Torrent expansion rows (`source = 'expansion'`) are left
    /// alone; they are swept by [`Store::apply_manifest`] when their torrent is
    /// no longer published.
    pub fn replace_nsci(&self, kv: &BTreeMap<String, String>) -> Result<()> {
        self.transaction(|tx| sync_manifest_nsci_tx(tx, kv))
    }

    /// Records torrent metadata expansion (NSFID -> content path) and marks
    /// the torrent as expanded.
    pub fn record_expansion(&self, torrenthash: &str, rows: &[NsciRow]) -> Result<()> {
        self.transaction(|tx| {
            {
                let mut statement = tx
                    .prepare(
                        "INSERT INTO nsci_cache(nsfid, torrenthash, rel_path, orig_url, source) \
                         VALUES(?1, ?2, ?3, ?4, 'expansion') \
                         ON CONFLICT(nsfid, torrenthash) DO UPDATE SET \
                           rel_path = excluded.rel_path, \
                           orig_url = excluded.orig_url, \
                           source = 'expansion'",
                    )
                    .map_err(|error| storage_error("cannot prepare the nsci upsert", error))?;
                for row in rows {
                    let hash = if row.torrenthash.is_empty() {
                        torrenthash
                    } else {
                        row.torrenthash.as_str()
                    };
                    statement
                        .execute(params![
                            row.nsfid.as_str(),
                            hash,
                            row.rel_path.as_deref(),
                            row.orig_url.as_deref()
                        ])
                        .map_err(|error| storage_error("cannot record an nsci row", error))?;
                }
            }
            mark_expanded_tx(tx, torrenthash)
        })
    }

    // ------------------------------------------------------------------
    // entry_index_documents
    // ------------------------------------------------------------------

    pub fn nsci_document(&self, sha256: &str) -> Result<Option<Vec<u8>>> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT bytes FROM entry_index_documents WHERE sha256 = ?1",
            params![sha256],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| storage_error("cannot read the entry index cache", error))
    }

    pub fn cache_nsci_document(&self, sha256: &str, bytes: &[u8]) -> Result<()> {
        self.transaction(|tx| {
            tx.execute(
                "INSERT INTO entry_index_documents(sha256, bytes) VALUES(?1, ?2) \
                 ON CONFLICT(sha256) DO UPDATE SET bytes = excluded.bytes",
                params![sha256, bytes],
            )
            .map_err(|error| storage_error("cannot cache the entry index document", error))?;
            Ok(())
        })
    }

    // ------------------------------------------------------------------
    // direct_files_state
    // ------------------------------------------------------------------

    pub fn direct_file_state(&self, sha256: &str) -> Result<Option<DirectFileState>> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT sha256, size, local_path, last_used_at FROM direct_files_state \
             WHERE sha256 = ?1",
            params![sha256],
            |row| {
                Ok(DirectFileState {
                    sha256: row.get(0)?,
                    size: row.get(1)?,
                    local_path: row.get(2)?,
                    last_used_at: row.get(3)?,
                })
            },
        )
        .optional()
        .map_err(|error| storage_error("cannot read direct file state", error))
    }

    pub fn set_direct_file_state(&self, state: &DirectFileState) -> Result<()> {
        self.transaction(|tx| {
            tx.execute(
                "INSERT INTO direct_files_state(sha256, size, local_path, last_used_at) \
                 VALUES(?1, ?2, ?3, ?4) \
                 ON CONFLICT(sha256) DO UPDATE SET \
                   size = excluded.size, \
                   local_path = excluded.local_path, \
                   last_used_at = excluded.last_used_at",
                params![
                    state.sha256,
                    state.size,
                    state.local_path,
                    state.last_used_at
                ],
            )
            .map_err(|error| storage_error("cannot update direct file state", error))?;
            Ok(())
        })
    }

    /// Drops bookkeeping for direct files that are no longer published.
    ///
    /// Only the remembered state is removed; the downloaded payload itself
    /// belongs to the caller and is never touched here.
    pub fn prune_direct_files(&self, keep: &HashSet<String>) -> Result<Vec<String>> {
        self.transaction(|tx| {
            let mut stale = Vec::new();
            {
                let mut statement = tx
                    .prepare("SELECT sha256 FROM direct_files_state")
                    .map_err(|error| storage_error("cannot query direct file state", error))?;
                let rows = statement
                    .query_map([], |row| row.get::<_, String>(0))
                    .map_err(|error| storage_error("cannot query direct file state", error))?;
                for row in rows {
                    let sha =
                        row.map_err(|error| storage_error("cannot read direct file state", error))?;
                    if !keep.contains(&sha) {
                        stale.push(sha);
                    }
                }
            }
            if !stale.is_empty() {
                let mut statement = tx
                    .prepare("DELETE FROM direct_files_state WHERE sha256 = ?1")
                    .map_err(|error| storage_error("cannot prepare direct file cleanup", error))?;
                for sha in &stale {
                    statement
                        .execute(params![sha])
                        .map_err(|error| storage_error("cannot delete direct file state", error))?;
                }
            }
            Ok(stale)
        })
    }

    // ------------------------------------------------------------------
    // manifest application
    // ------------------------------------------------------------------

    /// Applies a freshly accepted manifest to the cache. Returns torrents
    /// whose state rows and NSFID mappings were swept because the manifest no
    /// longer publishes them.
    pub fn apply_manifest(&self, manifest: &Manifest) -> Result<Vec<String>> {
        self.transaction(|tx| {
            let previous = {
                let mut set = BTreeSet::new();
                {
                    let mut statement = tx
                        .prepare("SELECT torrenthash FROM torrents_state")
                        .map_err(|error| storage_error("cannot query torrent state", error))?;
                    let rows = statement
                        .query_map([], |row| row.get::<_, String>(0))
                        .map_err(|error| storage_error("cannot query torrent state", error))?;
                    for row in rows {
                        set.insert(
                            row.map_err(|error| storage_error("cannot read torrent state", error))?,
                        );
                    }
                }
                {
                    let mut statement =
                        tx.prepare("SELECT DISTINCT torrenthash FROM nsci_cache")
                            .map_err(|error| storage_error("cannot query nsci state", error))?;
                    let rows = statement
                        .query_map([], |row| row.get::<_, String>(0))
                        .map_err(|error| storage_error("cannot query nsci state", error))?;
                    for row in rows {
                        set.insert(
                            row.map_err(|error| storage_error("cannot read nsci state", error))?,
                        );
                    }
                }
                set
            };

            let mut dropped = Vec::new();
            for hash in previous {
                if manifest.torrents.contains_key(&hash)
                    || manifest.direct_files.contains_key(&hash)
                {
                    continue;
                }
                tx.execute(
                    "DELETE FROM nsci_cache WHERE torrenthash = ?1",
                    params![hash],
                )
                .map_err(|error| storage_error("cannot sweep the nsci cache", error))?;
                tx.execute(
                    "DELETE FROM torrents_state WHERE torrenthash = ?1",
                    params![hash],
                )
                .map_err(|error| storage_error("cannot sweep torrent state", error))?;
                dropped.push(hash);
            }

            {
                sync_manifest_nsci_tx(tx, &manifest.raw_kv)?;
            }

            {
                let mut statement = tx
                    .prepare(
                        "INSERT INTO torrents_state(torrenthash, is_expanded, updated_at) \
                         VALUES(?1, 0, ?2) \
                         ON CONFLICT(torrenthash) DO NOTHING",
                    )
                    .map_err(|error| storage_error("cannot prepare the torrent upsert", error))?;
                let now = now_seconds();
                for hash in manifest.torrents.keys() {
                    statement
                        .execute(params![hash, now])
                        .map_err(|error| storage_error("cannot update torrent state", error))?;
                }
            }

            set_meta_tx(tx, "revision", &manifest.revision.to_string())?;
            set_meta_tx(tx, "namespace", &manifest.namespace_id)?;
            set_meta_tx(tx, "source_url", &manifest.source_url)?;
            set_meta_tx(tx, "generate_date", &manifest.generate_date)?;
            Ok(dropped)
        })
    }

    /// Records the time of the last successful manifest refresh. Applying a
    /// cached manifest (`open`, `add_provider`, `prune`) must not touch this
    /// clock: the per-provider freshness is what drives the TTL.
    pub fn set_revision_fetched_at(&self, fetched_at: i64) -> Result<()> {
        self.set_meta("revision_fetched_at", &fetched_at.to_string())
    }
}

#[cfg(windows)]
fn sqlite_path(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|directory| directory.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let text = absolute.to_string_lossy().replace('/', "\\");
    if text.starts_with(r"\\?\") {
        PathBuf::from(text)
    } else if let Some(unc) = text.strip_prefix(r"\\") {
        PathBuf::from(format!(r"\\?\UNC\{unc}"))
    } else {
        PathBuf::from(format!(r"\\?\{}", text))
    }
}

#[cfg(not(windows))]
fn sqlite_path(path: &Path) -> PathBuf {
    path.to_path_buf()
}

fn set_meta_tx(tx: &Transaction<'_>, key: &str, value: &str) -> Result<()> {
    tx.execute(
        "INSERT INTO meta_state(key, value) VALUES(?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )
    .map_err(|error| storage_error("cannot update cache metadata", error))?;
    Ok(())
}

fn mark_expanded_tx(tx: &Transaction<'_>, torrenthash: &str) -> Result<()> {
    tx.execute(
        "INSERT INTO torrents_state(torrenthash, is_expanded, updated_at) \
         VALUES(?1, 1, ?2) \
         ON CONFLICT(torrenthash) DO UPDATE SET is_expanded = 1, \
         updated_at = excluded.updated_at",
        params![torrenthash, now_seconds()],
    )
    .map_err(|error| storage_error("cannot update torrent state", error))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::manifest::{Delivery, DeliveryKind, DirectFileEntry, TorrentEntry};
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    fn temp_root() -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "nodestone-store-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        // Process IDs are reused and a failed prior run can leave this exact
        // directory behind; every test wants an empty store.
        let _ = std::fs::remove_dir_all(&root);
        root
    }

    fn delivery() -> Delivery {
        Delivery {
            kind: DeliveryKind::Url,
            integrated_type: "torrent".into(),
            payload: Vec::new(),
            urls: vec!["http://example.invalid/t.torrent".into()],
            magnet: String::new(),
        }
    }

    #[test]
    fn opens_and_persists_metadata() {
        let root = temp_root();
        {
            let store = Store::open(&root).unwrap();
            assert_eq!(store.get_revision().unwrap(), -1);
            store.set_meta("revision", "7").unwrap();
            store.set_meta("namespace", "minecraft").unwrap();
            assert!(root.join("cache").join("nsci.db").exists());
            assert!(root.join("torrents").is_dir());
        }
        {
            let store = Store::open(&root).unwrap();
            assert_eq!(store.get_revision().unwrap(), 7);
            assert_eq!(
                store.get_meta("namespace").unwrap().as_deref(),
                Some("minecraft")
            );
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn applies_manifest_and_sweeps_removed_torrents() {
        let root = temp_root();
        let store = Store::open(&root).unwrap();

        let mut manifest = Manifest {
            revision: 1,
            namespace_id: "minecraft".into(),
            source_url: "https://example.invalid/latest.json".into(),
            generate_date: "2026-12-18".into(),
            ..Manifest::default()
        };
        manifest.torrents.insert(
            "a".repeat(64),
            TorrentEntry {
                torrenthash: "a".repeat(64),
                delivery: delivery(),
            },
        );
        manifest.direct_files.insert(
            "d".repeat(64),
            DirectFileEntry {
                sha256: "d".repeat(64),
                size: 3,
                delivery: delivery(),
            },
        );
        manifest.raw_kv.insert("hash-a".into(), "a".repeat(64));
        manifest.raw_kv.insert("hash-d".into(), "d".repeat(64));

        assert!(store.apply_manifest(&manifest).unwrap().is_empty());
        assert_eq!(store.get_revision().unwrap(), 1);
        assert!(!store.is_expanded(&"a".repeat(64)).unwrap());
        let row = store.lookup("hash-a").unwrap().unwrap();
        assert_eq!(row.torrenthash, "a".repeat(64));
        assert_eq!(store.unexpanded_torrents().unwrap(), vec!["a".repeat(64)]);

        store
            .record_expansion(
                &"a".repeat(64),
                &[NsciRow {
                    nsfid: "file-1".into(),
                    torrenthash: String::new(),
                    rel_path: Some("foo.bin".into()),
                    orig_url: None,
                }],
            )
            .unwrap();
        assert!(store.is_expanded(&"a".repeat(64)).unwrap());
        let row = store.lookup("file-1").unwrap().unwrap();
        assert_eq!(row.rel_path.as_deref(), Some("foo.bin"));

        store
            .replace_nsci(&BTreeMap::from([
                ("file-1".to_string(), "a".repeat(64)),
                ("file-2".to_string(), "a".repeat(64)),
            ]))
            .unwrap();
        assert!(store.lookup("hash-a").unwrap().is_none());
        assert_eq!(
            store.lookup("file-1").unwrap().unwrap().rel_path.as_deref(),
            Some("foo.bin")
        );

        manifest.revision = 2;
        manifest.torrents.clear();
        manifest.raw_kv.clear();
        let dropped = store.apply_manifest(&manifest).unwrap();
        assert_eq!(dropped, vec!["a".repeat(64)]);
        assert!(store.lookup("file-1").unwrap().is_none());
        assert_eq!(store.get_revision().unwrap(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rounds_trip_entry_documents_and_direct_file_state() {
        let root = temp_root();
        let store = Store::open(&root).unwrap();
        assert_eq!(store.nsci_document("abc").unwrap(), None);
        store.cache_nsci_document("abc", b"payload").unwrap();
        assert_eq!(
            store.nsci_document("abc").unwrap().as_deref(),
            Some(&b"payload"[..])
        );

        let state = DirectFileState {
            sha256: "e".repeat(64),
            size: 42,
            local_path: "C:/downloads/file.bin".into(),
            last_used_at: 123,
        };
        store.set_direct_file_state(&state).unwrap();
        assert_eq!(
            store.direct_file_state(&"e".repeat(64)).unwrap(),
            Some(state)
        );
        let kept = DirectFileState {
            sha256: "f".repeat(64),
            ..store.direct_file_state(&"e".repeat(64)).unwrap().unwrap()
        };
        store.set_direct_file_state(&kept).unwrap();
        let pruned = store
            .prune_direct_files(&HashSet::from(["f".repeat(64)]))
            .unwrap();
        assert_eq!(pruned, vec!["e".repeat(64)]);
        assert!(store.direct_file_state(&"e".repeat(64)).unwrap().is_none());
        assert!(store.direct_file_state(&"f".repeat(64)).unwrap().is_some());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn nsci_source_column_preserves_expansion_rows_and_drops_revoked_torrents() {
        let root = temp_root();
        let store = Store::open(&root).unwrap();
        let a = "a".repeat(64);
        let b = "b".repeat(64);
        let row = |nsfid: &str, rel: &str| NsciRow {
            nsfid: nsfid.into(),
            torrenthash: String::new(),
            rel_path: Some(rel.into()),
            orig_url: None,
        };
        store
            .record_expansion(&a, &[row("file-1", "foo.bin"), row("shared", "a.bin")])
            .unwrap();
        store
            .record_expansion(&b, &[row("shared", "b.bin")])
            .unwrap();
        assert!(store.is_expanded(&a).unwrap());
        assert!(store.is_expanded(&b).unwrap());

        store
            .replace_nsci(&BTreeMap::from([
                ("file-1".to_string(), a.clone()),
                ("file-2".to_string(), a.clone()),
                ("shared".to_string(), a.clone()),
            ]))
            .unwrap();
        assert!(store.is_expanded(&a).unwrap());
        assert_eq!(
            store.lookup("file-1").unwrap().unwrap().rel_path.as_deref(),
            Some("foo.bin")
        );
        assert_eq!(
            store.lookup("shared").unwrap().unwrap().rel_path.as_deref(),
            Some("a.bin")
        );

        let mut manifest = Manifest {
            revision: 1,
            namespace_id: "minecraft".into(),
            source_url: "https://example.invalid/latest.json".into(),
            generate_date: "2026-12-18".into(),
            ..Manifest::default()
        };
        manifest.torrents.insert(
            a.clone(),
            TorrentEntry {
                torrenthash: a.clone(),
                delivery: delivery(),
            },
        );
        manifest.raw_kv.insert("file-1".into(), a.clone());
        manifest.raw_kv.insert("file-2".into(), a.clone());
        manifest.raw_kv.insert("shared".into(), a.clone());
        manifest.raw_kv.insert("hash-a".into(), a.clone());
        let dropped = store.apply_manifest(&manifest).unwrap();
        assert_eq!(dropped, vec![b.clone()]);
        assert!(store.is_expanded(&a).unwrap());
        assert!(!store.is_expanded(&b).unwrap());
        assert_eq!(
            store.lookup("shared").unwrap().unwrap().rel_path.as_deref(),
            Some("a.bin")
        );
        {
            let conn = store.lock().unwrap();
            let count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM nsci_cache WHERE torrenthash = ?1",
                    params![b],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(count, 0, "revoked torrent rows must be swept");
        }

        manifest.revision = 2;
        manifest.torrents.clear();
        manifest.raw_kv.clear();
        let dropped = store.apply_manifest(&manifest).unwrap();
        assert_eq!(dropped, vec![a.clone()]);
        assert!(store.lookup("file-1").unwrap().is_none());
        assert!(!store.is_expanded(&a).unwrap());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn migrates_legacy_nsci_cache_and_resets_expansion() {
        let root = temp_root();
        let cache = root.join("cache");
        std::fs::create_dir_all(&cache).unwrap();
        {
            let conn = Connection::open(sqlite_path(&cache.join("nsci.db"))).unwrap();
            conn.execute_batch(
                "CREATE TABLE meta_state (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 CREATE TABLE torrents_state (
                     torrenthash TEXT PRIMARY KEY,
                     is_expanded INTEGER NOT NULL DEFAULT 0,
                     updated_at INTEGER NOT NULL
                 );
                 CREATE TABLE nsci_cache (
                     nsfid TEXT PRIMARY KEY,
                     torrenthash TEXT NOT NULL,
                     rel_path TEXT,
                     orig_url TEXT
                 );
                 CREATE INDEX idx_nsci_torrenthash ON nsci_cache(torrenthash);
                 INSERT INTO torrents_state(torrenthash, is_expanded, updated_at)
                     VALUES('aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 1, 1);
                 INSERT INTO nsci_cache(nsfid, torrenthash, rel_path, orig_url) VALUES
                     ('hash-a', 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', NULL, NULL),
                     ('file-1', 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 'foo.bin', 'https://example.invalid/foo');",
            )
            .unwrap();
        }
        let store = Store::open(&root).unwrap();
        let a = "a".repeat(64);
        assert_eq!(store.lookup("hash-a").unwrap().unwrap().torrenthash, a);
        let file = store.lookup("file-1").unwrap().unwrap();
        assert_eq!(file.rel_path.as_deref(), Some("foo.bin"));
        assert_eq!(
            file.orig_url.as_deref(),
            Some("https://example.invalid/foo")
        );
        assert!(
            !store.is_expanded(&a).unwrap(),
            "migration must force a one-time re-expansion"
        );
        {
            let conn = store.lock().unwrap();
            let count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM nsci_cache WHERE source = 'manifest'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(count, 2);
        }
        drop(store);
        let reopened = Store::open(&root).unwrap();
        assert_eq!(
            reopened
                .lookup("file-1")
                .unwrap()
                .unwrap()
                .rel_path
                .as_deref(),
            Some("foo.bin")
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
