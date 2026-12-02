use crate::models::{ProjectSummary, SessionMeta, VaultOverview};
use crate::scanner::{load_all_sessions, scan_folder_fs};
use crate::text::{dedup_title_key, matches_date_range, matches_filter, matches_project_filter, normalize_tr};
use std::collections::{HashMap, HashSet};
use std::path::Path;

pub fn vault_overview(vault_root: &Path, include_archives: bool, max_projects: usize) -> VaultOverview {
    let sessions = load_all_sessions(vault_root, include_archives);
    let total_sessions = sessions.len();

    let mut earliest_date = String::new();
    let mut latest_date = String::new();
    let mut agent_counts: HashMap<String, usize> = HashMap::new();
    let mut project_map: HashMap<String, ProjectSummary> = HashMap::new();

    for s in &sessions {
        if !s.date.is_empty() {
            if earliest_date.is_empty() || s.date < earliest_date {
                earliest_date = s.date.clone();
            }
            if latest_date.is_empty() || s.date > latest_date {
                latest_date = s.date.clone();
            }
        }

        *agent_counts.entry(s.agent.clone()).or_insert(0) += 1;

        let entry = project_map
            .entry(s.project.clone())
            .or_insert_with(|| ProjectSummary {
                project: s.project.clone(),
                session_count: 0,
                latest_date: String::new(),
                sample_titles: Vec::new(),
            });
        entry.session_count += 1;
        if !s.date.is_empty() && (entry.latest_date.is_empty() || s.date > entry.latest_date) {
            entry.latest_date = s.date.clone();
        }
        let title_trimmed = s.title.trim();
        let title_key = dedup_title_key(title_trimmed);
        if !title_trimmed.is_empty()
            && entry.sample_titles.len() < 3
            && !entry.sample_titles.iter().any(|t| dedup_title_key(t) == title_key)
        {
            entry.sample_titles.push(title_trimmed.to_string());
        }
    }

    let mut agents: Vec<(String, usize)> = agent_counts.into_iter().collect();
    agents.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let total_projects = project_map.len();
    let mut top_projects: Vec<ProjectSummary> = project_map.into_values().collect();
    top_projects.sort_by(|a, b| {
        b.session_count
            .cmp(&a.session_count)
            .then_with(|| b.latest_date.cmp(&a.latest_date))
            .then_with(|| a.project.cmp(&b.project))
    });
    let cap = if max_projects == 0 { 40 } else { max_projects.min(200) };
    top_projects.truncate(cap);

    VaultOverview {
        total_sessions,
        total_projects,
        earliest_date,
        latest_date,
        agents,
        top_projects,
    }
}

pub fn list_sessions(
    vault_root: &Path,
    project: Option<&str>,
    agent: Option<&str>,
    date_from: Option<&str>,
    date_to: Option<&str>,
    limit: usize,
) -> Vec<SessionMeta> {
    list_sessions_with_options(vault_root, project, agent, date_from, date_to, limit, false)
}

pub fn list_sessions_with_options(
    vault_root: &Path,
    project: Option<&str>,
    agent: Option<&str>,
    date_from: Option<&str>,
    date_to: Option<&str>,
    limit: usize,
    include_archives: bool,
) -> Vec<SessionMeta> {
    list_sessions_with_folder(
        vault_root,
        project,
        agent,
        date_from,
        date_to,
        limit,
        include_archives,
        None,
    )
}

pub fn list_sessions_with_folder(
    vault_root: &Path,
    project: Option<&str>,
    agent: Option<&str>,
    date_from: Option<&str>,
    date_to: Option<&str>,
    limit: usize,
    include_archives: bool,
    folder: Option<&str>,
) -> Vec<SessionMeta> {
    let cap = if limit == 0 { 20 } else { limit.min(200) };
    let all = match folder.map(str::trim).filter(|s| !s.is_empty()) {
        Some(f) => scan_folder_fs(vault_root, f),
        None => load_all_sessions(vault_root, include_archives),
    };
    let mut seen: HashSet<(String, String, String)> = HashSet::new();
    all.into_iter()
        .filter(|s| {
            matches_project_filter(&s.project, project)
                && matches_filter(&s.agent, agent)
                && matches_date_range(&s.date, date_from, date_to)
                && seen.insert((
                    normalize_tr(&s.project),
                    s.date.clone(),
                    dedup_title_key(&s.title),
                ))
        })
        .take(cap)
        .collect()
}
