use crate::models::{SessionContent, SessionMeta};
use crate::scanner::load_all_sessions;
use std::fs;
use std::path::{Component, Path, PathBuf};

pub const MAX_GET_LINES: usize = 400;

pub fn validate_path_in_vault(vault_root: &Path, raw_path: &str) -> Result<PathBuf, String> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("Invalid empty or malformed path".to_string());
    }

    let candidate_rel = Path::new(trimmed);
    for comp in candidate_rel.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(format!("Path traversal rejected: {raw_path}"));
        }
    }

    let vault_real = fs::canonicalize(vault_root)
        .map_err(|e| format!("Vault root unavailable ({}): {e}", vault_root.display()))?;

    let joined = if candidate_rel.is_absolute() {
        candidate_rel.to_path_buf()
    } else {
        let norm = trimmed
            .trim_start_matches(['/', '\\'])
            .replace(['/', '\\'], std::path::MAIN_SEPARATOR_STR);
        vault_root.join(norm)
    };

    let target_real = fs::canonicalize(&joined)
        .map_err(|e| format!("File not found ({raw_path}): {e}"))?;

    if !target_real.starts_with(&vault_real) {
        return Err(format!("Path outside vault root rejected: {raw_path}"));
    }
    if !target_real.is_file() {
        return Err(format!("Target is not a file: {raw_path}"));
    }

    Ok(target_real)
}

fn list_sibling_md_files(target_real: &Path) -> Vec<String> {
    let Some(parent) = target_real.parent() else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let Some(ext) = p.extension().and_then(|s| s.to_str()) else {
            continue;
        };
        if !ext.eq_ignore_ascii_case("md") {
            continue;
        }
        let fname = p.file_name().unwrap_or_default().to_string_lossy().to_string();
        if fname.is_empty() || fname.starts_with('.') {
            continue;
        }
        files.push(fname);
    }
    files.sort();
    files
}

pub fn get_session(
    vault_root: &Path,
    path: Option<&str>,
    session_id: Option<&str>,
    start_line: Option<usize>,
    end_line: Option<usize>,
) -> Result<SessionContent, String> {
    get_session_with_file(vault_root, path, session_id, None, start_line, end_line)
}

pub fn get_session_with_file(
    vault_root: &Path,
    path: Option<&str>,
    session_id: Option<&str>,
    file: Option<&str>,
    start_line: Option<usize>,
    end_line: Option<usize>,
) -> Result<SessionContent, String> {
    let resolved_rel = if let Some(p) = path.map(str::trim).filter(|s| !s.is_empty()) {
        p.to_string()
    } else if let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
        let sid_lower = sid.to_lowercase();
        let find_match = |sessions: Vec<SessionMeta>| {
            sessions.into_iter().find(|s| {
                s.session_id.eq_ignore_ascii_case(sid)
                    || s.path.to_lowercase().contains(&format!("[{sid_lower}]"))
            })
        };
        let found = find_match(load_all_sessions(vault_root, false))
            .or_else(|| find_match(load_all_sessions(vault_root, true)))
            .ok_or_else(|| format!("Session not found for session_id: {sid}"))?;
        found.path
    } else {
        return Err("Either 'path' or 'session_id' must be provided".to_string());
    };

    let base_real = validate_path_in_vault(vault_root, &resolved_rel)?;
    let target_real = if let Some(f_name) = file.map(str::trim).filter(|s| !s.is_empty()) {
        if f_name.contains('/') || f_name.contains('\\') || f_name.contains("..") || f_name.contains('\0') {
            return Err(format!("Invalid sibling filename: {f_name}"));
        }
        let parent = base_real
            .parent()
            .ok_or_else(|| "Session file has no parent directory".to_string())?;
        let sibling_path = parent.join(f_name);
        validate_path_in_vault(vault_root, &sibling_path.to_string_lossy())?
    } else {
        base_real
    };

    let vault_real = fs::canonicalize(vault_root)
        .map_err(|e| format!("Vault root unavailable: {e}"))?;
    let rel_display = target_real
        .strip_prefix(&vault_real)
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or(resolved_rel);
    let available_files = list_sibling_md_files(&target_real);

    let raw = fs::read_to_string(&target_real)
        .map_err(|e| format!("Failed to read file: {e}"))?;
    let lines: Vec<&str> = raw.lines().collect();
    let total_lines = lines.len();

    let start = start_line.unwrap_or(1).max(1);
    if let Some(end) = end_line {
        if end < start {
            return Err(format!(
                "end_line ({end}) must be >= start_line ({start})"
            ));
        }
    }

    if total_lines == 0 {
        return Ok(SessionContent {
            path: rel_display,
            start_line: 1,
            end_line: 0,
            total_lines: 0,
            truncated: false,
            available_files,
            content: String::new(),
        });
    }

    if start > total_lines {
        return Ok(SessionContent {
            path: rel_display,
            start_line: start,
            end_line: total_lines,
            total_lines,
            truncated: false,
            available_files,
            content: String::new(),
        });
    }

    let requested_end = end_line.unwrap_or(start + MAX_GET_LINES - 1).min(total_lines);
    let capped_end = requested_end.min(start + MAX_GET_LINES - 1);
    let truncated = capped_end < total_lines && end_line.map_or(true, |e| capped_end < e.min(total_lines));

    let slice = &lines[start - 1..capped_end];
    Ok(SessionContent {
        path: rel_display,
        start_line: start,
        end_line: capped_end,
        total_lines,
        truncated,
        available_files,
        content: slice.join("\n"),
    })
}
