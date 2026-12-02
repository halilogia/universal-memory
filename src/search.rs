use crate::index::{IndexedHit, VaultIndex};
use crate::models::{SearchHit, SearchOptions, SearchSnippet, SessionMeta, SortOrder};
use crate::parser::{get_cached_file_if_matching, CachedFile, CachedLine};
use crate::scanner::{
    extra_chat_files_for_session, load_all_sessions, scan_folder_fs, sibling_files_for_session,
};
use crate::text::{
    dedup_title_key, highlight_terms_in_text, matches_date_range, matches_filter,
    matches_project_filter, normalize_tr, tokenize_normalized,
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

static SYNC_CACHE_ENABLED: AtomicBool = AtomicBool::new(false);
static SESSION_CACHE: OnceLock<Mutex<HashMap<PathBuf, (Instant, Vec<SessionMeta>)>>> = OnceLock::new();
const SESSION_CACHE_TTL: Duration = Duration::from_secs(15);

/// Enable short-lived (15s) in-memory session/sync caching for long-lived MCP stdio processes.
pub fn enable_sync_cache() {
    SYNC_CACHE_ENABLED.store(true, Ordering::Relaxed);
}

fn common_prefix_chars(a: &str, b: &str) -> usize {
    a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count()
}

fn term_matches(term: &str, norm_text: &str, tokens: &[String]) -> bool {
    if norm_text.contains(term) {
        return true;
    }
    let t_len = term.chars().count();
    if t_len < 4 {
        return false;
    }
    for tok in tokens {
        let tok_len = tok.chars().count();
        if tok_len < 4 {
            continue;
        }
        if tok.starts_with(term) || term.starts_with(tok.as_str()) {
            return true;
        }
        if common_prefix_chars(term, tok) >= 5 {
            return true;
        }
    }
    false
}

fn query_group_needles(phrases: &[String], terms: &[String]) -> Vec<String> {
    let mut needles = Vec::with_capacity(phrases.len() + terms.len());
    for phrase in phrases {
        needles.push(phrase.clone());
    }
    for term in terms {
        if term.chars().count() >= 4 {
            needles.push(term.chars().take(4).collect());
        } else {
            needles.push(term.clone());
        }
    }
    needles
}

fn build_context_snippet(
    lines: &[CachedLine],
    idx: usize,
    speaker: &str,
    file: Option<String>,
    surround: usize,
    highlight_terms: Option<&[String]>,
) -> SearchSnippet {
    let radius = if surround > 0 { surround.min(20) } else { 1 };
    let max_chars = if surround > 0 {
        (280 + radius * 200).min(2400)
    } else {
        280
    };
    let start = idx.saturating_sub(radius);
    let end = (idx + radius).min(lines.len().saturating_sub(1));
    let mut parts = Vec::new();
    for line in &lines[start..=end] {
        if line.is_noise {
            continue;
        }
        let t = line.raw.trim();
        if !t.is_empty() {
            parts.push(t);
        }
    }
    let joined = parts.join("\n");
    let raw_text: String = joined.chars().take(max_chars).collect();
    let text = match highlight_terms {
        Some(terms) => highlight_terms_in_text(&raw_text, terms),
        None => raw_text,
    };
    SearchSnippet {
        line: idx + 1,
        speaker: speaker.to_string(),
        file,
        text,
    }
}

fn is_stop_word(term: &str) -> bool {
    matches!(
        term,
        "ve" | "ile" | "icin" | "bir" | "bu" | "da" | "de" | "ki" | "mi" | "mu"
            | "ne" | "nasil" | "neden" | "nerede" | "hangi" | "hangisi" | "kim"
            | "kime" | "kimi" | "ama" | "fakat" | "gibi" | "daha" | "cok"
            | "en" | "var" | "yok" | "olan" | "olarak" | "uzere" | "gore"
            | "kadar" | "sonra" | "once" | "bana" | "beni" | "biz" | "bizim"
            | "adi" | "adini" | "ismi" | "ismini" | "yaptik" | "yapmistik"
            | "sectik" | "ettik" | "oldu" | "olmustu" | "hatirlat" | "hatirlatirmisin"
            | "the" | "and" | "for" | "with" | "from" | "that" | "this" | "are"
            | "was" | "were" | "how" | "what" | "why" | "where" | "which" | "who"
            | "can" | "not"
    )
}

fn parse_query_group(group_query: &str) -> (Vec<String>, Vec<String>) {
    let mut phrases = Vec::new();
    let mut unquoted = String::with_capacity(group_query.len());
    let mut rest = group_query;

    while let Some(start) = rest.find('"') {
        unquoted.push_str(&rest[..start]);
        unquoted.push(' ');
        let after_open = &rest[start + 1..];
        if let Some(end) = after_open.find('"') {
            let phrase_norm = normalize_tr(&after_open[..end]).trim().to_string();
            if !phrase_norm.is_empty() {
                phrases.push(phrase_norm);
            }
            rest = &after_open[end + 1..];
        } else {
            unquoted.push_str(after_open);
            rest = "";
            break;
        }
    }
    unquoted.push_str(rest);

    let unquoted_norm = normalize_tr(&unquoted);
    let all_terms = tokenize_normalized(&unquoted_norm);
    let filtered_terms: Vec<String> = all_terms
        .iter()
        .filter(|t| !is_stop_word(t))
        .cloned()
        .collect();

    let terms = if !filtered_terms.is_empty() || !phrases.is_empty() {
        filtered_terms
    } else {
        all_terms
    };

    (phrases, terms)
}

struct ParsedQueryGroup {
    query_norm: String,
    phrases: Vec<String>,
    terms: Vec<String>,
}

fn score_group_on_session(
    vault_root: &Path,
    meta: &SessionMeta,
    title_norm: &str,
    title_tokens: &[String],
    chat_files: &[(Option<String>, Arc<CachedFile>)],
    siblings: &[(String, Arc<CachedFile>, &'static str)],
    group: &ParsedQueryGroup,
    speaker_filter: Option<&str>,
    exclude_logs: bool,
    surround: usize,
    highlight: bool,
    is_or_only: bool,
) -> (usize, Vec<SearchSnippet>) {
    let phrases = &group.phrases;
    let terms = &group.terms;
    if phrases.is_empty() && terms.is_empty() {
        return (0, Vec::new());
    }

    let spk_norm = speaker_filter
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_tr);

    let query_norm = &group.query_norm;
    let project_norm = normalize_tr(&meta.project);
    let project_tokens = tokenize_normalized(&project_norm);
    let mut matched_phrases = vec![false; phrases.len()];
    let mut matched_terms = vec![false; terms.len()];
    let mut term_body_points = vec![0usize; terms.len()];
    let mut score = 0usize;

    if spk_norm.is_none() {
        for (ti, term) in terms.iter().enumerate() {
            if term_matches(term, title_norm, title_tokens) {
                score += 6;
                matched_terms[ti] = true;
            }
            if term_matches(term, &project_norm, &project_tokens) {
                score += 8;
                matched_terms[ti] = true;
            }
        }
        for (pi, phrase) in phrases.iter().enumerate() {
            if title_norm.contains(phrase.as_str()) {
                score += 15;
                matched_phrases[pi] = true;
            }
            if project_norm.contains(phrase.as_str()) {
                score += 15;
                matched_phrases[pi] = true;
            }
        }
        if phrases.is_empty() && title_norm.contains(query_norm.as_str()) {
            score += 12;
        }
    }

    // (rank, line_idx, file_slot: 0..chat_files.len() = chat files, chat_files.len().. = siblings, speaker)
    let mut candidate_snippets: Vec<(usize, usize, usize, String)> = Vec::new();
    let mut body_score = 0usize;
    let mut phrase_matched_in_chat = false;
    let mut phrase_matched_in_body = vec![false; phrases.len()];

    for (chat_idx, (_file_label, cf)) in chat_files.iter().enumerate() {
        for (idx, line) in cf.lines.iter().enumerate() {
            if line.is_header || line.is_noise || (exclude_logs && line.is_thinking) {
                continue;
            }
            if let Some(ref spk) = spk_norm {
                if !normalize_tr(&line.speaker).contains(spk.as_str()) {
                    continue;
                }
            }
            let mut line_phrase_hits = 0usize;
            for (pi, phrase) in phrases.iter().enumerate() {
                if line.norm.contains(phrase.as_str()) {
                    matched_phrases[pi] = true;
                    phrase_matched_in_body[pi] = true;
                    line_phrase_hits += 1;
                }
            }
            let mut line_distinct = 0usize;
            for (ti, term) in terms.iter().enumerate() {
                if term_matches(term, &line.norm, &line.tokens) {
                    matched_terms[ti] = true;
                    line_distinct += 1;
                    let w = if !line.speaker.is_empty() && !line.is_thinking { 3 } else { 1 };
                    if term_body_points[ti] < 12 {
                        let add = w.min(12 - term_body_points[ti]);
                        term_body_points[ti] += add;
                        body_score += add;
                    }
                }
            }
            if line_distinct > 0 || line_phrase_hits > 0 {
                let weight = if !line.speaker.is_empty() && !line.is_thinking {
                    3
                } else {
                    1
                };
                body_score += line_phrase_hits * 12;
                if line_distinct >= 2 {
                    body_score += (line_distinct - 1) * 4;
                }
                let conv_bonus = if !line.is_thinking { 15 } else { 0 };
                let snip_rank = line_distinct * 10 + line_phrase_hits * 25 + weight + conv_bonus;
                candidate_snippets.push((snip_rank, idx, chat_idx, line.speaker.clone()));
            }
        }
        if spk_norm.is_none() && !exclude_logs {
            for (pi, phrase) in phrases.iter().enumerate() {
                if !matched_phrases[pi] && cf.full_norm.contains(phrase.as_str()) {
                    matched_phrases[pi] = true;
                    phrase_matched_in_body[pi] = true;
                }
            }
            if phrases.is_empty() && !phrase_matched_in_chat && cf.full_norm.contains(query_norm.as_str()) {
                score += 10;
                phrase_matched_in_chat = true;
            }
        }
    }

    let chat_count = chat_files.len();
    for (sib_idx, (_fname, scf, label)) in siblings.iter().enumerate() {
        if exclude_logs && *label == "LOG" {
            continue;
        }
        if let Some(ref spk) = spk_norm {
            if !normalize_tr(label).contains(spk.as_str()) {
                continue;
            }
        }
        for (idx, line) in scf.lines.iter().enumerate() {
            if line.is_noise {
                continue;
            }
            let mut line_phrase_hits = 0usize;
            for (pi, phrase) in phrases.iter().enumerate() {
                if line.norm.contains(phrase.as_str()) {
                    matched_phrases[pi] = true;
                    phrase_matched_in_body[pi] = true;
                    line_phrase_hits += 1;
                }
            }
            let mut line_distinct = 0usize;
            for (ti, term) in terms.iter().enumerate() {
                if term_matches(term, &line.norm, &line.tokens) {
                    matched_terms[ti] = true;
                    line_distinct += 1;
                }
            }
            if line_distinct > 0 || line_phrase_hits > 0 {
                let weight = 2; // sibling log.md / README.md weight (2x vs 3x conversation, 1x thinking)
                body_score += line_distinct * weight + line_phrase_hits * 12;
                if line_distinct >= 2 {
                    body_score += (line_distinct - 1) * 4;
                }
                let snip_rank = line_distinct * 10 + line_phrase_hits * 25 + weight;
                candidate_snippets.push((snip_rank, idx, chat_count + sib_idx, (*label).to_string()));
            }
        }
        if spk_norm.is_none() {
            for (pi, phrase) in phrases.iter().enumerate() {
                if !matched_phrases[pi] && scf.full_norm.contains(phrase.as_str()) {
                    matched_phrases[pi] = true;
                    phrase_matched_in_body[pi] = true;
                }
            }
            if phrases.is_empty() && scf.full_norm.contains(query_norm.as_str()) {
                score += 6;
            }
        }
    }

    if matched_phrases.iter().any(|&m| !m) {
        return (0, Vec::new());
    }

    for &body_hit in &phrase_matched_in_body {
        if body_hit {
            score += 12;
        }
    }

    score += body_score.min(60);

    let distinct_count = matched_terms.iter().filter(|&&m| m).count();
    let matched_phrase_count = matched_phrases.iter().filter(|&&m| m).count();
    let total_query_parts = phrases.len() + terms.len();
    if is_or_only && total_query_parts >= 3 {
        let min_required = total_query_parts.div_ceil(2);
        if distinct_count + matched_phrase_count < min_required {
            return (0, Vec::new());
        }
    }
    if distinct_count > 0 {
        score += distinct_count * 10;
        if terms.len() > 1 && distinct_count == terms.len() {
            score += 30;
        }
    }

    if score == 0 {
        return (0, Vec::new());
    }

    let highlight_terms: Option<Vec<String>> = if highlight {
        Some(phrases.iter().chain(terms.iter()).cloned().collect())
    } else {
        None
    };
    candidate_snippets.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.2.cmp(&b.2)).then_with(|| a.1.cmp(&b.1)));
    let mut snippets = Vec::new();
    let mut seen: Vec<(usize, usize)> = Vec::new();
    for (_, idx, slot, spk) in candidate_snippets {
        if seen.iter().any(|&(prev_slot, prev_idx)| prev_slot == slot && prev_idx.abs_diff(idx) <= 1) {
            continue;
        }
        seen.push((slot, idx));
        if slot < chat_count {
            if let Some((file_label, cf)) = chat_files.get(slot) {
                snippets.push(build_context_snippet(
                    &cf.lines,
                    idx,
                    &spk,
                    file_label.clone(),
                    surround,
                    highlight_terms.as_deref(),
                ));
            }
        } else if let Some((fname, scf, _)) = siblings.get(slot - chat_count) {
            snippets.push(build_context_snippet(
                &scf.lines,
                idx,
                &spk,
                Some(fname.clone()),
                surround,
                highlight_terms.as_deref(),
            ));
        }
        if snippets.len() >= 3 {
            break;
        }
    }

    let _ = (vault_root, meta);
    (score, snippets)
}

fn eval_search_candidate(
    vault_root: &Path,
    meta: &SessionMeta,
    parsed_groups: &[ParsedQueryGroup],
    needles: &[String],
    speaker: Option<&str>,
    exclude_logs: bool,
    surround: usize,
    highlight: bool,
    fts_hit: Option<&IndexedHit>,
    fts_broadened: bool,
) -> Option<SearchHit> {
    let title_norm = normalize_tr(&meta.title);
    let title_tokens = tokenize_normalized(&title_norm);
    let full_path = vault_root.join(meta.path.replace('/', std::path::MAIN_SEPARATOR_STR));

    let mut chat_files: Vec<(Option<String>, Arc<CachedFile>)> = Vec::new();
    if let Some(main_cf) = get_cached_file_if_matching(vault_root, &full_path, "", needles) {
        chat_files.push((None, main_cf));
    }

    let is_note = meta.agent == "Notes";
    if !is_note {
        for extra_path in extra_chat_files_for_session(&full_path) {
            if let Some(cf) = get_cached_file_if_matching(vault_root, &extra_path, "", needles) {
                let fname = extra_path.file_name().unwrap_or_default().to_string_lossy().to_string();
                chat_files.push((Some(fname), cf));
            }
        }
    }

    let siblings: Vec<(String, Arc<CachedFile>, &'static str)> = if is_note {
        Vec::new()
    } else {
        sibling_files_for_session(&full_path)
            .into_iter()
            .filter_map(|(p, label)| {
                if exclude_logs && label == "LOG" {
                    return None;
                }
                let fname = p.file_name().unwrap_or_default().to_string_lossy().to_string();
                get_cached_file_if_matching(vault_root, &p, label, needles)
                    .map(|cf| (fname, cf, label))
            })
            .collect()
    };

    let mut best_score = 0usize;
    let mut best_snippets = Vec::new();

    for group in parsed_groups {
        let (g_score, g_snips) = score_group_on_session(
            vault_root,
            meta,
            &title_norm,
            &title_tokens,
            &chat_files,
            &siblings,
            group,
            speaker,
            exclude_logs,
            surround,
            highlight,
            fts_broadened,
        );
        if g_score > best_score {
            best_score = g_score;
            best_snippets = g_snips;
        }
    }

    if let Some(fts) = fts_hit {
        let fts_boost = ((fts.bm25_score.max(0.0) * 16.0).round() as usize).min(160);
        if best_score > 0 {
            best_score += fts_boost;
        } else if !fts_broadened && fts.is_fuzzy_fallback && speaker.is_none() {
            best_score = fts_boost.max(1);
        }
    }

    if best_score > 0 {
        Some(SearchHit {
            title: meta.title.clone(),
            project: meta.project.clone(),
            agent: meta.agent.clone(),
            date: meta.date.clone(),
            session_id: meta.session_id.clone(),
            path: meta.path.clone(),
            score: best_score,
            snippets: best_snippets,
        })
    } else {
        None
    }
}

pub fn search_sessions(
    vault_root: &Path,
    query: &str,
    project: Option<&str>,
    agent: Option<&str>,
    date_from: Option<&str>,
    date_to: Option<&str>,
    limit: usize,
) -> Vec<SearchHit> {
    search_sessions_advanced(vault_root, query, project, agent, date_from, date_to, limit, false, None)
}

pub fn search_sessions_with_options(
    vault_root: &Path,
    query: &str,
    project: Option<&str>,
    agent: Option<&str>,
    date_from: Option<&str>,
    date_to: Option<&str>,
    limit: usize,
    include_archives: bool,
) -> Vec<SearchHit> {
    search_sessions_advanced(vault_root, query, project, agent, date_from, date_to, limit, include_archives, None)
}

pub fn search_sessions_advanced(
    vault_root: &Path,
    query: &str,
    project: Option<&str>,
    agent: Option<&str>,
    date_from: Option<&str>,
    date_to: Option<&str>,
    limit: usize,
    include_archives: bool,
    speaker: Option<&str>,
) -> Vec<SearchHit> {
    search_sessions_with_folder(
        vault_root,
        query,
        project,
        agent,
        date_from,
        date_to,
        limit,
        include_archives,
        speaker,
        None,
    )
}

pub fn search_sessions_with_folder(
    vault_root: &Path,
    query: &str,
    project: Option<&str>,
    agent: Option<&str>,
    date_from: Option<&str>,
    date_to: Option<&str>,
    limit: usize,
    include_archives: bool,
    speaker: Option<&str>,
    folder: Option<&str>,
) -> Vec<SearchHit> {
    search_sessions_with_exclude_logs(
        vault_root,
        query,
        project,
        agent,
        date_from,
        date_to,
        limit,
        include_archives,
        speaker,
        folder,
        false,
    )
}

pub fn search_sessions_with_exclude_logs(
    vault_root: &Path,
    query: &str,
    project: Option<&str>,
    agent: Option<&str>,
    date_from: Option<&str>,
    date_to: Option<&str>,
    limit: usize,
    include_archives: bool,
    speaker: Option<&str>,
    folder: Option<&str>,
    exclude_logs: bool,
) -> Vec<SearchHit> {
    let opts = SearchOptions {
        project,
        agent,
        date_from,
        date_to,
        limit,
        include_archives,
        speaker,
        folder,
        exclude_logs,
        order_by: SortOrder::Relevance,
        surround: 0,
        highlight: false,
    };
    search_sessions_with_options_ext(vault_root, query, &opts)
}

pub fn search_sessions_with_options_ext(
    vault_root: &Path,
    query: &str,
    opts: &SearchOptions<'_>,
) -> Vec<SearchHit> {
    let project = opts.project;
    let agent = opts.agent;
    let date_from = opts.date_from;
    let date_to = opts.date_to;
    let limit = opts.limit;
    let include_archives = opts.include_archives;
    let speaker = opts.speaker;
    let folder = opts.folder;
    let exclude_logs = opts.exclude_logs;
    let surround = opts.surround;
    let highlight = opts.highlight;
    let raw_groups: Vec<&str> = query
        .split('|')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if raw_groups.is_empty() {
        return Vec::new();
    }

    let mut parsed_groups = Vec::with_capacity(raw_groups.len());
    let mut needle_set: HashSet<String> = HashSet::new();
    let mut needles = Vec::new();

    for group_str in raw_groups {
        let (phrases, terms) = parse_query_group(group_str);
        if phrases.is_empty() && terms.is_empty() {
            continue;
        }
        for needle in query_group_needles(&phrases, &terms) {
            if !needle.is_empty() && needle_set.insert(needle.clone()) {
                needles.push(needle);
            }
        }
        parsed_groups.push(ParsedQueryGroup {
            query_norm: normalize_tr(group_str),
            phrases,
            terms,
        });
    }

    if parsed_groups.is_empty() {
        return Vec::new();
    }

    let cap = if limit == 0 { 10 } else { limit.min(100) };

    let folder_trimmed = folder.map(str::trim).filter(|s| !s.is_empty());
    let mut used_cached_sessions = false;
    let base_sessions = match folder_trimmed {
        Some(f) => scan_folder_fs(vault_root, f),
        None => {
            if SYNC_CACHE_ENABLED.load(Ordering::Relaxed) {
                let cache = SESSION_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
                let cached = cache.lock().ok().and_then(|guard| {
                    guard.get(vault_root).and_then(|(ts, list)| {
                        if ts.elapsed() < SESSION_CACHE_TTL {
                            Some(list.clone())
                        } else {
                            None
                        }
                    })
                });
                if let Some(list) = cached {
                    used_cached_sessions = true;
                    list
                } else {
                    let fresh = load_all_sessions(vault_root, include_archives);
                    if let Ok(mut guard) = cache.lock() {
                        guard.insert(vault_root.to_path_buf(), (Instant::now(), fresh.clone()));
                    }
                    fresh
                }
            } else {
                load_all_sessions(vault_root, include_archives)
            }
        }
    };

    let has_multi_term = parsed_groups
        .iter()
        .any(|g| g.phrases.len() + g.terms.len() > 1);
    let fts_and_query_str: String = parsed_groups
        .iter()
        .map(|g| {
            g.phrases
                .iter()
                .map(|p| format!("\"{p}\""))
                .chain(g.terms.iter().cloned())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" | ");
    let fts_and_query = if fts_and_query_str.is_empty() {
        query
    } else {
        fts_and_query_str.as_str()
    };
    let fts_or_query_str: String = parsed_groups
        .iter()
        .flat_map(|g| {
            g.phrases
                .iter()
                .map(|p| format!("\"{p}\""))
                .chain(g.terms.iter().cloned())
        })
        .collect::<Vec<_>>()
        .join(" | ");
    let has_metadata_filter = project.is_some_and(|s| !s.trim().is_empty())
        || agent.is_some_and(|s| !s.trim().is_empty())
        || date_from.is_some_and(|s| !s.trim().is_empty())
        || date_to.is_some_and(|s| !s.trim().is_empty())
        || speaker.is_some_and(|s| !s.trim().is_empty());

    let fts_limit = if has_metadata_filter {
        base_sessions.len().max(cap * 4).min(10_000)
    } else {
        (cap * 6).max(30).min(100)
    };
    let or_limit = if has_metadata_filter {
        fts_limit
    } else {
        (cap * 5).clamp(15, 30)
    };

    let mut and_paths: HashSet<String> = HashSet::new();
    let mut fts_ok = false;
    let fts_hits_map: HashMap<String, IndexedHit> = match VaultIndex::open(vault_root) {
        Ok(mut idx) => {
            fts_ok = true;
            if !used_cached_sessions {
                let _ = idx.sync_sessions(vault_root, &base_sessions);
            }
            // 1. Primary AND query (FTS5 exact + prefix only; never full-table fuzzy scan)
            let mut map: HashMap<String, IndexedHit> = idx
                .search_fts_only(fts_and_query, exclude_logs, fts_limit)
                .unwrap_or_default()
                .into_iter()
                .map(|h| {
                    and_paths.insert(h.rel_path.clone());
                    (h.rel_path.clone(), h)
                })
                .collect();
            // 2. Secondary OR fallback (FTS5 only) when AND returned fewer than `cap` hits
            if map.len() < cap && has_multi_term && !fts_or_query_str.is_empty() {
                let or_hits = idx
                    .search_fts_only(&fts_or_query_str, exclude_logs, or_limit)
                    .unwrap_or_default();
                for h in or_hits {
                    map.entry(h.rel_path.clone()).or_insert(h);
                }
            }
            // 3. Last-resort fuzzy fallback only if both AND and OR FTS5 returned 0 hits
            if map.is_empty() {
                let fuzzy_hits = idx
                    .search(fts_and_query, exclude_logs, cap)
                    .unwrap_or_default();
                for h in fuzzy_hits {
                    map.entry(h.rel_path.clone()).or_insert(h);
                }
            }
            map
        }
        Err(_) => HashMap::new(),
    };

    let mut candidates: Vec<SessionMeta> = base_sessions
        .into_iter()
        .filter(|s| {
            matches_project_filter(&s.project, project)
                && matches_filter(&s.agent, agent)
                && matches_date_range(&s.date, date_from, date_to)
        })
        .collect();

    if fts_ok {
        candidates.retain(|s| fts_hits_map.contains_key(&s.path));
    }

    let mut hits = if candidates.len() >= 16 {
        let num_threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .min(8)
            .min(candidates.len());
        let chunk_size = candidates.len().div_ceil(num_threads);
        let parsed_ref = &parsed_groups;
        let needles_ref = &needles;
        let fts_ref = &fts_hits_map;
        let and_ref = &and_paths;

        std::thread::scope(|s| {
            let handles: Vec<_> = candidates
                .chunks(chunk_size)
                .map(|chunk| {
                    s.spawn(move || {
                        let mut local_hits = Vec::new();
                        for meta in chunk {
                            let is_or_only = !and_ref.contains(&meta.path);
                            if let Some(hit) = eval_search_candidate(
                                vault_root,
                                meta,
                                parsed_ref,
                                needles_ref,
                                speaker,
                                exclude_logs,
                                surround,
                                highlight,
                                fts_ref.get(&meta.path),
                                is_or_only,
                            ) {
                                local_hits.push(hit);
                            }
                        }
                        local_hits
                    })
                })
                .collect();

            let mut all_hits = Vec::new();
            for handle in handles {
                if let Ok(local_hits) = handle.join() {
                    all_hits.extend(local_hits);
                }
            }
            all_hits
        })
    } else {
        let mut seq_hits = Vec::new();
        for meta in &candidates {
            let is_or_only = !and_paths.contains(&meta.path);
            if let Some(hit) = eval_search_candidate(
                vault_root,
                meta,
                &parsed_groups,
                &needles,
                speaker,
                exclude_logs,
                surround,
                highlight,
                fts_hits_map.get(&meta.path),
                is_or_only,
            ) {
                seq_hits.push(hit);
            }
        }
        seq_hits
    };

    match opts.order_by {
        SortOrder::Relevance => {
            hits.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| b.date.cmp(&a.date)));
        }
        SortOrder::TimeDesc => {
            hits.sort_by(|a, b| {
                let a_and = and_paths.contains(&a.path);
                let b_and = and_paths.contains(&b.path);
                b_and
                    .cmp(&a_and)
                    .then_with(|| b.date.cmp(&a.date))
                    .then_with(|| b.score.cmp(&a.score))
            });
        }
        SortOrder::TimeAsc => {
            hits.sort_by(|a, b| {
                let a_and = and_paths.contains(&a.path);
                let b_and = and_paths.contains(&b.path);
                b_and
                    .cmp(&a_and)
                    .then_with(|| a.date.cmp(&b.date))
                    .then_with(|| b.score.cmp(&a.score))
            });
        }
    }
    let mut seen_sessions: HashSet<(String, String, String)> = HashSet::with_capacity(hits.len());
    hits.retain(|h| {
        let key = (
            normalize_tr(&h.project),
            h.date.clone(),
            dedup_title_key(&h.title),
        );
        seen_sessions.insert(key)
    });
    hits.truncate(cap);
    hits
}
