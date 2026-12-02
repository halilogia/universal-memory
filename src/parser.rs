use crate::scanner::file_stamp;
use crate::text::{normalize_tr, tokenize_normalized};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

#[derive(Debug, Clone)]
pub(crate) struct CachedLine {
    pub(crate) raw: String,
    pub(crate) norm: String,
    pub(crate) tokens: Vec<String>,
    pub(crate) speaker: String,
    pub(crate) is_thinking: bool,
    pub(crate) is_header: bool,
    pub(crate) is_noise: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct CachedFile {
    pub(crate) mtime_nanos: u128,
    pub(crate) len: u64,
    pub(crate) full_norm: String,
    pub(crate) lines: Vec<CachedLine>,
}

static FILE_CACHE: OnceLock<Mutex<HashMap<PathBuf, HashMap<PathBuf, Arc<CachedFile>>>>> =
    OnceLock::new();

fn file_cache() -> &'static Mutex<HashMap<PathBuf, HashMap<PathBuf, Arc<CachedFile>>>> {
    FILE_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn detect_speaker_header(line: &str) -> Option<String> {
    let trimmed = line.trim();
    if !trimmed.starts_with("## ") {
        return None;
    }
    let norm = normalize_tr(trimmed);
    if norm.contains("kullanici") {
        return Some("KULLANICI".to_string());
    }
    for label in ["ANTIGRAVITY", "CLAUDE", "CODEX", "OPENCODE", "ASISTAN"] {
        if norm.contains(&label.to_lowercase()) {
            return Some(label.to_string());
        }
    }
    None
}

pub fn is_noise_line(raw: &str) -> bool {
    if raw.contains("#chatgpt-mermaid")
        || raw.contains("<style")
        || raw.contains("</style>")
        || raw.contains("<svg")
        || raw.contains("data:image/")
        || raw.contains("xmlns=\"http://www.w3.org/")
        || (raw.contains("font-family:") && raw.contains('{'))
    {
        return true;
    }
    if raw.len() > 600 {
        let spaces = raw.bytes().filter(|&b| b == b' ').count();
        if spaces < raw.len() / 25 {
            return true;
        }
    }
    false
}

pub(crate) fn parse_cached_file_with_norm(
    content: &str,
    full_norm: String,
    mtime_nanos: u128,
    len: u64,
    default_speaker: &str,
) -> CachedFile {
    let mut lines = Vec::new();
    let mut current_speaker = default_speaker.to_string();
    let mut in_thinking = false;
    let mut in_callout = false;
    let mut in_project_scoring = false;
    let mut has_noise = false;

    for raw in content.lines() {
        let mut is_header = false;
        if default_speaker.is_empty() {
            if let Some(spk) = detect_speaker_header(raw) {
                current_speaker = spk;
                in_thinking = false;
                in_callout = false;
                in_project_scoring = false;
                is_header = true;
            }
        }
        let trimmed = raw.trim();
        let norm = normalize_tr(raw);
        if !is_header {
            if trimmed.starts_with("### ") && norm.contains("proje eslesme analizi") {
                in_project_scoring = true;
            } else if in_project_scoring && (trimmed == "---" || trimmed.starts_with("## ")) {
                in_project_scoring = false;
            }
            if trimmed.starts_with("> [!") {
                in_callout = true;
                in_thinking = true;
            } else if in_callout {
                if !trimmed.starts_with('>') {
                    in_callout = false;
                    in_thinking = false;
                }
            } else if norm.contains("dusunme sureci") {
                in_thinking = true;
            } else if !trimmed.starts_with('>') && !trimmed.is_empty() {
                in_thinking = false;
            }
        }
        let is_noise = in_project_scoring || is_noise_line(raw);
        if is_noise {
            has_noise = true;
        }
        let tokens = tokenize_normalized(&norm);
        lines.push(CachedLine {
            raw: raw.to_string(),
            norm,
            tokens,
            speaker: current_speaker.clone(),
            is_thinking: in_thinking,
            is_header,
            is_noise,
        });
    }

    let clean_full_norm = if has_noise {
        lines
            .iter()
            .filter(|l| !l.is_noise)
            .map(|l| l.norm.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        full_norm
    };

    CachedFile {
        mtime_nanos,
        len,
        full_norm: clean_full_norm,
        lines,
    }
}

pub(crate) fn get_cached_file_if_matching(
    vault_root: &Path,
    file_path: &Path,
    default_speaker: &str,
    needles: &[String],
) -> Option<Arc<CachedFile>> {
    let (mtime_nanos, len) = file_stamp(file_path)?;
    if let Ok(guard) = file_cache().lock() {
        if let Some(files) = guard.get(vault_root) {
            if let Some(cf) = files.get(file_path) {
                if cf.mtime_nanos == mtime_nanos && cf.len == len {
                    return Some(Arc::clone(cf));
                }
            }
        }
    }

    let content = fs::read_to_string(file_path).ok()?;
    let full_norm = normalize_tr(&content);
    if !needles.is_empty() && !needles.iter().any(|n| full_norm.contains(n.as_str())) {
        return None;
    }

    let parsed = Arc::new(parse_cached_file_with_norm(
        &content,
        full_norm,
        mtime_nanos,
        len,
        default_speaker,
    ));
    if let Ok(mut guard) = file_cache().lock() {
        let files = guard.entry(vault_root.to_path_buf()).or_default();
        if files.len() >= 256 {
            files.clear();
        }
        files.insert(file_path.to_path_buf(), Arc::clone(&parsed));
    }
    Some(parsed)
}
