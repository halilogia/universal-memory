use crate::models::{SearchHit, SearchOptions, SearchSnippet, SortOrder};
use crate::vault::{
    get_session_with_file, list_sessions_with_folder, resolve_vault_root,
    search_sessions_with_options_ext, vault_overview,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{self, BufRead, BufWriter, Write};
use std::path::Path;

#[derive(Debug, Deserialize)]
struct JsonRpcRequest {
    #[allow(dead_code)]
    jsonrpc: Option<String>,
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(Debug, Serialize)]
struct JsonRpcResponse {
    jsonrpc: &'static str,
    id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<JsonRpcError>,
}

#[derive(Debug, Serialize)]
struct JsonRpcError {
    code: i64,
    message: String,
}

fn tool_definitions() -> Value {
    json!({
        "tools": [
            {
                "name": "memory_search",
                "description": "Search archived AI chat sessions in the SecondBrain Obsidian vault by query, with optional project and agent filters.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "query": {
                            "type": "string",
                            "description": "Search keywords, \"quoted exact phrases\", and | OR groups. Include Turkish & English synonyms with | (e.g. \"(auth | kimlik | login) (timeout | zaman asimi)\")"
                        },
                        "project": {
                            "type": "string",
                            "description": "Optional project name filter (case-, '-'/'_', and Turkish-character-insensitive substring)"
                        },
                        "agent": {
                            "type": "string",
                            "description": "Optional agent filter (e.g. Claude Code, Antigravity, Codex)"
                        },
                        "date_from": {
                            "type": "string",
                            "description": "Optional start date inclusive (YYYY-MM-DD)"
                        },
                        "date_to": {
                            "type": "string",
                            "description": "Optional end date inclusive (YYYY-MM-DD)"
                        },
                        "limit": {
                            "type": "integer",
                            "description": "Maximum results to return (default 10)",
                            "minimum": 1,
                            "maximum": 100
                        },
                        "speaker": {
                            "type": "string",
                            "description": "Optional speaker filter (e.g. KULLANICI, CLAUDE, ANTIGRAVITY, CODEX, LOG)"
                        },
                        "folder": {
                            "type": "string",
                            "description": "Optional vault-relative folder path to scan directly (e.g. 'projects/my-app')"
                        },
                        "exclude_logs": {
                            "type": "boolean",
                            "description": "Exclude collapsible > [!NOTE]- tool/command/git log blocks and log.md from search (default false)",
                            "default": false
                        },
                        "order_by": {
                            "type": "string",
                            "enum": ["relevance", "time_desc", "time_asc"],
                            "description": "Sort order: 'relevance' (default), 'time_desc' (newest first), or 'time_asc' (oldest first)",
                            "default": "relevance"
                        },
                        "surround": {
                            "type": "integer",
                            "description": "Extra context lines before and after each matched line in snippets (default 0 uses +-1 line)",
                            "minimum": 0,
                            "maximum": 20,
                            "default": 0
                        },
                        "verbose": {
                            "type": "boolean",
                            "description": "If true, return pretty-printed JSON with all fields including score; default false returns compact token-lean JSON",
                            "default": false
                        },
                        "highlight": {
                            "type": "boolean",
                            "description": "If true, wrap matched terms in ==...== inside snippet text (default false)",
                            "default": false
                        }
                    },
                    "required": ["query"]
                }
            },
            {
                "name": "memory_get",
                "description": "Read an archived session markdown file by vault-relative path or session_id, with optional 1-indexed line range.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": {
                            "type": "string",
                            "description": "Vault-relative path to the session .md file"
                        },
                        "session_id": {
                            "type": "string",
                            "description": "Short session ID (e.g. eb12a3e5)"
                        },
                        "file": {
                            "type": "string",
                            "description": "Optional sibling filename in the same session folder (e.g. '2026-11-26.md' or 'log.md')"
                        },
                        "start_line": {
                            "type": "integer",
                            "description": "1-indexed start line (default 1)",
                            "minimum": 1
                        },
                        "end_line": {
                            "type": "integer",
                            "description": "1-indexed inclusive end line (capped at 400 lines per call)",
                            "minimum": 1
                        }
                    }
                }
            },
            {
                "name": "memory_list_sessions",
                "description": "List recent archived AI chat sessions from sessions.json or the vault filesystem.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "project": {
                            "type": "string",
                            "description": "Optional project filter (case-, '-'/'_', and Turkish-character-insensitive substring)"
                        },
                        "agent": {
                            "type": "string",
                            "description": "Optional agent filter"
                        },
                        "date_from": {
                            "type": "string",
                            "description": "Optional start date inclusive (YYYY-MM-DD)"
                        },
                        "date_to": {
                            "type": "string",
                            "description": "Optional end date inclusive (YYYY-MM-DD)"
                        },
                        "limit": {
                            "type": "integer",
                            "description": "Maximum sessions to return (default 20)",
                            "minimum": 1,
                            "maximum": 200
                        },
                        "folder": {
                            "type": "string",
                            "description": "Optional vault-relative folder path to scan directly"
                        }
                    }
                }
            },
            {
                "name": "memory_overview",
                "description": "Return a compact overview of the SecondBrain vault: total sessions, date span, agent counts, and top projects with sample titles.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "max_projects": {
                            "type": "integer",
                            "description": "Maximum projects to include in top_projects (default 40)",
                            "minimum": 1,
                            "maximum": 200
                        }
                    }
                }
            }
        ]
    })
}

#[derive(Serialize)]
struct CompactSearchHit<'a> {
    title: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    project: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    agent: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    date: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    session_id: &'a str,
    path: &'a str,
    snippets: &'a [SearchSnippet],
}

fn format_search_hits(hits: &[SearchHit], verbose: bool) -> String {
    if verbose {
        return serde_json::to_string_pretty(hits).unwrap_or_else(|_| "[]".to_string());
    }
    let compact: Vec<CompactSearchHit<'_>> = hits
        .iter()
        .map(|h| CompactSearchHit {
            title: &h.title,
            project: &h.project,
            agent: &h.agent,
            date: &h.date,
            session_id: &h.session_id,
            path: &h.path,
            snippets: &h.snippets,
        })
        .collect();
    serde_json::to_string(&compact).unwrap_or_else(|_| "[]".to_string())
}

fn handle_tool_call(vault_root: &Path, params: &Value) -> Value {
    let name = params.get("name").and_then(Value::as_str).unwrap_or("");
    let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));

    match name {
        "memory_search" => {
            let query = args.get("query").and_then(Value::as_str).unwrap_or("");
            if query.trim().is_empty() {
                return json!({
                    "content": [{ "type": "text", "text": "Error: 'query' must not be empty." }],
                    "isError": true
                });
            }
            let project = args.get("project").and_then(Value::as_str);
            let agent = args.get("agent").and_then(Value::as_str);
            let date_from = args.get("date_from").and_then(Value::as_str);
            let date_to = args.get("date_to").and_then(Value::as_str);
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(10) as usize;
            let speaker = args.get("speaker").and_then(Value::as_str);
            let folder = args.get("folder").and_then(Value::as_str);
            let exclude_logs = args.get("exclude_logs").and_then(Value::as_bool).unwrap_or(false);
            let order_by = SortOrder::from_str_opt(args.get("order_by").and_then(Value::as_str));
            let surround = args
                .get("surround")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize;
            let verbose = args.get("verbose").and_then(Value::as_bool).unwrap_or(false);
            let highlight = args.get("highlight").and_then(Value::as_bool).unwrap_or(false);

            let opts = SearchOptions {
                project,
                agent,
                date_from,
                date_to,
                limit,
                include_archives: false,
                speaker,
                folder,
                exclude_logs,
                order_by,
                surround,
                highlight,
            };
            let hits = search_sessions_with_options_ext(vault_root, query, &opts);
            let payload = format_search_hits(&hits, verbose);
            json!({
                "content": [{ "type": "text", "text": payload }]
            })
        }
        "memory_get" => {
            let path = args.get("path").and_then(Value::as_str);
            let session_id = args.get("session_id").and_then(Value::as_str);
            let file = args.get("file").and_then(Value::as_str);
            let start_line = args.get("start_line").and_then(Value::as_u64).map(|v| v as usize);
            let end_line = args.get("end_line").and_then(Value::as_u64).map(|v| v as usize);

            match get_session_with_file(vault_root, path, session_id, file, start_line, end_line) {
                Ok(content) => {
                    let payload = serde_json::to_string_pretty(&content).unwrap_or_default();
                    json!({
                        "content": [{ "type": "text", "text": payload }]
                    })
                }
                Err(err) => json!({
                    "content": [{ "type": "text", "text": format!("Error: {err}") }],
                    "isError": true
                }),
            }
        }
        "memory_list_sessions" => {
            let project = args.get("project").and_then(Value::as_str);
            let agent = args.get("agent").and_then(Value::as_str);
            let date_from = args.get("date_from").and_then(Value::as_str);
            let date_to = args.get("date_to").and_then(Value::as_str);
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(20) as usize;
            let folder = args.get("folder").and_then(Value::as_str);

            let sessions = list_sessions_with_folder(
                vault_root,
                project,
                agent,
                date_from,
                date_to,
                limit,
                false,
                folder,
            );
            let payload = serde_json::to_string_pretty(&sessions).unwrap_or_else(|_| "[]".to_string());
            json!({
                "content": [{ "type": "text", "text": payload }]
            })
        }
        "memory_overview" => {
            let max_projects = args.get("max_projects").and_then(Value::as_u64).unwrap_or(40) as usize;

            let overview = vault_overview(vault_root, false, max_projects);
            let payload = serde_json::to_string_pretty(&overview).unwrap_or_else(|_| "{}".to_string());
            json!({
                "content": [{ "type": "text", "text": payload }]
            })
        }
        _ => json!({
            "content": [{ "type": "text", "text": format!("Unknown tool: {name}") }],
            "isError": true
        }),
    }
}

pub fn handle_message(vault_root: &Path, line: &str) -> Option<String> {
    let req: JsonRpcRequest = match serde_json::from_str(line) {
        Ok(r) => r,
        Err(err) => {
            let resp = JsonRpcResponse {
                jsonrpc: "2.0",
                id: Value::Null,
                result: None,
                error: Some(JsonRpcError {
                    code: -32700,
                    message: format!("Parse error: {err}"),
                }),
            };
            return serde_json::to_string(&resp).ok();
        }
    };

    // Notifications (no id, null id, or notifications/*) require no response
    if req.method == "notifications/initialized" || req.method.starts_with("notifications/") {
        return None;
    }
    let id = match req.id {
        Some(Value::Null) | None => return None,
        Some(id) => id,
    };

    let resp = match req.method.as_str() {
        "initialize" => JsonRpcResponse {
            jsonrpc: "2.0",
            id,
            result: Some(json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {
                    "tools": {}
                },
                "serverInfo": {
                    "name": "universal-memory",
                    "version": env!("CARGO_PKG_VERSION")
                }
            })),
            error: None,
        },
        "ping" => JsonRpcResponse {
            jsonrpc: "2.0",
            id,
            result: Some(json!({})),
            error: None,
        },
        "tools/list" => JsonRpcResponse {
            jsonrpc: "2.0",
            id,
            result: Some(tool_definitions()),
            error: None,
        },
        "tools/call" => JsonRpcResponse {
            jsonrpc: "2.0",
            id,
            result: Some(handle_tool_call(vault_root, &req.params)),
            error: None,
        },
        other => JsonRpcResponse {
            jsonrpc: "2.0",
            id,
            result: None,
            error: Some(JsonRpcError {
                code: -32601,
                message: format!("Method not found: {other}"),
            }),
        },
    };

    serde_json::to_string(&resp).ok()
}

pub fn run_stdio() -> io::Result<()> {
    crate::search::enable_sync_cache();
    let vault_root = resolve_vault_root();
    eprintln!("[universal-memory] MCP server starting, vault={}", vault_root.display());

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = io::BufReader::new(stdin.lock());
    let mut writer = BufWriter::new(stdout.lock());
    let mut line = String::new();

    loop {
        line.clear();
        let bytes = reader.read_line(&mut line)?;
        if bytes == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(reply) = handle_message(&vault_root, trimmed) {
            writeln!(writer, "{reply}")?;
            writer.flush()?;
        }
    }

    Ok(())
}
