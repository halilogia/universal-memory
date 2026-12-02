pub fn normalize_tr(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            'İ' | 'I' | 'ı' | 'i' => out.push('i'),
            'Ş' | 'ş' => out.push('s'),
            'Ğ' | 'ğ' => out.push('g'),
            'Ü' | 'ü' => out.push('u'),
            'Ö' | 'ö' => out.push('o'),
            'Ç' | 'ç' => out.push('c'),
            _ => {
                for lc in ch.to_lowercase() {
                    out.push(lc);
                }
            }
        }
    }
    out
}

pub(crate) fn dedup_title_key(title: &str) -> String {
    let trimmed = title.trim();
    let base = match trimmed.rfind('[') {
        Some(idx) if idx > 0 && trimmed.ends_with(']') => {
            trimmed[..idx].trim_end_matches(|c: char| c.is_whitespace() || c == '_')
        }
        _ => trimmed,
    };
    normalize_tr(base)
}

pub(crate) fn tokenize_normalized(norm_text: &str) -> Vec<String> {
    norm_text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect()
}

pub fn normalize_project_key(s: &str) -> String {
    let norm = normalize_tr(s);
    let mut out = String::with_capacity(norm.len());
    let mut prev_underscore = false;
    for ch in norm.chars() {
        if ch == '-' || ch == '_' || ch.is_whitespace() {
            if !prev_underscore && !out.is_empty() {
                out.push('_');
                prev_underscore = true;
            }
        } else {
            out.push(ch);
            prev_underscore = false;
        }
    }
    if out.ends_with('_') {
        out.pop();
    }
    out
}

pub(crate) fn matches_project_filter(value: &str, filter: Option<&str>) -> bool {
    match filter {
        Some(f) if !f.trim().is_empty() => {
            let f_key = normalize_project_key(f);
            if f_key.is_empty() {
                return true;
            }
            normalize_project_key(value).contains(&f_key)
        }
        _ => true,
    }
}

pub(crate) fn matches_filter(value: &str, filter: Option<&str>) -> bool {
    match filter {
        Some(f) if !f.trim().is_empty() => {
            normalize_tr(value).contains(&normalize_tr(f.trim()))
        }
        _ => true,
    }
}

pub(crate) fn matches_date_range(
    date: &str,
    date_from: Option<&str>,
    date_to: Option<&str>,
) -> bool {
    let from = date_from.map(str::trim).filter(|s| !s.is_empty());
    let to = date_to.map(str::trim).filter(|s| !s.is_empty());
    if from.is_none() && to.is_none() {
        return true;
    }
    if date.is_empty() {
        return false;
    }
    if let Some(f) = from {
        if date < f {
            return false;
        }
    }
    if let Some(t) = to {
        if date > t {
            return false;
        }
    }
    true
}

/// Highlight matched `terms` (normalized ASCII-folded) inside `text` using `==...==`.
/// Matching is case- and Turkish-character-insensitive, extending to alphanumeric word boundaries.
pub fn highlight_terms_in_text(text: &str, terms: &[String]) -> String {
    if text.is_empty() || terms.is_empty() {
        return text.to_string();
    }

    let mut norm_str = String::with_capacity(text.len());
    // Maps each byte index in `norm_str` to the (start, end) byte span in `text`.
    let mut norm_byte_to_orig: Vec<(usize, usize)> = Vec::with_capacity(text.len());

    for (orig_start, ch) in text.char_indices() {
        let orig_end = orig_start + ch.len_utf8();
        let folded: String = match ch {
            'İ' | 'I' | 'ı' | 'i' => "i".to_string(),
            'Ş' | 'ş' => "s".to_string(),
            'Ğ' | 'ğ' => "g".to_string(),
            'Ü' | 'ü' => "u".to_string(),
            'Ö' | 'ö' => "o".to_string(),
            'Ç' | 'ç' => "c".to_string(),
            _ => ch.to_lowercase().collect(),
        };
        for _ in 0..folded.len() {
            norm_byte_to_orig.push((orig_start, orig_end));
        }
        norm_str.push_str(&folded);
    }

    let mut spans: Vec<(usize, usize)> = Vec::new();
    for term in terms {
        if term.is_empty() {
            continue;
        }
        let mut search_from = 0;
        while let Some(rel_idx) = norm_str[search_from..].find(term.as_str()) {
            let abs_start = search_from + rel_idx;
            let mut abs_end = abs_start + term.len();
            // Extend to the end of the alphanumeric/underscore word so identifiers & stems highlight cleanly.
            while abs_end < norm_str.len() {
                if let Some(next_ch) = norm_str[abs_end..].chars().next() {
                    if next_ch.is_alphanumeric() || next_ch == '_' {
                        abs_end += next_ch.len_utf8();
                        continue;
                    }
                }
                break;
            }
            if abs_start < norm_byte_to_orig.len() && abs_end > abs_start && abs_end <= norm_byte_to_orig.len() {
                let orig_s = norm_byte_to_orig[abs_start].0;
                let orig_e = norm_byte_to_orig[abs_end - 1].1;
                spans.push((orig_s, orig_e));
            }
            search_from = abs_end.max(abs_start + 1);
        }
    }

    if spans.is_empty() {
        return text.to_string();
    }

    spans.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(spans.len());
    for (s, e) in spans {
        if let Some(last) = merged.last_mut() {
            if s <= last.1 {
                last.1 = last.1.max(e);
                continue;
            }
        }
        merged.push((s, e));
    }

    let mut out = String::with_capacity(text.len() + merged.len() * 4);
    let mut cursor = 0;
    for (s, e) in merged {
        if s > cursor {
            out.push_str(&text[cursor..s]);
        }
        out.push_str("==");
        out.push_str(&text[s..e]);
        out.push_str("==");
        cursor = e;
    }
    if cursor < text.len() {
        out.push_str(&text[cursor..]);
    }
    out
}
