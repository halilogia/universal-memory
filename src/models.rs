use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionMeta {
    pub title: String,
    pub project: String,
    pub agent: String,
    pub date: String,
    #[serde(default)]
    pub time: String,
    #[serde(default)]
    pub session_id: String,
    pub path: String,
    #[serde(default)]
    pub msg_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct SearchSnippet {
    pub line: usize,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub speaker: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SearchHit {
    pub title: String,
    pub project: String,
    pub agent: String,
    pub date: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub session_id: String,
    pub path: String,
    pub score: usize,
    pub snippets: Vec<SearchSnippet>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionContent {
    pub path: String,
    pub start_line: usize,
    pub end_line: usize,
    pub total_lines: usize,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub available_files: Vec<String>,
    pub content: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectSummary {
    pub project: String,
    pub session_count: usize,
    pub latest_date: String,
    pub sample_titles: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortOrder {
    #[default]
    Relevance,
    TimeDesc,
    TimeAsc,
}

impl SortOrder {
    pub fn from_str_opt(s: Option<&str>) -> Self {
        match s.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("time_desc") => Self::TimeDesc,
            Some("time_asc") => Self::TimeAsc,
            _ => Self::Relevance,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SearchOptions<'a> {
    pub project: Option<&'a str>,
    pub agent: Option<&'a str>,
    pub date_from: Option<&'a str>,
    pub date_to: Option<&'a str>,
    pub limit: usize,
    pub include_archives: bool,
    pub speaker: Option<&'a str>,
    pub folder: Option<&'a str>,
    pub exclude_logs: bool,
    pub order_by: SortOrder,
    pub surround: usize,
    pub highlight: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct VaultOverview {
    pub total_sessions: usize,
    pub total_projects: usize,
    pub earliest_date: String,
    pub latest_date: String,
    pub agents: Vec<(String, usize)>,
    pub top_projects: Vec<ProjectSummary>,
}
