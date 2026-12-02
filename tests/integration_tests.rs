use serde_json::Value;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};
use universal_memory::index::VaultIndex;
use universal_memory::mcp::handle_message;
use universal_memory::vault::{
    get_session, get_session_with_file, list_sessions, list_sessions_with_folder,
    list_sessions_with_options, normalize_tr, search_sessions,
    search_sessions_advanced, search_sessions_with_exclude_logs, search_sessions_with_folder,
    search_sessions_with_options, vault_overview, MAX_GET_LINES,
};

struct TempVault {
    root: PathBuf,
}

impl TempVault {
    fn new(prefix: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("um_test_{prefix}_{nanos}"));
        fs::create_dir_all(&root).unwrap();
        Self { root }
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let p = self.root.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&p, content).unwrap();
        p
    }
}

impl Drop for TempVault {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn setup_sample_vault(prefix: &str) -> TempVault {
    let vault = TempVault::new(prefix);
    vault.write(
        "projects/Alpha/sessions/2026-11/[2026-11-25]_Rust_MCP_Setup_[aaaa1111]/2026-11-25.md",
        "# Rust MCP Setup\nLine 2: configuring stdio jsonrpc server\nLine 3: memory_search tool works\n",
    );
    vault.write(
        "projects/Beta/sessions/2026-11/[2026-11-26]_Python_Cleanup_[bbbb2222]/2026-11-26.md",
        "# Python Cleanup\nLine 2: fixed path traversal\nLine 3: rust mentioned once in passing\n",
    );
    vault.write(
        ".obsidian/plugins/ai-cockpit/sessions.json",
        r#"[
  {
    "project": "Beta",
    "folder": "[2026-11-26]_Python_Cleanup_[bbbb2222]",
    "date": "2026-11-26",
    "time": "14:00:00",
    "title": "Python Cleanup",
    "agent": "Claude Code",
    "msg_count": 12,
    "rel_path": "projects/Beta/sessions/2026-11/[2026-11-26]_Python_Cleanup_[bbbb2222]",
    "chat_file": "2026-11-26.md"
  },
  {
    "project": "Alpha",
    "folder": "[2026-11-25]_Rust_MCP_Setup_[aaaa1111]",
    "date": "2026-11-25",
    "time": "10:00:00",
    "title": "Rust MCP Setup",
    "agent": "Antigravity",
    "msg_count": 8,
    "rel_path": "projects/Alpha/sessions/2026-11/[2026-11-25]_Rust_MCP_Setup_[aaaa1111]",
    "chat_file": "2026-11-25.md"
  }
]"#,
    );
    vault
}

#[test]
fn test_memory_get_rejects_path_traversal_and_outside_paths() {
    let vault = setup_sample_vault("traversal");
    let outside = TempVault::new("outside");
    let secret = outside.write("secret.md", "top secret");

    let err1 = get_session(&vault.root, Some("../../etc/passwd"), None, None, None).unwrap_err();
    assert!(err1.contains("traversal"), "unexpected err: {err1}");

    let err2 = get_session(&vault.root, Some("projects\\..\\..\\secret.md"), None, None, None).unwrap_err();
    assert!(err2.contains("traversal"), "unexpected err: {err2}");

    let err3 = get_session(&vault.root, Some(secret.to_str().unwrap()), None, None, None).unwrap_err();
    assert!(err3.contains("outside vault"), "unexpected err: {err3}");
}

#[test]
fn test_memory_get_by_path_session_id_and_line_limits() {
    let vault = setup_sample_vault("get");
    let mut big_lines = Vec::new();
    for i in 1..=450 {
        big_lines.push(format!("Line {i}"));
    }
    vault.write(
        "projects/Alpha/sessions/2026-11/[2026-11-25]_Rust_MCP_Setup_[aaaa1111]/2026-11-25.md",
        &big_lines.join("\n"),
    );

    let res = get_session(&vault.root, None, Some("aaaa1111"), Some(10), Some(12)).unwrap();
    assert_eq!(res.start_line, 10);
    assert_eq!(res.end_line, 12);
    assert_eq!(res.total_lines, 450);
    assert!(!res.truncated);
    assert_eq!(res.content, "Line 10\nLine 11\nLine 12");

    // Verify line cap
    let capped = get_session(&vault.root, Some(&res.path), None, Some(1), Some(450)).unwrap();
    assert_eq!(capped.start_line, 1);
    assert_eq!(capped.end_line, MAX_GET_LINES);
    assert!(capped.truncated);
}

#[test]
fn test_search_ranking_and_filtering() {
    let vault = setup_sample_vault("search");

    // "rust" appears in Alpha's title + body, and only once in Beta's body -> Alpha must rank #1
    let hits = search_sessions(&vault.root, "rust", None, None, None, None, 10);
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].project, "Alpha");
    assert!(hits[0].score > hits[1].score);
    assert!(!hits[0].snippets.is_empty());

    // Filter by project and agent
    let filtered = search_sessions(&vault.root, "rust", Some("Beta"), Some("Claude"), None, None, 10);
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].project, "Beta");
}

#[test]
fn test_list_sessions_from_index_and_fs_fallback() {
    let vault = setup_sample_vault("list");
    let indexed = list_sessions(&vault.root, None, None, None, None, 20);
    assert_eq!(indexed.len(), 2);
    assert_eq!(indexed[0].date, "2026-11-26");

    // Remove sessions.json to test FS fallback
    let idx_file = vault.root.join(".obsidian/plugins/ai-cockpit/sessions.json");
    fs::remove_file(idx_file).unwrap();
    let scanned = list_sessions(&vault.root, Some("Alpha"), None, None, None, 20);
    assert_eq!(scanned.len(), 1);
    assert_eq!(scanned[0].session_id, "aaaa1111");
}

#[test]
fn test_mcp_stdio_protocol_smoke() {
    let vault = setup_sample_vault("mcp_smoke");
    let bin = env!("CARGO_BIN_EXE_universal-memory");
    assert!(Path::new(bin).exists(), "binary missing at {bin}");

    let mut child = Command::new(bin)
        .env("UNIVERSAL_MEMORY_VAULT", &vault.root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn universal-memory binary");

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);

    let send = |stdin: &mut std::process::ChildStdin, msg: &str| {
        writeln!(stdin, "{msg}").unwrap();
        stdin.flush().unwrap();
    };
    let recv = |reader: &mut BufReader<std::process::ChildStdout>| -> Value {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).expect("invalid json-rpc response")
    };

    // 1. initialize
    send(&mut stdin, r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#);
    let init_resp = recv(&mut reader);
    assert_eq!(init_resp["id"], 1);
    assert_eq!(init_resp["result"]["serverInfo"]["name"], "universal-memory");

    // 2. notifications/initialized (must not emit a response)
    send(&mut stdin, r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);

    // 3. tools/list
    send(&mut stdin, r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#);
    let list_resp = recv(&mut reader);
    assert_eq!(list_resp["id"], 2);
    let tools = list_resp["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 4);

    // 4. tools/call memory_search
    send(
        &mut stdin,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"memory_search","arguments":{"query":"jsonrpc"}}}"#,
    );
    let search_resp = recv(&mut reader);
    assert_eq!(search_resp["id"], 3);
    let search_text = search_resp["result"]["content"][0]["text"].as_str().unwrap();
    assert!(search_text.contains("Rust MCP Setup"));

    // 5. tools/call memory_get with traversal (must return isError: true)
    send(
        &mut stdin,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"memory_get","arguments":{"path":"../../secret.md"}}}"#,
    );
    let err_resp = recv(&mut reader);
    assert_eq!(err_resp["id"], 4);
    assert_eq!(err_resp["result"]["isError"], true);

    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success());
}

#[test]
fn test_turkish_normalization_and_inflection_search() {
    assert_eq!(normalize_tr("İSTANBUL Şehir Öğrenci Çığ"), "istanbul sehir ogrenci cig");

    let vault = TempVault::new("tr_norm");
    vault.write(
        "projects/TrProj/sessions/2026-11/[2026-11-26]_Ayar_[cccc3333]/2026-11-26.md",
        "## ◈ KULLANICI [10:00:00]\nMerhaba ekip\nYeni kullanıcı profili oluşturduk ve kaydettik.\nSonraki adım test.",
    );

    let hits = search_sessions(&vault.root, "profil oluşturma", None, None, None, None, 10);
    assert_eq!(hits.len(), 1);
    assert!(!hits[0].snippets.is_empty());
    let snip = &hits[0].snippets[0];
    assert_eq!(snip.speaker, "KULLANICI");
    assert!(snip.text.contains("Merhaba ekip"), "missing before-context: {}", snip.text);
    assert!(snip.text.contains("profili oluşturduk"), "missing matched line: {}", snip.text);
    assert!(snip.text.contains("Sonraki adım test."), "missing after-context: {}", snip.text);
}

#[test]
fn test_multi_term_and_speaker_weighting_boost() {
    let vault = TempVault::new("multi_term");
    // Session A: only 1 term ("rust"), repeated, inside a thinking block
    vault.write(
        "projects/P1/sessions/2026-11/[2026-11-25]_OnlyOne_[dddd4444]/2026-11-25.md",
        "## ✦ ANTIGRAVITY [10:00:00]\n> [!NOTE]- Düşünme Süreci\n> rust rust rust\n> rust again",
    );
    // Session B: BOTH terms ("rust" + "güvenlik") in actual assistant message
    vault.write(
        "projects/P2/sessions/2026-11/[2026-11-26]_BothTerms_[eeee5555]/2026-11-26.md",
        "## ◈ CLAUDE [11:00:00]\nRust güvenlik kontrolü tamamlandı.",
    );

    let hits = search_sessions(&vault.root, "rust güvenlik", None, None, None, None, 10);
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].project, "P2", "all-terms + speaker match should rank #1");
    assert!(hits[0].score > hits[1].score);
    assert_eq!(hits[0].snippets[0].speaker, "CLAUDE");
}

#[test]
fn test_date_range_filtering() {
    let vault = setup_sample_vault("date_range");
    // Alpha is 2026-11-25, Beta is 2026-11-26
    let list_only_26 = list_sessions(&vault.root, None, None, Some("2026-11-26"), Some("2026-11-26"), 20);
    assert_eq!(list_only_26.len(), 1);
    assert_eq!(list_only_26[0].project, "Beta");

    let search_only_25 = search_sessions(&vault.root, "rust", None, None, Some("2026-11-25"), Some("2026-11-25"), 10);
    assert_eq!(search_only_25.len(), 1);
    assert_eq!(search_only_25[0].project, "Alpha");
}

#[test]
fn test_or_group_synonym_queries() {
    let vault = TempVault::new("or_group");
    vault.write(
        "projects/Auth/sessions/2026-11/[2026-11-26]_Auth_[ffff6666]/2026-11-26.md",
        "## ◈ KULLANICI [10:00:00]\nImplement login auth flow with JWT.",
    );

    let hits = search_sessions(&vault.root, "giris ekrani | login auth", None, None, None, None, 10);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].project, "Auth");
    assert!(hits[0].snippets[0].text.contains("login auth"));
}

#[test]
fn test_sibling_log_md_indexing() {
    let vault = TempVault::new("sibling_log");
    vault.write(
        "projects/Tools/sessions/2026-11/[2026-11-26]_Build_[gggg7777]/2026-11-26.md",
        "## ◈ KULLANICI [10:00:00]\nDerleme tamamlandi.",
    );
    vault.write(
        "projects/Tools/sessions/2026-11/[2026-11-26]_Build_[gggg7777]/log.md",
        "## Commands\n```bash\ncargo build --release\n```\nTouched: src/vault_resolver.rs",
    );

    let hits = search_sessions(&vault.root, "vault_resolver.rs", None, None, None, None, 10);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].project, "Tools");
    assert_eq!(hits[0].snippets[0].speaker, "LOG");
    assert!(hits[0].snippets[0].text.contains("vault_resolver.rs"));
}

#[test]
fn test_cache_invalidation_on_file_change() {
    let vault = TempVault::new("cache_inv");
    let session_rel = "projects/Cache/sessions/2026-11/[2026-11-26]_Cache_[hhhh8888]/2026-11-26.md";
    vault.write(session_rel, "## ◈ KULLANICI [10:00:00]\nalphaunique");

    let h1 = search_sessions(&vault.root, "alphaunique", None, None, None, None, 10);
    assert_eq!(h1.len(), 1);
    let h_miss = search_sessions(&vault.root, "omegachanged", None, None, None, None, 10);
    assert_eq!(h_miss.len(), 0);

    // Modify file content (and length) -> cache must invalidate automatically
    vault.write(
        session_rel,
        "## ◈ KULLANICI [10:00:00]\nalphaunique and omegachanged added",
    );
    let h2 = search_sessions(&vault.root, "omegachanged", None, None, None, None, 10);
    assert_eq!(h2.len(), 1);
}

#[test]
fn test_disk_merge_finds_new_session_not_in_sessions_json() {
    let vault = setup_sample_vault("disk_merge");
    vault.write(
        "projects/NewProj/sessions/2026-11/[2026-11-26]_Fresh_[new1111]/2026-11-26.md",
        "## ◈ KULLANICI [15:00:00]\nFresh disk merge session unique_merge_token\n",
    );

    let listed = list_sessions(&vault.root, None, None, None, None, 20);
    assert_eq!(listed.len(), 3, "expected 2 indexed + 1 new on-disk session");

    let new_sess = listed
        .iter()
        .find(|s| s.session_id == "new1111")
        .expect("new session not found in list_sessions");
    assert_eq!(new_sess.project, "NewProj");

    let beta = listed
        .iter()
        .find(|s| s.session_id == "bbbb2222")
        .expect("indexed Beta session missing");
    assert_eq!(beta.agent, "Claude Code");
    assert_eq!(beta.msg_count, 12);

    let alpha = listed
        .iter()
        .find(|s| s.session_id == "aaaa1111")
        .expect("indexed Alpha session missing");
    assert_eq!(alpha.agent, "Antigravity");
    assert_eq!(alpha.msg_count, 8);

    let hits = search_sessions(&vault.root, "unique_merge_token", None, None, None, None, 10);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].project, "NewProj");
}

#[test]
fn test_project_filter_hyphen_underscore_and_turkish() {
    let vault = TempVault::new("proj_filter_tr");
    vault.write(
        "projects/PixelVFX_Arena_Şehir/sessions/2026-11/[2026-11-26]_Arena_[pxl1234]/2026-11-26.md",
        "## ◈ KULLANICI [10:00:00]\nArena shader pipeline test",
    );

    let listed = list_sessions(&vault.root, Some("pixelvfx-arena-sehir"), None, None, None, 20);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].project, "PixelVFX_Arena_Şehir");

    let hits = search_sessions(
        &vault.root,
        "shader",
        Some("pixelvfx-arena-sehir"),
        None,
        None,
        None,
        10,
    );
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].project, "PixelVFX_Arena_Şehir");
}

#[test]
fn test_multiday_session_scans_all_date_files_without_duplicating_session() {
    let vault = TempVault::new("multiday");
    vault.write(
        "projects/MultiDay/sessions/2026-11/[2026-11-25]_Midnight_[mid2222]/2026-11-25.md",
        "## ◈ KULLANICI [23:55:00]\nFirst day content",
    );
    vault.write(
        "projects/MultiDay/sessions/2026-11/[2026-11-25]_Midnight_[mid2222]/2026-11-26.md",
        "## ✦ CLAUDE [00:05:00]\nSecond day rollover_keyword_xyz",
    );
    vault.write(
        ".obsidian/plugins/ai-cockpit/sessions.json",
        r#"[
  {
    "project": "MultiDay",
    "folder": "[2026-11-25]_Midnight_[mid2222]",
    "date": "2026-11-25",
    "time": "23:55:00",
    "title": "Midnight",
    "agent": "Claude Code",
    "msg_count": 2,
    "rel_path": "projects/MultiDay/sessions/2026-11/[2026-11-25]_Midnight_[mid2222]",
    "chat_file": "2026-11-25.md"
  }
]"#,
    );

    let listed = list_sessions(&vault.root, None, None, None, None, 20);
    assert_eq!(listed.len(), 1, "multiday folder must not duplicate session");
    assert_eq!(listed[0].session_id, "mid2222");

    let hits = search_sessions(&vault.root, "rollover_keyword_xyz", None, None, None, None, 10);
    assert_eq!(hits.len(), 1);
    assert!(!hits[0].snippets.is_empty());
    assert_eq!(hits[0].snippets[0].file.as_deref(), Some("2026-11-26.md"));
    assert_eq!(hits[0].snippets[0].speaker, "CLAUDE");
}

#[test]
fn test_include_archives_default_off_and_opt_in() {
    let vault = TempVault::new("archives");
    vault.write(
        "archives/analysis_kayitlari/OldProj/[2026-10-27]_Legacy.md",
        "## ◈ KULLANICI [09:00:00]\nLegacy archived_unique_token_999",
    );
    vault.write(
        "projects/NewProj/sessions/2026-11/[2026-11-27]_Current_[cur11111]/2026-11-27.md",
        "## ◈ KULLANICI [09:00:00]\nCurrent proj_only_xyz_111",
    );

    assert_eq!(list_sessions(&vault.root, None, None, None, None, 20).len(), 1);
    assert!(
        search_sessions(&vault.root, "archived_unique_token_999", None, None, None, None, 10)
            .is_empty()
    );

    // Even when include_archives=true is passed, archives/ is excluded (projects-only policy).
    let listed = list_sessions_with_options(&vault.root, None, None, None, None, 20, true);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].project, "NewProj");

    let hits = search_sessions_with_options(
        &vault.root,
        "archived_unique_token_999",
        None,
        None,
        None,
        None,
        10,
        true,
    );
    assert!(hits.is_empty());
}

#[test]
fn test_memory_get_with_sibling_file_and_available_files() {
    let vault = TempVault::new("sibling_files");
    vault.write(
        "projects/MultiDay/sessions/2026-11/[2026-11-25]_Multi_[multi999]/2026-11-25.md",
        "# Day 1\nFirst day notes\n",
    );
    vault.write(
        "projects/MultiDay/sessions/2026-11/[2026-11-25]_Multi_[multi999]/2026-11-26.md",
        "# Day 2\nSecond day sibling content\n",
    );
    vault.write(
        "projects/MultiDay/sessions/2026-11/[2026-11-25]_Multi_[multi999]/log.md",
        "# Session Log\nBuild log entry\n",
    );

    let day2 = get_session_with_file(
        &vault.root,
        None,
        Some("multi999"),
        Some("2026-11-26.md"),
        None,
        None,
    )
    .expect("should read sibling 2026-11-26.md");
    assert!(day2.content.contains("Second day sibling content"));
    assert_eq!(
        day2.available_files,
        vec![
            "2026-11-25.md".to_string(),
            "2026-11-26.md".to_string(),
            "log.md".to_string(),
        ]
    );

    let log = get_session_with_file(
        &vault.root,
        None,
        Some("multi999"),
        Some("log.md"),
        None,
        None,
    )
    .expect("should read sibling log.md");
    assert!(log.content.contains("Build log entry"));

    let err = get_session_with_file(
        &vault.root,
        None,
        Some("multi999"),
        Some("../secret.md"),
        None,
        None,
    )
    .unwrap_err();
    assert!(!err.is_empty());
}

#[test]
fn test_quoted_exact_phrase_search() {
    let vault = TempVault::new("exact_phrase");
    vault.write(
        "projects/ProjA/sessions/2026-11/[2026-11-25]_Exact_[exac1111]/2026-11-25.md",
        "## ◈ KULLANICI [10:00:00]\nSetting up a rust mcp server today\n",
    );
    vault.write(
        "projects/ProjB/sessions/2026-11/[2026-11-26]_Split_[splt2222]/2026-11-26.md",
        "## ◈ KULLANICI [11:00:00]\nFirst we learn rust\nThen we configure mcp separately\n",
    );

    let hits = search_sessions(&vault.root, "\"rust mcp\"", None, None, None, None, 10);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].session_id, "exac1111");
}

#[test]
fn test_stopword_filtering_in_natural_queries() {
    let vault = TempVault::new("stopwords");
    vault.write(
        "projects/ProjA/sessions/2026-11/[2026-11-25]_Cache_[cach1111]/2026-11-25.md",
        "## ◈ KULLANICI [10:00:00]\nUsing rust with an in-memory cache layer\n",
    );
    vault.write(
        "projects/ProjB/sessions/2026-11/[2026-11-26]_Filler_[fill2222]/2026-11-26.md",
        "## ◈ KULLANICI [11:00:00]\nBu konu ile ilgili nasil bir yol izlemeliyiz\n",
    );

    let hits = search_sessions(
        &vault.root,
        "rust ile cache nasil",
        None,
        None,
        None,
        None,
        10,
    );
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].session_id, "cach1111");
}

#[test]
fn test_speaker_filter_in_rust_and_mcp() {
    let vault = TempVault::new("speaker_filter");
    vault.write(
        "projects/SpeakerProj/sessions/2026-11/[2026-11-25]_Speaker_[spkr1111]/2026-11-25.md",
        "## ◈ KULLANICI [10:00:00]\nPlease check deploy config\n\n## ✦ CLAUDE [10:01:00]\nRunning database migration now\n",
    );

    let user_hits = search_sessions_advanced(
        &vault.root,
        "deploy config",
        None,
        None,
        None,
        None,
        10,
        false,
        Some("KULLANICI"),
    );
    assert_eq!(user_hits.len(), 1);
    assert_eq!(user_hits[0].session_id, "spkr1111");

    let user_miss = search_sessions_advanced(
        &vault.root,
        "database migration",
        None,
        None,
        None,
        None,
        10,
        false,
        Some("KULLANICI"),
    );
    assert_eq!(user_miss.len(), 0);

    // Verify via MCP stdio JSON-RPC tools/call memory_search with speaker: "CLAUDE"
    let bin = env!("CARGO_BIN_EXE_universal-memory");
    let mut child = Command::new(bin)
        .env("UNIVERSAL_MEMORY_VAULT", &vault.root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn universal-memory binary");

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);

    let send = |stdin: &mut std::process::ChildStdin, msg: &str| {
        writeln!(stdin, "{msg}").unwrap();
        stdin.flush().unwrap();
    };
    let recv = |reader: &mut BufReader<std::process::ChildStdout>| -> Value {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).expect("invalid json-rpc response")
    };

    send(&mut stdin, r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#);
    let _ = recv(&mut reader);
    send(&mut stdin, r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);

    send(
        &mut stdin,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"memory_search","arguments":{"query":"database migration","speaker":"CLAUDE"}}}"#,
    );
    let resp_hit = recv(&mut reader);
    assert_eq!(resp_hit["id"], 2);
    let hit_text = resp_hit["result"]["content"][0]["text"].as_str().unwrap();
    let hit_json: Value = serde_json::from_str(hit_text).expect("valid search json");
    assert_eq!(
        hit_json.as_array().expect("search array").len(),
        1,
        "expected 1 hit for CLAUDE database migration: {hit_text}"
    );

    send(
        &mut stdin,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"memory_search","arguments":{"query":"deploy config","speaker":"CLAUDE"}}}"#,
    );
    let resp_miss = recv(&mut reader);
    assert_eq!(resp_miss["id"], 3);
    let miss_text = resp_miss["result"]["content"][0]["text"].as_str().unwrap();
    let miss_json: Value = serde_json::from_str(miss_text).expect("valid search json");
    assert_eq!(
        miss_json.as_array().expect("search array").len(),
        0,
        "expected 0 hits for CLAUDE deploy config: {miss_text}"
    );

    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success());
}

#[test]
fn test_vault_notes_genel_tercihler_and_docs_indexed() {
    let vault = TempVault::new("vault_notes");
    vault.write(
        "Genel_Tercihler/CONVENTION-SADE-20261103.md",
        "# Sade Tasarim Tercihi\nArayuzde gereksiz metin olmasin.\n",
    );
    vault.write(
        "Docs/arch.md",
        "# Architecture Notes\nZero-copy cache design.\n",
    );

    let hits = search_sessions(&vault.root, "Sade Tasarim", None, None, None, None, 10);
    assert!(hits.is_empty(), "non-projects top-level notes must be excluded by default");

    let listed = list_sessions(&vault.root, Some("Genel_Tercihler"), None, None, None, 20);
    assert!(listed.is_empty(), "list_sessions must only scan projects/");

    let doc = get_session(&vault.root, Some("Docs/arch.md"), None, None, None)
        .expect("get_session should still read explicit path Docs/arch.md");
    assert!(doc.content.contains("Zero-copy cache design."));
}

#[test]
fn test_css_minified_noise_lines_suppressed() {
    let vault = TempVault::new("css_noise");
    vault.write(
        "projects/CssNoise/sessions/2026-11/[2026-11-25]_Mermaid_[cssn1111]/2026-11-25.md",
        "#chatgpt-mermaid-_r_u5_{font-family:system-ui; color:red} /* instagram bio */\n",
    );
    vault.write(
        "projects/Social/sessions/2026-11/[2026-11-26]_Bio_[real2222]/2026-11-26.md",
        "## ◈ KULLANICI [10:00:00]\ninstagram bio fikri\n",
    );

    let hits = search_sessions(&vault.root, "instagram bio", None, None, None, None, 10);
    assert_eq!(hits.len(), 1, "CSS noise session should be suppressed");
    assert_eq!(hits[0].session_id, "real2222");
    assert_eq!(hits[0].project, "Social");
}

#[test]
fn test_memory_overview_rust_and_mcp() {
    let vault = setup_sample_vault("overview");
    vault.write(
        "Genel_Tercihler/rule.md",
        "# Design Rule\nAlways keep UI clean.\n",
    );

    let ov = vault_overview(&vault.root, false, 10);
    assert_eq!(ov.total_sessions, 2);
    assert_eq!(ov.total_projects, 2);
    assert_eq!(ov.top_projects.len(), 2);
    assert!(ov.top_projects.iter().any(|p| p.project == "Alpha" && p.session_count == 1));
    assert!(ov.top_projects.iter().any(|p| p.project == "Beta" && p.session_count == 1));
    assert!(ov.agents.iter().any(|(a, c)| a == "Antigravity" && *c == 1));
    assert!(ov.agents.iter().any(|(a, c)| a == "Claude Code" && *c == 1));

    let bin = env!("CARGO_BIN_EXE_universal-memory");
    let mut child = Command::new(bin)
        .env("UNIVERSAL_MEMORY_VAULT", &vault.root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn universal-memory binary");

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);

    let send = |stdin: &mut std::process::ChildStdin, msg: &str| {
        writeln!(stdin, "{msg}").unwrap();
        stdin.flush().unwrap();
    };
    let recv = |reader: &mut BufReader<std::process::ChildStdout>| -> Value {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).expect("invalid json-rpc response")
    };

    send(&mut stdin, r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#);
    let _ = recv(&mut reader);
    send(&mut stdin, r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
    send(
        &mut stdin,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"memory_overview","arguments":{}}}"#,
    );
    let resp = recv(&mut reader);
    assert_eq!(resp["id"], 2);
    let text = resp["result"]["content"][0]["text"].as_str().unwrap();
    let json: Value = serde_json::from_str(text).expect("valid memory_overview json");
    assert_eq!(json["total_sessions"], 2);
    assert_eq!(json["total_projects"], 2);
    assert!(json["top_projects"].as_array().is_some_and(|a| a.len() == 2));
    assert!(json.get("note_docs").is_none());

    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success());
}

#[test]
fn test_dynamic_top_level_note_discovery_and_exclusions() {
    let vault = TempVault::new("dynamic_notes");
    vault.write(
        "Fikirler/oyun-fikri.md",
        "# Oyun Fikri\nBenzersiz kelime: fikir_roguelike_9101\n",
    );
    vault.write(
        "rules/kural.md",
        "# Coding Rule\nBenzersiz kelime: kural_clean_arch_9102\n",
    );
    vault.write(
        "plugins/p1/readme_extra.md",
        "# Plugin Extra\nBenzersiz kelime: plugin_extra_9103\n",
    );
    vault.write(
        "scripts/helper.md",
        "# Helper Script\nBenzersiz kelime: script_helper_9104\n",
    );

    // Default search_sessions must exclude all non-projects folders (Fikirler, rules, plugins, scripts)
    let fikir_hits = search_sessions(&vault.root, "fikir_roguelike_9101", None, None, None, None, 10);
    assert!(fikir_hits.is_empty(), "Fikirler should be excluded by default");

    let kural_hits = search_sessions(&vault.root, "kural_clean_arch_9102", None, None, None, None, 10);
    assert!(kural_hits.is_empty(), "rules should be excluded by default");

    let plugin_hits = search_sessions(&vault.root, "plugin_extra_9103", None, None, None, None, 10);
    assert!(plugin_hits.is_empty(), "plugins should be excluded by default");

    let script_hits = search_sessions(&vault.root, "script_helper_9104", None, None, None, None, 10);
    assert!(script_hits.is_empty(), "scripts should be excluded by default");

    // vault_overview must also exclude non-projects folders
    let ov = vault_overview(&vault.root, false, 20);
    assert_eq!(ov.total_sessions, 0);
}

#[test]
fn test_explicit_folder_scope_and_traversal_safety() {
    let vault = TempVault::new("folder_scope");
    vault.write(
        "Fikirler/oyun-fikri.md",
        "# Oyun Fikri\nUnique token: fikir_scope_8201\n",
    );
    vault.write(
        "plugins/p1/readme_extra.md",
        "# Plugin P1 Extra\nUnique token: plugin_scope_8202\n",
    );

    // Explicit folder scope finds plugins/p1/readme_extra.md via search and list
    let search_hits = search_sessions_with_folder(
        &vault.root,
        "plugin_scope_8202",
        None,
        None,
        None,
        None,
        10,
        false,
        None,
        Some("plugins/p1"),
    );
    assert_eq!(search_hits.len(), 1);
    assert_eq!(search_hits[0].path, "plugins/p1/readme_extra.md");

    let listed = list_sessions_with_folder(
        &vault.root,
        None,
        None,
        None,
        None,
        20,
        false,
        Some("plugins/p1"),
    );
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].path, "plugins/p1/readme_extra.md");

    // Traversal folder must safely return 0 results in both search and list
    let trav_search = search_sessions_with_folder(
        &vault.root,
        "plugin_scope_8202",
        None,
        None,
        None,
        None,
        10,
        false,
        None,
        Some("../../etc"),
    );
    assert!(trav_search.is_empty(), "traversal search must return 0 results");

    let trav_list = list_sessions_with_folder(
        &vault.root,
        None,
        None,
        None,
        None,
        20,
        false,
        Some("../../etc"),
    );
    assert!(trav_list.is_empty(), "traversal list must return 0 results");

    // Verify via MCP stdio JSON-RPC tools/call memory_search with folder: "plugins/p1"
    let bin = env!("CARGO_BIN_EXE_universal-memory");
    let mut child = Command::new(bin)
        .env("UNIVERSAL_MEMORY_VAULT", &vault.root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn universal-memory binary");

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);

    let send = |stdin: &mut std::process::ChildStdin, msg: &str| {
        writeln!(stdin, "{msg}").unwrap();
        stdin.flush().unwrap();
    };
    let recv = |reader: &mut BufReader<std::process::ChildStdout>| -> Value {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).expect("invalid json-rpc response")
    };

    send(&mut stdin, r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#);
    let _ = recv(&mut reader);
    send(&mut stdin, r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
    send(
        &mut stdin,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"memory_search","arguments":{"query":"plugin_scope_8202","folder":"plugins/p1"}}}"#,
    );
    let resp = recv(&mut reader);
    assert_eq!(resp["id"], 2);
    let text = resp["result"]["content"][0]["text"].as_str().unwrap();
    let json: Value = serde_json::from_str(text).expect("valid search json");
    let arr = json.as_array().expect("search result array");
    assert_eq!(arr.len(), 1, "expected 1 hit in MCP response: {text}");
    assert_eq!(arr[0]["path"], "plugins/p1/readme_extra.md");

    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success());
}

#[test]
fn test_sqlite_fts5_incremental_indexing_create_modify_delete() {
    let vault = TempVault::new("fts5_incremental");
    let rel_a = "projects/Alpha/sessions/2026-11/[2026-11-25]_First_[1111aaaa]/2026-11-25.md";
    let rel_b = "projects/Alpha/sessions/2026-11/[2026-11-26]_Second_[2222bbbb]/2026-11-26.md";

    vault.write(
        rel_a,
        "# First Session\n## ◈ KULLANICI [10:00:00]\nalpha_initial_token_701\n",
    );

    let mut idx = VaultIndex::open(&vault.root).expect("open VaultIndex");
    assert!(idx.db_path().exists(), "SQLite index file should be created");

    // 1. Initial insert
    let sessions1 = list_sessions(&vault.root, None, None, None, None, 20);
    let stats1 = idx.sync_sessions(&vault.root, &sessions1).unwrap();
    assert_eq!(stats1.inserted, 1);
    assert_eq!(stats1.updated, 0);
    assert_eq!(stats1.deleted, 0);

    let hits1 = idx.search("alpha_initial_token_701", false, 10).unwrap();
    assert_eq!(hits1.len(), 1);
    assert_eq!(hits1[0].rel_path, rel_a);

    // 2. Unchanged sync should be a no-op
    let stats_noop = idx.sync_sessions(&vault.root, &sessions1).unwrap();
    assert_eq!(stats_noop.inserted, 0);
    assert_eq!(stats_noop.updated, 0);
    assert_eq!(stats_noop.deleted, 0);
    assert_eq!(stats_noop.unchanged, 1);

    // 3. Create second file and modify first file (changing size_bytes so update is detected regardless of mtime granularity)
    vault.write(
        rel_a,
        "# First Session\n## ◈ KULLANICI [10:00:00]\nalpha_modified_token_702 with extra content to change size\n",
    );
    vault.write(
        rel_b,
        "# Second Session\n## ◈ CLAUDE [11:00:00]\nbeta_created_token_703\n",
    );

    let sessions2 = list_sessions(&vault.root, None, None, None, None, 20);
    let stats2 = idx.sync_sessions(&vault.root, &sessions2).unwrap();
    assert_eq!(stats2.inserted, 1);
    assert_eq!(stats2.updated, 1);
    assert_eq!(stats2.deleted, 0);

    assert!(idx.search("alpha_initial_token_701", false, 10).unwrap().is_empty());
    let hits_mod = idx.search("alpha_modified_token_702", false, 10).unwrap();
    assert_eq!(hits_mod.len(), 1);
    assert_eq!(hits_mod[0].rel_path, rel_a);
    let hits_new = idx.search("beta_created_token_703", false, 10).unwrap();
    assert_eq!(hits_new.len(), 1);
    assert_eq!(hits_new[0].rel_path, rel_b);

    // 4. Delete first file and verify removal from FTS5 index
    let full_a = vault.root.join(rel_a.replace('/', std::path::MAIN_SEPARATOR_STR));
    fs::remove_file(full_a).unwrap();

    let sessions3 = list_sessions(&vault.root, None, None, None, None, 20);
    let stats3 = idx.sync_sessions(&vault.root, &sessions3).unwrap();
    assert_eq!(stats3.deleted, 1);
    assert_eq!(stats3.unchanged, 1);
    assert!(idx.search("alpha_modified_token_702", false, 10).unwrap().is_empty());
    assert_eq!(idx.search("beta_created_token_703", false, 10).unwrap().len(), 1);
}

#[test]
fn test_conversation_ranks_above_tool_log_match() {
    let vault = TempVault::new("conv_vs_log_rank");
    // Session A: term appears only inside collapsible > [!NOTE]- tool log block
    vault.write(
        "projects/RankProj/sessions/2026-11/[2026-11-25]_ToolOutput_[3333cccc]/2026-11-25.md",
        "# Tool Output\n## ✦ CLAUDE [10:00:00]\n> [!NOTE]- Tool Output\n> deploytoken804 failed in step 1\n",
    );
    // Session B: term appears in actual conversation message
    vault.write(
        "projects/RankProj/sessions/2026-11/[2026-11-25]_ConvMatch_[4444dddd]/2026-11-25.md",
        "# Conv Session\n## ◈ KULLANICI [10:05:00]\nLet us fix deploytoken804 now.\n",
    );

    let hits = search_sessions(&vault.root, "deploytoken804", None, None, None, None, 10);
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].session_id, "4444dddd", "conversation match must rank above > [!NOTE]- log match");
    assert_eq!(hits[1].session_id, "3333cccc");
    assert!(hits[0].score > hits[1].score);
}

#[test]
fn test_exclude_logs_on_memory_search() {
    let vault = TempVault::new("exclude_logs");
    vault.write(
        "projects/LogsProj/sessions/2026-11/[2026-11-25]_AlphaSession_[5555eeee]/2026-11-25.md",
        "# Alpha Session\n## ✦ CLAUDE [10:00:00]\n> [!NOTE]- Command Output\n> needlex905\n",
    );
    vault.write(
        "projects/LogsProj/sessions/2026-11/[2026-11-26]_BetaSession_[6666ffff]/2026-11-26.md",
        "# Beta Session\n## ◈ KULLANICI [11:00:00]\nDiscussing needlex905 in chat.\n",
    );

    // With exclude_logs = false, both sessions match
    let all_hits = search_sessions_with_exclude_logs(
        &vault.root,
        "needlex905",
        None,
        None,
        None,
        None,
        10,
        false,
        None,
        None,
        false,
    );
    assert_eq!(all_hits.len(), 2);

    // With exclude_logs = true, only the conversation session matches
    let filtered_hits = search_sessions_with_exclude_logs(
        &vault.root,
        "needlex905",
        None,
        None,
        None,
        None,
        10,
        false,
        None,
        None,
        true,
    );
    assert_eq!(filtered_hits.len(), 1);
    assert_eq!(filtered_hits[0].session_id, "6666ffff");

    // Also verify via mcp::handle_message tools/call memory_search with exclude_logs: true
    let req = r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"memory_search","arguments":{"query":"needlex905","exclude_logs":true}}}"#;
    let resp_str = handle_message(&vault.root, req).expect("tools/call must return response");
    let resp: Value = serde_json::from_str(&resp_str).unwrap();
    let payload_str = resp["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Vec<Value> = serde_json::from_str(payload_str).unwrap();
    assert_eq!(payload.len(), 1);
    assert_eq!(payload[0]["session_id"], "6666ffff");
}

#[test]
fn test_mcp_handle_message_notifications_initialized() {
    let vault = TempVault::new("mcp_notif");

    // notifications/initialized must return None (no response emitted)
    let notif1 = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
    assert_eq!(handle_message(&vault.root, notif1), None);

    let notif2 = r#"{"jsonrpc":"2.0","method":"notifications/initialized","params":{}}"#;
    assert_eq!(handle_message(&vault.root, notif2), None);

    // Standard request still returns a response
    let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#;
    let resp_str = handle_message(&vault.root, init).expect("initialize must return response");
    let resp: Value = serde_json::from_str(&resp_str).unwrap();
    assert_eq!(resp["id"], 1);
    assert_eq!(resp["result"]["serverInfo"]["name"], "universal-memory");
}

#[test]
fn test_scoped_search_does_not_wipe_sqlite_index() {
    let vault = TempVault::new("scoped_no_wipe");
    vault.write(
        "projects/Active/sessions/2026-11/[2026-11-25]_ActiveSession_[aaaa1111]/2026-11-25.md",
        "# Active Session\n## ◈ KULLANICI [10:00:00]\nactivealpha101\n",
    );
    vault.write(
        "projects/Beta/sessions/2026-10/[2026-10-01]_BetaSession_[bbbb2222]/2026-10-01.md",
        "# Beta Session\n## ◈ KULLANICI [09:00:00]\nbetaproject102\n",
    );

    // 1. Full search populates .umem_index.sqlite with both entries
    let initial = search_sessions(
        &vault.root,
        "betaproject102",
        None,
        None,
        None,
        None,
        10,
    );
    assert_eq!(initial.len(), 1);
    assert_eq!(initial[0].session_id, "bbbb2222");

    // 2. Folder-scoped search must NOT wipe entries outside that folder
    let scoped_folder = search_sessions_with_folder(
        &vault.root,
        "activealpha101",
        None,
        None,
        None,
        None,
        10,
        false,
        None,
        Some("projects/Active"),
    );
    assert_eq!(scoped_folder.len(), 1);

    // 3. Verify the Beta entry is still present in .umem_index.sqlite
    let idx = VaultIndex::open(&vault.root).expect("open VaultIndex");
    let beta_hits = idx.search("betaproject102", false, 10).unwrap();
    assert_eq!(
        beta_hits.len(),
        1,
        "scoped search must not wipe other indexed entries from .umem_index.sqlite"
    );
}

#[test]
fn test_exclude_logs_keeps_normal_blockquotes_searchable() {
    let vault = TempVault::new("exclude_logs_blockquote");
    vault.write(
        "projects/QuoteProj/sessions/2026-11/[2026-11-25]_AlphaSession_[1111aaaa]/2026-11-25.md",
        "# First Session\n## ✦ CLAUDE [10:00:00]\n> [!NOTE]- Tool Output\n> xqcallout991\n",
    );
    vault.write(
        "projects/QuoteProj/sessions/2026-11/[2026-11-26]_BetaSession_[2222bbbb]/2026-11-26.md",
        "# Second Session\n## ◈ KULLANICI [11:00:00]\n> yqblock992\n",
    );

    // exclude_logs = true must exclude > [!NOTE]- log blocks
    let log_hits = search_sessions_with_exclude_logs(
        &vault.root,
        "xqcallout991",
        None,
        None,
        None,
        None,
        10,
        false,
        None,
        None,
        true,
    );
    assert!(
        log_hits.is_empty(),
        "> [!NOTE]- log block must be excluded when exclude_logs=true"
    );

    // exclude_logs = true must keep normal > blockquote lines searchable
    let quote_hits = search_sessions_with_exclude_logs(
        &vault.root,
        "yqblock992",
        None,
        None,
        None,
        None,
        10,
        false,
        None,
        None,
        true,
    );
    assert_eq!(quote_hits.len(), 1);
    assert_eq!(quote_hits[0].session_id, "2222bbbb");
}

#[test]
fn test_memory_get_end_line_before_start_line_returns_error() {
    let vault = setup_sample_vault("get_line_order");

    let err = get_session(&vault.root, None, Some("aaaa1111"), Some(10), Some(5))
        .expect_err("end_line < start_line must return an error");
    assert!(
        err.contains("end_line") && err.contains("start_line"),
        "unexpected error message: {err}"
    );

    let req = r#"{"jsonrpc":"2.0","id":20,"method":"tools/call","params":{"name":"memory_get","arguments":{"session_id":"aaaa1111","start_line":10,"end_line":5}}}"#;
    let resp_str = handle_message(&vault.root, req).expect("tools/call must return response");
    let resp: Value = serde_json::from_str(&resp_str).unwrap();
    assert!(
        resp["error"].is_object() || resp["result"]["isError"] == Value::Bool(true),
        "MCP memory_get with end_line < start_line must return an error: {resp}"
    );
}

#[test]
fn test_multi_file_session_sibling_log_indexed_in_fts5() {
    let vault = TempVault::new("sibling_log_fts5");
    vault.write(
        "projects/SibProj/sessions/2026-11/[2026-11-25]_SibSession_[cccc3333]/2026-11-25.md",
        "# Sib Session\n## ◈ KULLANICI [10:00:00]\nmain chat content without target token\n",
    );
    vault.write(
        "projects/SibProj/sessions/2026-11/[2026-11-25]_SibSession_[cccc3333]/log.md",
        "## Tool Execution\nsibling_log_unique_token_303\n",
    );

    let hits = search_sessions(
        &vault.root,
        "sibling_log_unique_token_303",
        None,
        None,
        None,
        None,
        10,
    );
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].session_id, "cccc3333");

    let idx = VaultIndex::open(&vault.root).expect("open VaultIndex");
    let fts_hits = idx.search("sibling_log_unique_token_303", false, 10).unwrap();
    assert_eq!(
        fts_hits.len(),
        1,
        "sibling log.md content must be indexed in FTS5"
    );
}


#[test]
fn test_filtered_search_finds_match_beyond_200_global_hits() {
    let vault = TempVault::new("beyond_200_filter");
    for i in 0..210 {
        vault.write(
            &format!("projects/BulkProj/sessions/2026-11/2026-11-25_Bulk_{i}_[Claude Code].md"),
            "# Bulk\n## KULLANICI\ncommonterm commonterm commonterm\n",
        );
    }
    vault.write(
        "projects/TargetProj/sessions/2026-11/2026-11-25_Target_[Claude Code].md",
        "# Target\n## KULLANICI\ncommonterm\n",
    );

    let hits = search_sessions(
        &vault.root,
        "commonterm",
        Some("TargetProj"),
        None,
        None,
        None,
        10,
    );
    assert_eq!(
        hits.len(),
        1,
        "project-filtered search must not drop matches ranked beyond top 200 global FTS5 hits"
    );
    assert_eq!(hits[0].project, "TargetProj");
}

#[test]
fn test_order_by_time_asc_and_time_desc() {
    let vault = TempVault::new("order_by_time");
    vault.write(
        "projects/Chrono/sessions/2026-10-01_Old_[Claude Code].md",
        "# Old Session\n## KULLANICI\nchronoanchor\n",
    );
    vault.write(
        "projects/Chrono/sessions/2026-11-15_Mid_[Claude Code].md",
        "# Mid Session\n## KULLANICI\nchronoanchor chronoanchor chronoanchor\n",
    );
    vault.write(
        "projects/Chrono/sessions/2026-11-28_New_[Claude Code].md",
        "# New Session\n## KULLANICI\nchronoanchor\n",
    );

    let req_desc = r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"memory_search","arguments":{"query":"chronoanchor","order_by":"time_desc"}}}"#;
    let resp_desc: Value = serde_json::from_str(&handle_message(&vault.root, req_desc).unwrap()).unwrap();
    let hits_desc: Vec<Value> = serde_json::from_str(resp_desc["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(hits_desc.len(), 3);
    assert_eq!(hits_desc[0]["date"], "2026-11-28");
    assert_eq!(hits_desc[2]["date"], "2026-10-01");

    let req_asc = r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"memory_search","arguments":{"query":"chronoanchor","order_by":"time_asc"}}}"#;
    let resp_asc: Value = serde_json::from_str(&handle_message(&vault.root, req_asc).unwrap()).unwrap();
    let hits_asc: Vec<Value> = serde_json::from_str(resp_asc["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(hits_asc.len(), 3);
    assert_eq!(hits_asc[0]["date"], "2026-10-01");
    assert_eq!(hits_asc[2]["date"], "2026-11-28");
}

#[test]
fn test_surround_and_highlight_and_compact_verbose() {
    let vault = TempVault::new("surround_highlight_compact");
    vault.write(
        "projects/CtxProj/sessions/2026-11/2026-11-28_Ctx_[Claude Code].md",
        "# Context Test\n## KULLANICI\nSatir1\nSatir2\nSatir3\nÖzel Türkçe körlük kelimesi burada\nSatir5\nSatir6\nSatir7\n",
    );

    // Default compact + no highlight + default surround (1)
    let req_compact = r#"{"jsonrpc":"2.0","id":20,"method":"tools/call","params":{"name":"memory_search","arguments":{"query":"korluk"}}}"#;
    let resp_compact: Value = serde_json::from_str(&handle_message(&vault.root, req_compact).unwrap()).unwrap();
    let text_compact = resp_compact["result"]["content"][0]["text"].as_str().unwrap();
    assert!(!text_compact.contains('\n'), "compact JSON must not contain pretty-print newlines");
    assert!(!text_compact.contains("\"score\""), "compact JSON must omit score");
    assert!(!text_compact.contains("Satir1"), "default surround=0 should not reach Satir1");
    assert!(!text_compact.contains("==körlük=="), "highlight=false should not wrap with ==");

    // verbose=true + highlight=true + surround=3
    let req_verbose = r#"{"jsonrpc":"2.0","id":21,"method":"tools/call","params":{"name":"memory_search","arguments":{"query":"korluk","surround":3,"highlight":true,"verbose":true}}}"#;
    let resp_verbose: Value = serde_json::from_str(&handle_message(&vault.root, req_verbose).unwrap()).unwrap();
    let text_verbose = resp_verbose["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text_verbose.contains('\n'), "verbose JSON must be pretty-printed");
    assert!(text_verbose.contains("\"score\""), "verbose JSON must include score");
    assert!(text_verbose.contains("Satir1"), "surround=3 must include Satir1");
    assert!(text_verbose.contains("Satir7"), "surround=3 must include Satir7");
    assert!(text_verbose.contains("==körlük=="), "highlight=true must wrap Turkish term with ==");
}

#[test]
fn test_duplicate_agent_session_files_are_deduplicated() {
    let vault = TempVault::new("dedup_sessions");
    vault.write(
        "projects/DupProj/sessions/2026-09/Godot_Sidebar_Handoff_[Claude Code].md",
        "# Godot Sidebar Handoff [Claude Code]\n## KULLANICI\ndedupanchor999\n",
    );
    vault.write(
        "projects/DupProj/sessions/2026-09/Godot_Sidebar_Handoff_[Claude Code_c0d8b5b2].md",
        "# Godot Sidebar Handoff [Claude Code_c0d8b5b2]\n## KULLANICI\ndedupanchor999\n",
    );
    vault.write(
        "projects/DupProj/sessions/2026-09/Another_Session_[Claude Code].md",
        "# Another Session [Claude Code]\n## KULLANICI\ndedupanchor999\n",
    );

    let hits = search_sessions(&vault.root, "dedupanchor999", None, None, None, None, 10);
    assert_eq!(hits.len(), 2, "duplicate [Claude Code] & [Claude Code_id] files should collapse to 1");
}
