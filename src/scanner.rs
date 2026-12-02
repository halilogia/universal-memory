use crate::models::SessionMeta;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;
use walkdir::WalkDir;

const DEFAULT_VAULT_REL: &str = r"Desktop\GitHub\SecondBrain\obsidian";

#[derive(Debug, Deserialize)]
struct RawSessionJson {
    #[serde(default)]
    project: String,
    #[serde(default)]
    folder: String,
    #[serde(default)]
    date: String,
    #[serde(default)]
    time: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    agent: String,
    #[serde(default)]
    msg_count: usize,
    #[serde(default)]
    rel_path: String,
    #[serde(default)]
    chat_file: String,
}

#[derive(Debug, Default)]
pub(crate) struct VaultCacheEntry {
    pub(crate) index_stamp: Option<(u128, u64)>,
    pub(crate) indexed_sessions: Option<Vec<SessionMeta>>,
}

static GLOBAL_CACHE: OnceLock<Mutex<HashMap<PathBuf, VaultCacheEntry>>> = OnceLock::new();

pub(crate) fn cache_store() -> &'static Mutex<HashMap<PathBuf, VaultCacheEntry>> {
    GLOBAL_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn file_stamp(path: &Path) -> Option<(u128, u64)> {
    let meta = fs::metadata(path).ok()?;
    let len = meta.len();
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Some((mtime_nanos, len))
}

pub fn resolve_vault_root() -> PathBuf {
    if let Ok(val) = std::env::var("UNIVERSAL_MEMORY_VAULT") {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Ok(home) = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")) {
        return PathBuf::from(home).join(DEFAULT_VAULT_REL);
    }
    PathBuf::from(DEFAULT_VAULT_REL)
}

fn extract_session_id(folder_or_name: &str) -> String {
    if let Some(start) = folder_or_name.rfind('[') {
        if let Some(end) = folder_or_name[start + 1..].find(']') {
            let id = &folder_or_name[start + 1..start + 1 + end];
            if !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
                return id.to_string();
            }
        }
    }
    String::new()
}

fn normalize_rel_path(rel_path: &str, chat_file: &str) -> String {
    let clean_rel = rel_path.trim().replace('\\', "/");
    let clean_chat = chat_file.trim().replace('\\', "/");
    if clean_rel.ends_with(".md") || clean_chat.is_empty() {
        clean_rel
    } else {
        format!("{}/{}", clean_rel.trim_end_matches('/'), clean_chat.trim_start_matches('/'))
    }
}

pub fn load_sessions_from_index(vault_root: &Path) -> Option<Vec<SessionMeta>> {
    let index_path = vault_root
        .join(".obsidian")
        .join("plugins")
        .join("ai-cockpit")
        .join("sessions.json");
    let stamp = file_stamp(&index_path)?;

    {
        let guard = cache_store().lock().ok()?;
        if let Some(entry) = guard.get(vault_root) {
            if entry.index_stamp == Some(stamp) {
                if let Some(ref cached) = entry.indexed_sessions {
                    return Some(cached.clone());
                }
            }
        }
    }

    let raw = fs::read_to_string(&index_path).ok()?;
    let entries: Vec<RawSessionJson> = serde_json::from_str(&raw).ok()?;
    let sessions: Vec<SessionMeta> = entries
        .into_iter()
        .filter_map(|e| {
            let path = normalize_rel_path(&e.rel_path, &e.chat_file);
            if path.is_empty() {
                return None;
            }
            let session_id = extract_session_id(&e.folder);
            Some(SessionMeta {
                title: if e.title.is_empty() { e.folder.clone() } else { e.title },
                project: e.project,
                agent: e.agent,
                date: e.date,
                time: e.time,
                session_id,
                path,
                msg_count: e.msg_count,
            })
        })
        .collect();

    if let Ok(mut guard) = cache_store().lock() {
        let entry = guard.entry(vault_root.to_path_buf()).or_default();
        entry.index_stamp = Some(stamp);
        entry.indexed_sessions = Some(sessions.clone());
    }

    Some(sessions)
}

fn infer_agent_from_name(name: &str) -> String {
    let lower = name.to_lowercase();
    if lower.contains("claude") {
        "Claude Code".to_string()
    } else if lower.contains("codex") {
        "Codex".to_string()
    } else if lower.contains("opencode") {
        "OpenCode".to_string()
    } else if lower.contains("antigravity") {
        "Antigravity".to_string()
    } else {
        "Unknown".to_string()
    }
}

pub(crate) fn extract_date_from_str(s: &str) -> String {
    let bytes = s.as_bytes();
    if bytes.len() >= 10 {
        for i in 0..=bytes.len() - 10 {
            let slice = &bytes[i..i + 10];
            if slice[0..4].iter().all(|b| b.is_ascii_digit())
                && slice[4] == b'-'
                && slice[5..7].iter().all(|b| b.is_ascii_digit())
                && slice[7] == b'-'
                && slice[8..10].iter().all(|b| b.is_ascii_digit())
            {
                return String::from_utf8_lossy(slice).to_string();
            }
        }
    }
    String::new()
}

fn extract_date_or_compact(s: &str) -> String {
    let dashed = extract_date_from_str(s);
    if !dashed.is_empty() {
        return dashed;
    }
    let bytes = s.as_bytes();
    if bytes.len() >= 8 {
        for i in 0..=bytes.len() - 8 {
            let prev_digit = i > 0 && bytes[i - 1].is_ascii_digit();
            let next_digit = i + 8 < bytes.len() && bytes[i + 8].is_ascii_digit();
            if prev_digit || next_digit {
                continue;
            }
            let slice = &bytes[i..i + 8];
            if slice.iter().all(|b| b.is_ascii_digit()) {
                let year = &slice[0..4];
                let month = &slice[4..6];
                let day = &slice[6..8];
                let year_ok = year.starts_with(b"19") || year.starts_with(b"20");
                let month_val = (month[0] - b'0') * 10 + (month[1] - b'0');
                let day_val = (day[0] - b'0') * 10 + (day[1] - b'0');
                if year_ok && (1..=12).contains(&month_val) && (1..=31).contains(&day_val) {
                    return format!(
                        "{}-{}-{}",
                        String::from_utf8_lossy(year),
                        String::from_utf8_lossy(month),
                        String::from_utf8_lossy(day)
                    );
                }
            }
        }
    }
    String::new()
}

fn session_dir_key(rel_path: &str) -> String {
    let norm = rel_path.trim().replace('\\', "/");
    let trimmed = norm.trim_end_matches('/');
    if trimmed.to_ascii_lowercase().ends_with(".md") {
        match trimmed.rsplit_once('/') {
            Some((parent, _)) => parent.trim_end_matches('/').to_string(),
            None => String::new(),
        }
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn is_ignored_session_md(file_name: &str, ignore_index: bool) -> bool {
    let lower = file_name.to_ascii_lowercase();
    lower == "readme.md"
        || lower == "log.md"
        || lower.ends_with(".log.md")
        || (ignore_index && lower == "index.md")
}

struct ScannedMdCandidate {
    rel: String,
    file_name: String,
    file_date: String,
    parent_name: String,
    project: String,
}

fn pick_session_from_group(group: Vec<ScannedMdCandidate>, prefer_parent_title: bool) -> Option<SessionMeta> {
    if group.is_empty() {
        return None;
    }
    let has_dated = group.iter().any(|c| !c.file_date.is_empty());
    let mut pool: Vec<ScannedMdCandidate> = if has_dated {
        group.into_iter().filter(|c| !c.file_date.is_empty()).collect()
    } else {
        group
    };
    pool.sort_by(|a, b| a.file_date.cmp(&b.file_date).then_with(|| a.file_name.cmp(&b.file_name)));

    let earliest = pool.first()?;
    let latest = pool.last()?;

    let date = if !latest.file_date.is_empty() {
        latest.file_date.clone()
    } else {
        extract_date_from_str(&earliest.parent_name)
    };
    let mut session_id = extract_session_id(&earliest.parent_name);
    if session_id.is_empty() {
        session_id = extract_session_id(&earliest.file_name);
    }
    let mut agent = infer_agent_from_name(&earliest.parent_name);
    if agent == "Unknown" {
        agent = infer_agent_from_name(&earliest.file_name);
    }
    let title = if prefer_parent_title && (earliest.parent_name.starts_with('[') || !session_id.is_empty()) {
        earliest.parent_name.clone()
    } else {
        earliest
            .file_name
            .strip_suffix(".md")
            .or_else(|| earliest.file_name.strip_suffix(".MD"))
            .unwrap_or(&earliest.file_name)
            .to_string()
    };

    Some(SessionMeta {
        title,
        project: earliest.project.clone(),
        agent,
        date,
        time: String::new(),
        session_id,
        path: earliest.rel.clone(),
        msg_count: 0,
    })
}

fn is_container_dir(name: &str) -> bool {
    if name.eq_ignore_ascii_case("sessions") {
        return true;
    }
    let b = name.as_bytes();
    b.len() == 7
        && b[0..4].iter().all(|c| c.is_ascii_digit())
        && b[4] == b'-'
        && b[5..7].iter().all(|c| c.is_ascii_digit())
}

pub fn scan_sessions_fs(vault_root: &Path) -> Vec<SessionMeta> {
    let projects_dir = vault_root.join("projects");
    if !projects_dir.is_dir() {
        return Vec::new();
    }

    let mut groups: HashMap<String, Vec<ScannedMdCandidate>> = HashMap::new();
    let Ok(project_entries) = fs::read_dir(&projects_dir) else {
        return Vec::new();
    };

    let categories = ["games", "apps", "tools", "extensions", "other"];
    let mut project_dirs: Vec<(String, PathBuf)> = Vec::new();
    for proj_entry in project_entries.flatten() {
        let proj_path = proj_entry.path();
        if !proj_path.is_dir() {
            continue;
        }
        let name = proj_entry.file_name().to_string_lossy().to_string();
        if categories.contains(&name.as_str()) {
            if let Ok(sub_entries) = fs::read_dir(&proj_path) {
                for sub_entry in sub_entries.flatten() {
                    let sub_path = sub_entry.path();
                    if sub_path.is_dir() {
                        let sub_name = sub_entry.file_name().to_string_lossy().to_string();
                        project_dirs.push((sub_name, sub_path));
                    }
                }
            }
        } else {
            project_dirs.push((name, proj_path));
        }
    }
    let genel_dir = vault_root.join("Genel_Sohbetler");
    if genel_dir.is_dir() {
        project_dirs.push(("Genel_Sohbetler".to_string(), genel_dir));
    }

    for (project, proj_path) in project_dirs {
        let sessions_dir = proj_path.join("sessions");
        if !sessions_dir.is_dir() {
            continue;
        }

        let walker = WalkDir::new(&sessions_dir)
            .into_iter()
            .filter_entry(|e| {
                if e.depth() == 0 {
                    return true;
                }
                let name = e.file_name().to_string_lossy();
                name != "subagents" && name != "media" && !name.starts_with('.')
            });

        for entry in walker.flatten() {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
                continue;
            };
            if !ext.eq_ignore_ascii_case("md") {
                continue;
            }
            let file_name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
            if is_ignored_session_md(&file_name, false) {
                continue;
            }

            let rel = match path.strip_prefix(vault_root) {
                Ok(r) => r.to_string_lossy().replace('\\', "/"),
                Err(_) => continue,
            };

            let parent_name = path
                .parent()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();

            let group_key = if is_container_dir(&parent_name) {
                rel.clone()
            } else {
                session_dir_key(&rel)
            };
            let file_date = extract_date_from_str(&file_name);

            groups.entry(group_key).or_default().push(ScannedMdCandidate {
                rel,
                file_name,
                file_date,
                parent_name,
                project: project.clone(),
            });
        }
    }

    let mut out: Vec<SessionMeta> = groups
        .into_values()
        .filter_map(|g| {
            let prefer_parent = g.first().is_some_and(|c| !is_container_dir(&c.parent_name));
            pick_session_from_group(g, prefer_parent)
        })
        .collect();
    out.sort_by(|a, b| b.date.cmp(&a.date).then_with(|| b.time.cmp(&a.time)));
    out
}

pub fn scan_archives_fs(vault_root: &Path) -> Vec<SessionMeta> {
    let archives_dir = vault_root.join("archives");
    if !archives_dir.is_dir() {
        return Vec::new();
    }

    let mut groups: HashMap<String, Vec<ScannedMdCandidate>> = HashMap::new();
    let walker = WalkDir::new(&archives_dir)
        .into_iter()
        .filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            let name = e.file_name().to_string_lossy();
            !name.starts_with('.')
                && name != "subagents"
                && name != "media"
                && name != "node_modules"
                && name != ".git"
                && name != "target"
        });

    for entry in walker.flatten() {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
            continue;
        };
        if !ext.eq_ignore_ascii_case("md") {
            continue;
        }
        let file_name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
        if is_ignored_session_md(&file_name, true) {
            continue;
        }

        let rel = match path.strip_prefix(vault_root) {
            Ok(r) => r.to_string_lossy().replace('\\', "/"),
            Err(_) => continue,
        };

        let parts: Vec<&str> = rel.split('/').collect();
        let project = if parts.len() >= 4 && parts[1] == "analysis_kayitlari" {
            parts[2].to_string()
        } else if parts.len() >= 3 {
            parts[1].to_string()
        } else {
            "archives".to_string()
        };

        let parent_name = path
            .parent()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();

        let is_session_folder = parent_name.contains('[');
        let group_key = if is_session_folder {
            session_dir_key(&rel)
        } else {
            rel.clone()
        };
        let file_date = extract_date_from_str(&file_name);

        groups.entry(group_key).or_default().push(ScannedMdCandidate {
            rel,
            file_name,
            file_date,
            parent_name,
            project,
        });
    }

    let mut out: Vec<SessionMeta> = groups
        .into_values()
        .filter_map(|g| {
            let prefer_parent = g.first().map_or(false, |c| c.parent_name.contains('['));
            pick_session_from_group(g, prefer_parent)
        })
        .collect();
    out.sort_by(|a, b| b.date.cmp(&a.date).then_with(|| b.time.cmp(&a.time)));
    out
}

fn extract_note_title(path: &Path, fallback_stem: &str) -> String {
    if let Ok(content) = fs::read_to_string(path) {
        for line in content.lines().take(20) {
            if let Some(heading) = line.trim().strip_prefix("# ") {
                let title = heading.trim();
                if !title.is_empty() {
                    return title.to_string();
                }
            }
        }
    }
    fallback_stem.to_string()
}

fn derive_project_from_rel(rel: &str) -> String {
    let parts: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
    let categories = ["games", "apps", "tools", "extensions", "other"];
    if parts.len() >= 4 && parts[0].eq_ignore_ascii_case("projects") && categories.contains(&parts[1]) {
        parts[2].to_string()
    } else if parts.len() >= 3 && parts[0].eq_ignore_ascii_case("projects") {
        parts[1].to_string()
    } else if parts.len() >= 4
        && parts[0].eq_ignore_ascii_case("archives")
        && parts[1].eq_ignore_ascii_case("analysis_kayitlari")
    {
        parts[2].to_string()
    } else {
        parts.first().copied().unwrap_or_default().to_string()
    }
}

pub fn scan_folder_fs(vault_root: &Path, folder: &str) -> Vec<SessionMeta> {
    let trimmed = folder.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Vec::new();
    }

    let normalized_input = trimmed.replace(['/', '\\'], std::path::MAIN_SEPARATOR_STR);
    let candidate_rel = Path::new(&normalized_input);
    for comp in candidate_rel.components() {
        if matches!(comp, Component::ParentDir) {
            return Vec::new();
        }
    }

    let Ok(vault_real) = fs::canonicalize(vault_root) else {
        return Vec::new();
    };

    let joined = if candidate_rel.is_absolute() {
        candidate_rel.to_path_buf()
    } else {
        let rel_clean = trimmed
            .trim_start_matches(['/', '\\'])
            .replace(['/', '\\'], std::path::MAIN_SEPARATOR_STR);
        vault_root.join(rel_clean)
    };

    let Ok(target_real) = fs::canonicalize(&joined) else {
        return Vec::new();
    };

    if !target_real.starts_with(&vault_real) || !target_real.is_dir() {
        return Vec::new();
    }

    let indexed = load_sessions_from_index(vault_root).unwrap_or_default();
    let mut index_by_dir: HashMap<String, SessionMeta> = HashMap::new();
    for meta in indexed {
        let key = session_dir_key(&meta.path);
        if !key.is_empty() {
            index_by_dir.entry(key).or_insert(meta);
        }
    }

    let mut session_groups: HashMap<String, Vec<ScannedMdCandidate>> = HashMap::new();
    let mut out: Vec<SessionMeta> = Vec::new();

    let walker = WalkDir::new(&target_real)
        .into_iter()
        .filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            let name = e.file_name().to_string_lossy();
            !name.starts_with('.')
                && name != "subagents"
                && name != "media"
                && name != "node_modules"
                && name != "target"
        });

    for entry in walker.flatten() {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
            continue;
        };
        if !ext.eq_ignore_ascii_case("md") {
            continue;
        }
        let file_name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
        if is_ignored_session_md(&file_name, true) {
            continue;
        }

        let rel = match path.strip_prefix(&vault_real) {
            Ok(r) => r.to_string_lossy().replace('\\', "/"),
            Err(_) => continue,
        };

        let parent_name = path
            .parent()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let project = derive_project_from_rel(&rel);

        if parent_name.contains('[') {
            let group_key = session_dir_key(&rel);
            let file_date = extract_date_from_str(&file_name);
            session_groups.entry(group_key).or_default().push(ScannedMdCandidate {
                rel,
                file_name,
                file_date,
                parent_name,
                project,
            });
        } else {
            let fallback_stem = path
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| file_name.clone());
            let title = extract_note_title(path, &fallback_stem);
            let date = extract_date_or_compact(&file_name);
            let inferred_agent = infer_agent_from_name(&parent_name);
            let agent = if inferred_agent != "Unknown" {
                inferred_agent
            } else {
                "Notes".to_string()
            };
            let session_id = extract_session_id(&file_name);

            out.push(SessionMeta {
                title,
                project,
                agent,
                date,
                time: String::new(),
                session_id,
                path: rel,
                msg_count: 0,
            });
        }
    }

    for (group_key, group) in session_groups {
        if let Some(idx_meta) = index_by_dir.get(&group_key) {
            out.push(idx_meta.clone());
        } else if let Some(mut meta) = pick_session_from_group(group, true) {
            if meta.agent == "Unknown" {
                meta.agent = "Notes".to_string();
            }
            out.push(meta);
        }
    }

    out.sort_by(|a, b| {
        b.date
            .cmp(&a.date)
            .then_with(|| b.time.cmp(&a.time))
            .then_with(|| a.path.cmp(&b.path))
    });
    out
}

fn is_projects_path(rel_path: &str) -> bool {
    let lower = rel_path.trim().replace('\\', "/").to_ascii_lowercase();
    lower.starts_with("projects/") || lower.starts_with("genel_sohbetler/")
}

pub(crate) fn load_all_sessions(vault_root: &Path, _include_archives: bool) -> Vec<SessionMeta> {
    let disk_sessions = scan_sessions_fs(vault_root);
    let indexed: Vec<SessionMeta> = load_sessions_from_index(vault_root)
        .unwrap_or_default()
        .into_iter()
        .filter(|m| is_projects_path(&m.path))
        .collect();

    let mut index_by_dir: HashMap<String, (usize, SessionMeta)> = HashMap::new();
    for (idx, meta) in indexed.iter().enumerate() {
        let key = session_dir_key(&meta.path);
        if !key.is_empty() {
            index_by_dir.entry(key).or_insert_with(|| (idx, meta.clone()));
        }
    }

    let mut used_indices = vec![false; indexed.len()];
    let mut seen_paths: HashSet<String> = HashSet::new();
    let mut sessions = Vec::new();

    for disk_meta in disk_sessions {
        let key = session_dir_key(&disk_meta.path);
        let chosen = if let Some((idx, idx_meta)) = index_by_dir.get(&key) {
            used_indices[*idx] = true;
            idx_meta.clone()
        } else {
            disk_meta
        };
        let norm_path = chosen.path.replace('\\', "/");
        if seen_paths.insert(norm_path) {
            sessions.push(chosen);
        }
    }

    for (idx, meta) in indexed.into_iter().enumerate() {
        if used_indices[idx] {
            continue;
        }
        let full = vault_root.join(meta.path.replace('/', std::path::MAIN_SEPARATOR_STR));
        if full.is_file() {
            let norm_path = meta.path.replace('\\', "/");
            if seen_paths.insert(norm_path) {
                sessions.push(meta);
            }
        }
    }

    sessions.sort_by(|a, b| b.date.cmp(&a.date).then_with(|| b.time.cmp(&a.time)));
    sessions
}

pub(crate) fn sibling_files_for_session(main_path: &Path) -> Vec<(PathBuf, &'static str)> {
    let mut out = Vec::new();
    let Some(parent) = main_path.parent() else {
        return out;
    };
    let parent_name = parent
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    if is_container_dir(parent_name) {
        return out;
    }
    let mut candidates: Vec<(PathBuf, &'static str)> = vec![
        (parent.join("log.md"), "LOG"),
        (parent.join("README.md"), "README"),
    ];
    if let Some(stem) = main_path.file_stem().and_then(|s| s.to_str()) {
        candidates.push((parent.join(format!("{stem}.log.md")), "LOG"));
    }
    for (p, label) in candidates {
        if p != main_path && p.is_file() && !out.iter().any(|(existing, _)| existing == &p) {
            out.push((p, label));
        }
    }
    out
}

pub(crate) fn extra_chat_files_for_session(main_path: &Path) -> Vec<PathBuf> {
    let Some(parent) = main_path.parent() else {
        return Vec::new();
    };
    let parent_name = parent
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    if is_container_dir(parent_name) {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_file() || p == main_path {
            continue;
        }
        let Some(ext) = p.extension().and_then(|s| s.to_str()) else {
            continue;
        };
        if !ext.eq_ignore_ascii_case("md") {
            continue;
        }
        let file_name = p.file_name().unwrap_or_default().to_string_lossy().to_string();
        if is_ignored_session_md(&file_name, false) {
            continue;
        }
        if extract_date_from_str(&file_name).is_empty() {
            continue;
        }
        out.push(p);
    }
    out.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    out
}
