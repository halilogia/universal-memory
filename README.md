# Universal Memory

> **Fast, local Rust MCP server for searching and reading archived AI chat sessions in any Markdown or Obsidian vault.**

[![License: GPL v3](https://img.shields.io/badge/License-GPLv3-blue.svg?style=flat-square)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-Edition%202021-orange?style=flat-square&logo=rust)](Cargo.toml)
[![MCP](https://img.shields.io/badge/Protocol-MCP%20(stdio)-blue?style=flat-square)](src/mcp.rs)
[![SQLite](https://img.shields.io/badge/Search-SQLite%20Bundled-003B57?style=flat-square&logo=sqlite)](Cargo.toml)

---

## Overview

**Universal Memory** is a lightweight, zero-runtime-dependency Model Context Protocol (MCP) server written in Rust (`stdio` JSON-RPC). It indexes and queries archived AI coding sessions (Claude Code, Antigravity, Codex, etc.) stored as Markdown files inside **any Obsidian vault or plain Markdown folder**, allowing AI assistants to recall past decisions, bug fixes, and conversations with minimal token overhead.

> **No external SecondBrain setup required:** Point `UNIVERSAL_MEMORY_VAULT` to any folder containing Markdown session files (or test immediately with the included [`examples/vault`](examples/vault) directory).

## MCP Tools

The server exposes four MCP tools over `stdio`:

| Tool | Description |
| :--- | :--- |
| `memory_search` | Full-text search across archived sessions with query groups (`\|` OR, `"exact phrases"`), project/agent/speaker/date/folder filters, log exclusion (`exclude_logs`), sorting (`relevance`, `time_desc`, `time_asc`), and compact or verbose JSON output. |
| `memory_get` | Read an archived session Markdown file by vault-relative `path` or short `session_id` (plus optional sibling `file` such as `log.md`), with 1-indexed `start_line` / `end_line` range slicing (capped at 400 lines per call). |
| `memory_list_sessions` | List recent archived sessions from `sessions.json` or the vault filesystem, filtered by `project`, `agent`, `date_from`, `date_to`, `folder`, and `limit`. |
| `memory_overview` | Return a compact vault summary: total sessions, date span, agent counts, and top projects with sample titles. |

## Tech Stack

- **Language:** Rust (Edition 2021)
- **Storage & Indexing:** `rusqlite` (with `bundled` SQLite)
- **Serialization & Traversal:** `serde`, `serde_json`, `walkdir`
- **Transport:** MCP JSON-RPC over `stdin`/`stdout`

## Installation & Quick Start

### Prerequisites

- [Rust toolchain](https://rustup.rs/)

### Build & Test

```bash
git clone https://github.com/halilogia/universal-memory.git
cd universal-memory

# Build release binary
cargo build --release

# Run integration tests
cargo test
```

### Configuration

Set the `UNIVERSAL_MEMORY_VAULT` environment variable to point to **any** Markdown/Obsidian vault directory (if unset, it falls back to `~/Desktop/GitHub/SecondBrain/obsidian`):

```bash
# Try it immediately with the included sample vault:
UNIVERSAL_MEMORY_VAULT=./examples/vault ./target/release/universal-memory
```

Example MCP client configuration (`mcpServers`):

```json
{
  "universal-memory": {
    "command": "/path/to/universal-memory",
    "env": {
      "UNIVERSAL_MEMORY_VAULT": "/path/to/your/markdown-vault"
    }
  }
}
```

## Project Structure

```text
.
├── Cargo.toml
├── examples/
│   └── vault/          # Sample Markdown vault for quick local testing
├── src/
│   ├── main.rs         # Stdio MCP server entrypoint
│   ├── lib.rs          # Library module exports
│   ├── mcp.rs          # JSON-RPC 2.0 & MCP tool definitions/handlers
│   ├── vault.rs        # Vault-level query facade
│   ├── scanner.rs      # Vault path resolution, caching & session discovery
│   ├── index.rs        # SQLite index management
│   ├── search.rs       # Query parsing, filtering & snippet extraction
│   ├── reader.rs       # Line-ranged session & sibling file reader
│   ├── parser.rs       # Session markdown & metadata parser
│   ├── overview.rs     # Vault statistics & project aggregation
│   ├── models.rs       # Core data structures
│   └── text.rs         # Text normalization & Turkish-insensitive matching
└── tests/
    └── integration_tests.rs
```

## License

This project is licensed under the **GNU General Public License v3.0 (GPL-3.0)** — see [LICENSE](LICENSE) file for details.
