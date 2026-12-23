# graphify-mcp

High-performance Rust-based **Graphify** knowledge-graph **MCP server** and native desktop dashboard (`eframe`/`egui`). Parses and indexes source code across multiple languages using **tree-sitter**.

## Supported Languages

- Rust
- Python
- TypeScript / JavaScript
- Lua

## Modes

### 1. Desktop Dashboard (default)
```powershell
graphify-mcp.exe
```

### 2. Headless Stdio MCP Server
For MCP clients such as Antigravity, Claude Code, or Cursor:
```powershell
graphify-mcp.exe --stdio [project_root]
```

### 3. CLI Indexer
Index a directory and optionally save the graph JSON:
```powershell
graphify-mcp.exe --index <directory> [output.json]
```

## Build

```powershell
cargo build --release
```
The release binary is output to `target/release/graphify-mcp.exe`.
