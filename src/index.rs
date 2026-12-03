use crate::models::SessionMeta;
use crate::scanner::{extra_chat_files_for_session, sibling_files_for_session};
use crate::text::{normalize_tr, tokenize_normalized};
use rusqlite::{params, Connection};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::UNIX_EPOCH;

const INDEX_FILENAME: &str = ".umem_index.sqlite";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncStats {
    pub inserted: usize,
    pub updated: usize,
    pub deleted: usize,
    pub unchanged: usize,
}

#[derive(Debug, Clone)]
pub struct IndexedHit {
    pub rel_path: String,
    pub bm25_score: f64,
    pub matched_in_conversation: bool,
    pub matched_in_log: bool,
    pub is_fuzzy_fallback: bool,
}

#[derive(Debug, Clone)]
struct FileStamp {
    mtime_ms: i64,
    size_bytes: i64,
}

struct VaultIndexInner {
    conn: Connection,
    db_path: PathBuf,
}

static INDEX_CACHE: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<VaultIndexInner>>>>> =
    OnceLock::new();

pub struct VaultIndex {
    inner: Arc<Mutex<VaultIndexInner>>,
    db_path: PathBuf,
}

fn fnv1a_64(input: &str) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in input.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn temp_fallback_db_path(vault_root: &Path) -> PathBuf {
    let key = vault_root.to_string_lossy();
    let hash = fnv1a_64(&key);
    std::env::temp_dir().join(format!("umem_index_{hash:016x}.sqlite"))
}

fn init_schema(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA busy_timeout = 3000;
         CREATE TABLE IF NOT EXISTS files (
             rel_path TEXT PRIMARY KEY,
             mtime_ms INTEGER NOT NULL,
             size_bytes INTEGER NOT NULL,
             title TEXT NOT NULL DEFAULT '',
             project TEXT NOT NULL DEFAULT '',
             agent TEXT NOT NULL DEFAULT '',
             date TEXT NOT NULL DEFAULT '',
             session_id TEXT NOT NULL DEFAULT ''
         );
         CREATE VIRTUAL TABLE IF NOT EXISTS docs_fts USING fts5(
             rel_path UNINDEXED,
             title_norm,
             conversation_norm,
             log_norm,
             tokenize = 'unicode61'
         );",
    )
    .map_err(|e| format!("Failed to initialize SQLite FTS5 schema: {e}"))
}

fn open_connection_at(path: &Path) -> Result<Connection, String> {
    let conn = Connection::open(path)
        .map_err(|e| format!("Failed to open SQLite index at {}: {e}", path.display()))?;
    init_schema(&conn)?;
    Ok(conn)
}

/// Split markdown content into `(conversation_text, log_text)`.
///
/// Collapsible callout blocks starting with `> [!NOTE]-` (and their subsequent `>` lines)
/// are routed to `log_text`. User/agent messages, titles, and summary/decision headings
/// (`Özet`, `DECISIONS`, etc.) remain in `conversation_text`.
pub fn split_conversation_and_log(content: &str) -> (String, String) {
    let mut conversation = String::with_capacity(content.len());
    let mut logs = String::new();
    let mut in_note_log = false;

    for line in content.lines() {
        let trimmed = line.trim_start();
        if in_note_log {
            if let Some(after_quote) = trimmed.strip_prefix('>') {
                let cleaned = after_quote.strip_prefix(' ').unwrap_or(after_quote);
                logs.push_str(cleaned);
                logs.push('\n');
                continue;
            }
            in_note_log = false;
        }

        let is_note_callout = trimmed.starts_with("> [!");
        if is_note_callout {
            in_note_log = true;
            let rest = trimmed[2..].trim_start();
            if !rest.is_empty() {
                logs.push_str(rest);
                logs.push('\n');
            }
            continue;
        }

        conversation.push_str(line);
        conversation.push('\n');
    }

    (conversation, logs)
}

fn file_mtime_and_size(path: &Path) -> Option<(i64, i64)> {
    let meta = fs::metadata(path).ok()?;
    let size_bytes = meta.len() as i64;
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    Some((mtime_ms, size_bytes))
}

fn session_combined_stamp(main_path: &Path, is_note: bool) -> Option<(i64, i64)> {
    let (main_mtime, main_size) = file_mtime_and_size(main_path)?;
    if is_note {
        return Some((main_mtime, main_size));
    }

    let mut total_size = main_size;
    let mut sib_hash: u64 = 0;
    let mut has_siblings = false;

    for extra_path in extra_chat_files_for_session(main_path) {
        if let Some((m, s)) = file_mtime_and_size(&extra_path) {
            has_siblings = true;
            total_size += s;
            let name = extra_path.file_name().unwrap_or_default().to_string_lossy();
            sib_hash ^= fnv1a_64(&format!("extra:{name}:{m}:{s}"));
        }
    }

    for (sib_path, label) in sibling_files_for_session(main_path) {
        if let Some((m, s)) = file_mtime_and_size(&sib_path) {
            has_siblings = true;
            total_size += s;
            let name = sib_path.file_name().unwrap_or_default().to_string_lossy();
            sib_hash ^= fnv1a_64(&format!("sib:{label}:{name}:{m}:{s}"));
        }
    }

    let combined_mtime = if has_siblings {
        (main_mtime as u64 ^ sib_hash) as i64
    } else {
        main_mtime
    };
    Some((combined_mtime, total_size))
}

fn read_session_combined_content(main_path: &Path, is_note: bool) -> (String, String) {
    let raw = fs::read_to_string(main_path).unwrap_or_default();
    let (mut conv_raw, mut log_raw) = split_conversation_and_log(&raw);

    if is_note {
        return (conv_raw, log_raw);
    }

    for extra_path in extra_chat_files_for_session(main_path) {
        if let Ok(extra_raw) = fs::read_to_string(&extra_path) {
            let (ec, el) = split_conversation_and_log(&extra_raw);
            if !ec.is_empty() {
                conv_raw.push('\n');
                conv_raw.push_str(&ec);
            }
            if !el.is_empty() {
                log_raw.push('\n');
                log_raw.push_str(&el);
            }
        }
    }

    for (sib_path, label) in sibling_files_for_session(main_path) {
        if let Ok(sib_raw) = fs::read_to_string(&sib_path) {
            if label == "LOG" {
                if !sib_raw.is_empty() {
                    log_raw.push('\n');
                    log_raw.push_str(&sib_raw);
                }
            } else {
                let (sc, sl) = split_conversation_and_log(&sib_raw);
                if !sc.is_empty() {
                    conv_raw.push('\n');
                    conv_raw.push_str(&sc);
                }
                if !sl.is_empty() {
                    log_raw.push('\n');
                    log_raw.push_str(&sl);
                }
            }
        }
    }

    (conv_raw, log_raw)
}

fn strip_turkish_suffix(tok: &str) -> &str {
    const LONG_SUFFIXES: &[&str] = &[
        "larindaki", "lerindeki", "sindaki", "sindeki", "ndaki", "ndeki",
        "indeki", "indaki", "daki", "deki", "taki", "teki",
        "lari", "leri", "imiz", "iniz", "uldu", "ildi", "ulma", "ilme",
        "lar", "ler", "nin", "nun", "den", "dan", "ten", "tan",
    ];
    for suf in LONG_SUFFIXES {
        if let Some(stem) = tok.strip_suffix(suf) {
            if stem.len() >= 4 {
                return stem;
            }
        }
    }
    const SHORT_SUFFIXES: &[&str] = &["si", "su", "da", "de", "ta", "te", "ki", "ma", "me"];
    for suf in SHORT_SUFFIXES {
        if let Some(stem) = tok.strip_suffix(suf) {
            if stem.len() >= 5 {
                return stem;
            }
        }
    }
    tok
}

fn fts_prefix_token(tok: &str) -> String {
    let mut stem = tok;
    for _ in 0..2 {
        let next = strip_turkish_suffix(stem);
        if next.len() == stem.len() {
            break;
        }
        stem = next;
    }
    if stem.len() < tok.len() {
        return format!("{stem}*");
    }
    let char_len = tok.chars().count();
    let fallback: String = if char_len >= 9 {
        tok.chars().take(char_len - 3).collect()
    } else if char_len >= 7 {
        tok.chars().take(char_len - 2).collect()
    } else {
        tok.to_string()
    };
    format!("{fallback}*")
}

fn build_fts_query(raw_query: &str, prefix_mode: bool) -> Option<String> {
    let groups: Vec<&str> = raw_query
        .split('|')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if groups.is_empty() {
        return None;
    }

    let mut fts_groups = Vec::new();
    for group in groups {
        let mut parts = Vec::new();
        let mut rest = group;

        while let Some(start) = rest.find('"') {
            let before = &rest[..start];
            for tok in tokenize_normalized(&normalize_tr(before)) {
                if prefix_mode && tok.chars().count() >= 3 {
                    parts.push(fts_prefix_token(&tok));
                } else {
                    parts.push(tok);
                }
            }
            let after_start = &rest[start + 1..];
            if let Some(end) = after_start.find('"') {
                let phrase_toks = tokenize_normalized(&normalize_tr(&after_start[..end]));
                if !phrase_toks.is_empty() {
                    parts.push(format!("\"{}\"", phrase_toks.join(" ")));
                }
                rest = &after_start[end + 1..];
            } else {
                for tok in tokenize_normalized(&normalize_tr(after_start)) {
                    if prefix_mode && tok.chars().count() >= 3 {
                        parts.push(fts_prefix_token(&tok));
                    } else {
                        parts.push(tok);
                    }
                }
                rest = "";
                break;
            }
        }

        if !rest.is_empty() {
            for tok in tokenize_normalized(&normalize_tr(rest)) {
                if prefix_mode && tok.chars().count() >= 3 {
                    parts.push(fts_prefix_token(&tok));
                } else {
                    parts.push(tok);
                }
            }
        }

        if !parts.is_empty() {
            fts_groups.push(parts.join(" "));
        }
    }

    if fts_groups.is_empty() {
        None
    } else if fts_groups.len() == 1 {
        Some(fts_groups.into_iter().next().unwrap())
    } else {
        Some(
            fts_groups
                .into_iter()
                .map(|g| format!("({g})"))
                .collect::<Vec<_>>()
                .join(" OR "),
        )
    }
}

fn common_prefix_len(a: &str, b: &str) -> usize {
    a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count()
}

fn edit_distance_at_most_one(a: &str, b: &str) -> bool {
    if a.is_ascii() && b.is_ascii() {
        let ab = a.as_bytes();
        let bb = b.as_bytes();
        let len_diff = ab.len().abs_diff(bb.len());
        if len_diff > 1 {
            return false;
        }
        if ab.len() == bb.len() {
            return ab.iter().zip(bb.iter()).filter(|(x, y)| x != y).count() <= 1;
        }
        let (shorter, longer) = if ab.len() < bb.len() { (ab, bb) } else { (bb, ab) };
        let mut i = 0;
        let mut j = 0;
        let mut skipped = false;
        while i < shorter.len() && j < longer.len() {
            if shorter[i] == longer[j] {
                i += 1;
                j += 1;
            } else if !skipped {
                skipped = true;
                j += 1;
            } else {
                return false;
            }
        }
        return true;
    }
    let ac: Vec<char> = a.chars().collect();
    let bc: Vec<char> = b.chars().collect();
    let len_diff = ac.len().abs_diff(bc.len());
    if len_diff > 1 {
        return false;
    }
    if ac.len() == bc.len() {
        return ac.iter().zip(bc.iter()).filter(|(x, y)| x != y).count() <= 1;
    }
    let (shorter, longer) = if ac.len() < bc.len() {
        (&ac, &bc)
    } else {
        (&bc, &ac)
    };
    let mut i = 0;
    let mut j = 0;
    let mut skipped = false;
    while i < shorter.len() && j < longer.len() {
        if shorter[i] == longer[j] {
            i += 1;
            j += 1;
        } else if !skipped {
            skipped = true;
            j += 1;
        } else {
            return false;
        }
    }
    true
}

fn fuzzy_term_matches(term: &str, haystack: &str) -> bool {
    if haystack.contains(term) {
        return true;
    }
    let t_len = term.chars().count();
    if t_len < 3 {
        return false;
    }
    for tok in haystack.split(|c: char| !c.is_alphanumeric()).filter(|s| !s.is_empty()) {
        if tok.starts_with(term) || (tok.chars().count() >= 4 && term.starts_with(tok)) {
            return true;
        }
        if t_len >= 5 && common_prefix_len(term, tok) >= 5 {
            return true;
        }
        if t_len >= 4 && tok.chars().count() >= 4 && edit_distance_at_most_one(term, tok) {
            return true;
        }
    }
    false
}

impl VaultIndex {
    /// Open or create the SQLite FTS5 index at `vault_root/.umem_index.sqlite`,
    /// falling back to `std::env::temp_dir()` if `vault_root` is read-only.
    /// Reuses a cached open connection per `vault_root` across calls.
    pub fn open(vault_root: &Path) -> Result<Self, String> {
        let cache_key = fs::canonicalize(vault_root).unwrap_or_else(|_| vault_root.to_path_buf());
        let cache = INDEX_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        let mut guard = cache
            .lock()
            .map_err(|_| "VaultIndex cache mutex poisoned".to_string())?;

        if let Some(existing) = guard.get(&cache_key) {
            let db_path = {
                let inner = existing
                    .lock()
                    .map_err(|_| "VaultIndex inner mutex poisoned".to_string())?;
                inner.db_path.clone()
            };
            if db_path.exists() {
                return Ok(Self {
                    inner: Arc::clone(existing),
                    db_path,
                });
            }
            guard.remove(&cache_key);
        }

        let primary = vault_root.join(INDEX_FILENAME);
        let (conn, db_path) = match open_connection_at(&primary) {
            Ok(conn) => (conn, primary),
            Err(_) => {
                let fallback = temp_fallback_db_path(vault_root);
                let conn = open_connection_at(&fallback)?;
                (conn, fallback)
            }
        };

        let inner = Arc::new(Mutex::new(VaultIndexInner {
            conn,
            db_path: db_path.clone(),
        }));
        guard.insert(cache_key, Arc::clone(&inner));
        Ok(Self { inner, db_path })
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// Incrementally synchronize the index with the provided list of sessions.
    /// Only changed/new sessions (including multi-file siblings) are re-read and re-indexed;
    /// indexed rows are pruned only when their underlying file no longer exists on disk.
    pub fn sync_sessions(
        &mut self,
        vault_root: &Path,
        sessions: &[SessionMeta],
    ) -> Result<SyncStats, String> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "VaultIndex inner mutex poisoned".to_string())?;

        let mut existing: HashMap<String, FileStamp> = HashMap::new();
        {
            let mut stmt = inner
                .conn
                .prepare("SELECT rel_path, mtime_ms, size_bytes FROM files")
                .map_err(|e| format!("Failed to query files table: {e}"))?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        FileStamp {
                            mtime_ms: row.get(1)?,
                            size_bytes: row.get(2)?,
                        },
                    ))
                })
                .map_err(|e| format!("Failed to read files rows: {e}"))?;
            for row in rows {
                let (path, stamp) = row.map_err(|e| format!("Row read error: {e}"))?;
                existing.insert(path, stamp);
            }
        }

        let mut seen_paths = HashSet::with_capacity(sessions.len());
        let mut to_upsert: Vec<(&SessionMeta, i64, i64)> = Vec::new();
        let mut stats = SyncStats::default();

        for meta in sessions {
            if !seen_paths.insert(meta.path.clone()) {
                continue;
            }
            let full_path = vault_root.join(meta.path.replace('/', std::path::MAIN_SEPARATOR_STR));
            let is_note = meta.agent == "Notes";
            let Some((mtime_ms, size_bytes)) = session_combined_stamp(&full_path, is_note) else {
                continue;
            };
            if let Some(prev) = existing.get(&meta.path) {
                if prev.mtime_ms == mtime_ms && prev.size_bytes == size_bytes {
                    stats.unchanged += 1;
                    continue;
                }
                stats.updated += 1;
            } else {
                stats.inserted += 1;
            }
            to_upsert.push((meta, mtime_ms, size_bytes));
        }

        // Only prune rows whose underlying file no longer exists on disk,
        // so scoped searches (folder) never wipe other sessions.
        // Skip `is_file()` syscall for paths already seen in this scan.
        let to_delete: Vec<String> = existing
            .keys()
            .filter(|p| {
                if seen_paths.contains(*p) {
                    return false;
                }
                let full_path = vault_root.join(p.replace('/', std::path::MAIN_SEPARATOR_STR));
                !full_path.is_file()
            })
            .cloned()
            .collect();
        stats.deleted = to_delete.len();

        if to_upsert.is_empty() && to_delete.is_empty() {
            return Ok(stats);
        }

        let tx = inner
            .conn
            .transaction()
            .map_err(|e| format!("Failed to start SQLite transaction: {e}"))?;

        for del_path in &to_delete {
            tx.execute("DELETE FROM docs_fts WHERE rel_path = ?1", params![del_path])
                .map_err(|e| format!("Failed to delete from docs_fts: {e}"))?;
            tx.execute("DELETE FROM files WHERE rel_path = ?1", params![del_path])
                .map_err(|e| format!("Failed to delete from files: {e}"))?;
        }

        for (meta, mtime_ms, size_bytes) in to_upsert {
            let full_path = vault_root.join(meta.path.replace('/', std::path::MAIN_SEPARATOR_STR));
            let is_note = meta.agent == "Notes";
            let (conv_raw, log_raw) = read_session_combined_content(&full_path, is_note);
            let title_norm = normalize_tr(&meta.title);
            let conv_norm = normalize_tr(&conv_raw);
            let log_norm = normalize_tr(&log_raw);

            tx.execute("DELETE FROM docs_fts WHERE rel_path = ?1", params![&meta.path])
                .map_err(|e| format!("Failed to clear old docs_fts row: {e}"))?;
            tx.execute(
                "INSERT INTO docs_fts (rel_path, title_norm, conversation_norm, log_norm)
                 VALUES (?1, ?2, ?3, ?4)",
                params![&meta.path, &title_norm, &conv_norm, &log_norm],
            )
            .map_err(|e| format!("Failed to insert into docs_fts: {e}"))?;

            tx.execute(
                "INSERT INTO files (rel_path, mtime_ms, size_bytes, title, project, agent, date, session_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(rel_path) DO UPDATE SET
                     mtime_ms = excluded.mtime_ms,
                     size_bytes = excluded.size_bytes,
                     title = excluded.title,
                     project = excluded.project,
                     agent = excluded.agent,
                     date = excluded.date,
                     session_id = excluded.session_id",
                params![
                    &meta.path,
                    mtime_ms,
                    size_bytes,
                    &meta.title,
                    &meta.project,
                    &meta.agent,
                    &meta.date,
                    &meta.session_id
                ],
            )
            .map_err(|e| format!("Failed to upsert into files: {e}"))?;
        }

        tx.commit()
            .map_err(|e| format!("Failed to commit SQLite transaction: {e}"))?;

        Ok(stats)
    }

    /// Search the FTS5 index with BM25 ranking (title=5.0, conversation=3.0, log=0.5).
    /// Falls back to prefix FTS5 (`term*`) and lightweight fuzzy matching if FTS5 returns 0 hits.
    pub fn search(
        &self,
        raw_query: &str,
        exclude_logs: bool,
        limit: usize,
    ) -> Result<Vec<IndexedHit>, String> {
        self.search_impl(raw_query, exclude_logs, limit, true)
    }

    /// Fast FTS5-only search (exact + prefix merge up to `limit`, never full-table fuzzy scan).
    pub fn search_fts_only(
        &self,
        raw_query: &str,
        exclude_logs: bool,
        limit: usize,
    ) -> Result<Vec<IndexedHit>, String> {
        self.search_impl(raw_query, exclude_logs, limit, false)
    }

    fn search_impl(
        &self,
        raw_query: &str,
        exclude_logs: bool,
        limit: usize,
        allow_fuzzy: bool,
    ) -> Result<Vec<IndexedHit>, String> {
        let cap = if limit == 0 { 10 } else { limit.min(10_000) };
        let inner = self
            .inner
            .lock()
            .map_err(|_| "VaultIndex inner mutex poisoned".to_string())?;

        let mut merged: Vec<IndexedHit> = Vec::new();
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();

        if let Some(exact_fts) = build_fts_query(raw_query, false) {
            for hit in Self::run_fts_query(&inner.conn, &exact_fts, exclude_logs, cap, false)? {
                if seen.insert(hit.rel_path.clone()) {
                    merged.push(hit);
                }
            }
        }

        if merged.len() < cap {
            if let Some(prefix_fts) = build_fts_query(raw_query, true) {
                for hit in Self::run_fts_query(&inner.conn, &prefix_fts, exclude_logs, cap, true)? {
                    if seen.insert(hit.rel_path.clone()) {
                        merged.push(hit);
                        if merged.len() >= cap {
                            break;
                        }
                    }
                }
            }
        }

        if !merged.is_empty() || !allow_fuzzy {
            return Ok(merged);
        }

        Self::run_fuzzy_fallback(&inner.conn, raw_query, exclude_logs, cap)
    }

    fn run_fts_query(
        conn: &Connection,
        fts_expr: &str,
        exclude_logs: bool,
        cap: usize,
        is_fuzzy_fallback: bool,
    ) -> Result<Vec<IndexedHit>, String> {
        let match_expr = if exclude_logs {
            format!("{{title_norm conversation_norm}} : ({fts_expr})")
        } else {
            fts_expr.to_string()
        };

        let sql = "SELECT rel_path, -bm25(docs_fts, 0.0, 5.0, 3.0, 0.5) AS score
                   FROM docs_fts
                   WHERE docs_fts MATCH ?1
                   ORDER BY score DESC
                   LIMIT ?2";

        let mut stmt = conn
            .prepare(sql)
            .map_err(|e| format!("FTS5 prepare error: {e}"))?;

        let rows = stmt
            .query_map(params![match_expr, cap as i64], |row| {
                Ok(IndexedHit {
                    rel_path: row.get(0)?,
                    bm25_score: row.get(1)?,
                    matched_in_conversation: true,
                    matched_in_log: !exclude_logs,
                    is_fuzzy_fallback,
                })
            })
            .map_err(|e| format!("FTS5 query error: {e}"))?;

        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| format!("FTS5 row error: {e}"))?);
        }
        Ok(out)
    }

    fn run_fuzzy_fallback(
        conn: &Connection,
        raw_query: &str,
        exclude_logs: bool,
        cap: usize,
    ) -> Result<Vec<IndexedHit>, String> {
        let groups: Vec<Vec<String>> = raw_query
            .split('|')
            .map(|g| tokenize_normalized(&normalize_tr(g)))
            .filter(|v| !v.is_empty())
            .collect();
        if groups.is_empty() {
            return Ok(Vec::new());
        }

        let mut stmt = conn
            .prepare("SELECT rel_path, title_norm, conversation_norm, log_norm FROM docs_fts")
            .map_err(|e| format!("Fuzzy fallback prepare error: {e}"))?;

        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })
            .map_err(|e| format!("Fuzzy fallback query error: {e}"))?;

        let mut hits = Vec::new();
        for row in rows {
            let (rel_path, title_norm, conv_norm, log_norm) =
                row.map_err(|e| format!("Fuzzy fallback row error: {e}"))?;

            let mut best_score = 0.0f64;
            let mut matched_conv = false;
            let mut matched_log = false;

            for terms in &groups {
                let mut conv_hits = 0usize;
                let mut log_hits = 0usize;
                let mut all_matched = true;

                for term in terms {
                    let in_title = fuzzy_term_matches(term, &title_norm);
                    let in_conv = in_title || fuzzy_term_matches(term, &conv_norm);
                    let in_log = !exclude_logs && fuzzy_term_matches(term, &log_norm);

                    if in_conv {
                        conv_hits += if in_title { 2 } else { 1 };
                    }
                    if in_log {
                        log_hits += 1;
                    }
                    if !in_conv && !in_log {
                        all_matched = false;
                        break;
                    }
                }

                if all_matched {
                    let group_score = (conv_hits as f64) * 3.0 + (log_hits as f64) * 0.5;
                    if group_score > best_score {
                        best_score = group_score;
                        matched_conv = conv_hits > 0;
                        matched_log = log_hits > 0;
                    }
                }
            }

            if best_score > 0.0 {
                hits.push(IndexedHit {
                    rel_path,
                    bm25_score: best_score,
                    matched_in_conversation: matched_conv,
                    matched_in_log: matched_log,
                    is_fuzzy_fallback: true,
                });
            }
        }

        hits.sort_by(|a, b| {
            b.bm25_score
                .partial_cmp(&a.bm25_score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        hits.truncate(cap);
        Ok(hits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_split_conversation_and_log() {
        let md = "\
# Session Title
## KULLANICI
Merhaba, auth bug var.

> [!NOTE]- Tool: run_command
> cargo test failed with error
> exit code 1

## ANTIGRAVITY
### Özet
Auth token yenileme duzeltildi.
";
        let (conv, log) = split_conversation_and_log(md);
        assert!(conv.contains("Merhaba, auth bug var."));
        assert!(conv.contains("Auth token yenileme duzeltildi."));
        assert!(!conv.contains("exit code 1"));
        assert!(log.contains("cargo test failed with error"));
        assert!(log.contains("exit code 1"));
        assert!(!log.contains("Merhaba, auth bug var."));
    }
}
