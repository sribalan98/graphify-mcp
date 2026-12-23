use crate::graph::{KnowledgeGraph, NodeKind};
use crate::indexer;
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::{self, BufRead, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

#[derive(Debug, Deserialize)]
struct JsonRpcRequest {
    #[allow(dead_code)]
    jsonrpc: Option<String>,
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

/// Reloads `graph` from `~/.graphify/active_graph.json` when the cache file is
/// newer than `last_loaded_mtime` (or when no graph is currently loaded).
fn sync_from_cache(
    graph: &mut Option<KnowledgeGraph>,
    last_loaded_mtime: &mut Option<SystemTime>,
) {
    let Some(cache_path) = KnowledgeGraph::default_cache_path() else {
        return;
    };
    let Ok(meta) = std::fs::metadata(&cache_path) else {
        return;
    };
    let Ok(mtime) = meta.modified() else {
        return;
    };
    let should_reload = match *last_loaded_mtime {
        Some(prev) => mtime > prev,
        None => graph.is_none(),
    };
    if should_reload && let Ok(loaded) = KnowledgeGraph::load_json(&cache_path) {
        *graph = Some(loaded);
        *last_loaded_mtime = Some(mtime);
    }
}

pub fn run_stdio_server(initial_root: Option<PathBuf>) -> Result<(), String> {
    let mut graph: Option<KnowledgeGraph> = None;
    let mut last_cache_mtime: Option<SystemTime> = None;

    // Prefer the latest GUI-indexed shared cache if present; fall back to initial_root.
    sync_from_cache(&mut graph, &mut last_cache_mtime);
    if graph.is_none()
        && let Some(root) = initial_root
    {
        if root.is_file() {
            graph = Some(KnowledgeGraph::load_json(&root)?);
        } else if root.is_dir() {
            graph = Some(indexer::index_directory(&root)?);
        }
        last_cache_mtime = Some(SystemTime::now());
    }

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());

    for line in stdin.lock().lines() {
        let line = match line {
            Ok(l) => l,
            Err(e) => return Err(format!("stdin read error: {e}")),
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let req: JsonRpcRequest = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(e) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("Parse error: {e}") }
                });
                writeln!(out, "{err_resp}").map_err(|e| e.to_string())?;
                out.flush().map_err(|e| e.to_string())?;
                continue;
            }
        };

        // Notifications have no id and expect no response
        let Some(id) = req.id else {
            continue;
        };

        let response = handle_request(id, &req.method, &req.params, &mut graph, &mut last_cache_mtime);
        writeln!(out, "{response}").map_err(|e| e.to_string())?;
        out.flush().map_err(|e| e.to_string())?;
    }

    Ok(())
}

fn handle_request(
    id: Value,
    method: &str,
    params: &Value,
    graph: &mut Option<KnowledgeGraph>,
    last_cache_mtime: &mut Option<SystemTime>,
) -> Value {
    match method {
        "initialize" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": { "tools": {} },
                "serverInfo": {
                    "name": "graphify-mcp",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }
        }),
        "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": { "tools": tool_definitions() }
        }),
        "tools/call" => {
            let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            let (text, is_error) = dispatch_tool(name, &args, graph, last_cache_mtime);
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "content": [{ "type": "text", "text": text }],
                    "isError": is_error
                }
            })
        }
        _ => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("Method not found: {method}") }
        }),
    }
}

fn dispatch_tool(
    name: &str,
    args: &Value,
    graph: &mut Option<KnowledgeGraph>,
    last_cache_mtime: &mut Option<SystemTime>,
) -> (String, bool) {
    match name {
        "index_workspace" => {
            let Some(path_str) = args.get("path").and_then(|v| v.as_str()) else {
                return ("Missing required argument: path".into(), true);
            };
            let root = PathBuf::from(path_str);
            match indexer::index_directory(&root) {
                Ok(g) => {
                    let stats = g.stats();
                    if let Some(save_path) = args.get("save_to").and_then(|v| v.as_str())
                        && let Err(e) = g.save_json(&PathBuf::from(save_path))
                    {
                        return (format!("Indexed, but failed to save: {e}"), true);
                    }
                    *graph = Some(g);
                    *last_cache_mtime = Some(SystemTime::now());
                    (serde_json::to_string_pretty(&stats).unwrap_or_default(), false)
                }
                Err(e) => (e, true),
            }
        }
        "load_graph" => {
            let Some(path_str) = args.get("path").and_then(|v| v.as_str()) else {
                return ("Missing required argument: path".into(), true);
            };
            match KnowledgeGraph::load_json(&PathBuf::from(path_str)) {
                Ok(g) => {
                    let stats = g.stats();
                    *graph = Some(g);
                    *last_cache_mtime = Some(SystemTime::now());
                    (serde_json::to_string_pretty(&stats).unwrap_or_default(), false)
                }
                Err(e) => (e, true),
            }
        }
        "get_graph_stats" => {
            sync_from_cache(graph, last_cache_mtime);
            match graph {
                Some(g) => (
                    serde_json::to_string_pretty(&g.stats()).unwrap_or_default(),
                    false,
                ),
                None => (
                    "No graph loaded. Call index_workspace or load_graph first.".into(),
                    true,
                ),
            }
        }
        "search_nodes" => {
            sync_from_cache(graph, last_cache_mtime);
            let Some(g) = graph else {
                return (
                    "No graph loaded. Call index_workspace or load_graph first.".into(),
                    true,
                );
            };
            let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
            let limit = args
                .get("limit")
                .and_then(|v| v.as_u64())
                .unwrap_or(25)
                .min(200) as usize;
            let kind_filter = args
                .get("kind")
                .and_then(|v| v.as_str())
                .and_then(parse_node_kind);
            let results = g.search(query, kind_filter.as_ref(), limit);
            (
                serde_json::to_string_pretty(&results).unwrap_or_default(),
                false,
            )
        }
        "get_node_neighbors" => {
            sync_from_cache(graph, last_cache_mtime);
            let Some(g) = graph else {
                return (
                    "No graph loaded. Call index_workspace or load_graph first.".into(),
                    true,
                );
            };
            let Some(node_id) = args.get("node_id").and_then(|v| v.as_str()) else {
                return ("Missing required argument: node_id".into(), true);
            };
            let neighbors = g.neighbors(node_id);
            (
                serde_json::to_string_pretty(&neighbors).unwrap_or_default(),
                false,
            )
        }
        "trace_call_path" => {
            sync_from_cache(graph, last_cache_mtime);
            let Some(g) = graph else {
                return (
                    "No graph loaded. Call index_workspace or load_graph first.".into(),
                    true,
                );
            };
            let Some(from_id) = args.get("from_id").and_then(|v| v.as_str()) else {
                return ("Missing required argument: from_id".into(), true);
            };
            let Some(to_id) = args.get("to_id").and_then(|v| v.as_str()) else {
                return ("Missing required argument: to_id".into(), true);
            };
            let max_depth = args
                .get("max_depth")
                .and_then(|v| v.as_u64())
                .unwrap_or(8)
                .min(20) as usize;
            match g.trace_path(from_id, to_id, max_depth) {
                Some(path) => (serde_json::to_string_pretty(&path).unwrap_or_default(), false),
                None => (
                    format!("No directed path found from '{from_id}' to '{to_id}' within depth {max_depth}."),
                    false,
                ),
            }
        }
        _ => (format!("Unknown tool: {name}"), true),
    }
}

fn parse_node_kind(s: &str) -> Option<NodeKind> {
    match s.to_ascii_lowercase().as_str() {
        "file" => Some(NodeKind::File),
        "function" => Some(NodeKind::Function),
        "struct_or_class" | "struct" | "class" => Some(NodeKind::StructOrClass),
        "module" => Some(NodeKind::Module),
        "table" => Some(NodeKind::Table),
        "document_section" | "doc" => Some(NodeKind::DocumentSection),
        "symbol" => Some(NodeKind::Symbol),
        _ => None,
    }
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "index_workspace",
            "description": "Index a directory using Tree-sitter AST parsing (Rust, Lua, Python, JS, TS/TSX), SQL schema parsing, and Markdown headings into an in-memory knowledge graph.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Absolute path to the workspace directory to index." },
                    "save_to": { "type": "string", "description": "Optional path to save the graph JSON (e.g. graphify-out/graph.json)." }
                },
                "required": ["path"]
            }
        },
        {
            "name": "load_graph",
            "description": "Load a previously saved Graphify JSON knowledge graph into memory.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path to the saved graph.json file." }
                },
                "required": ["path"]
            }
        },
        {
            "name": "get_graph_stats",
            "description": "Return summary statistics for the currently loaded knowledge graph (node counts, edge counts, and files by language).",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "search_nodes",
            "description": "Search nodes in the loaded knowledge graph by name, ID, or file path, optionally filtered by node kind.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Substring to match against node label, id, or file path." },
                    "kind": { "type": "string", "description": "Optional filter: file, function, struct_or_class, module, table, document_section, symbol." },
                    "limit": { "type": "integer", "description": "Maximum results to return (default 25, max 200)." }
                },
                "required": ["query"]
            }
        },
        {
            "name": "get_node_neighbors",
            "description": "Get all incoming and outgoing edges and connected nodes for a specific node ID.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "node_id": { "type": "string", "description": "Exact node ID (from search_nodes)." }
                },
                "required": ["node_id"]
            }
        },
        {
            "name": "trace_call_path",
            "description": "Find the shortest directed path between two nodes in the knowledge graph.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "from_id": { "type": "string", "description": "Starting node ID." },
                    "to_id": { "type": "string", "description": "Target node ID." },
                    "max_depth": { "type": "integer", "description": "Maximum traversal depth (default 8, max 20)." }
                },
                "required": ["from_id", "to_id"]
            }
        }
    ])
}

pub fn run_http_server(
    port: u16,
    running: Arc<AtomicBool>,
    shared_graph: Arc<Mutex<Option<KnowledgeGraph>>>,
    logs: Arc<Mutex<Vec<String>>>,
) {
    let addr = format!("127.0.0.1:{port}");
    let listener = match TcpListener::bind(&addr) {
        Ok(l) => l,
        Err(e) => {
            if let Ok(mut l) = logs.lock() {
                l.push(format!("[error] Failed to bind {addr}: {e}"));
            }
            running.store(false, Ordering::SeqCst);
            return;
        }
    };
    let _ = listener.set_nonblocking(true);
    if let Ok(mut l) = logs.lock() {
        l.push(format!("[server] Listening for MCP JSON-RPC on http://{addr}"));
    }

    while running.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((mut stream, peer)) => {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = [0u8; 65536];
                let Ok(n) = stream.read(&mut buf) else {
                    continue;
                };
                if n == 0 {
                    continue;
                }
                let raw = String::from_utf8_lossy(&buf[..n]);
                let body = raw
                    .split("\r\n\r\n")
                    .nth(1)
                    .unwrap_or_else(|| raw.trim());

                let resp_json = match serde_json::from_str::<JsonRpcRequest>(body.trim()) {
                    Ok(req) => {
                        if let Ok(mut l) = logs.lock() {
                            l.push(format!("[mcp] {peer} -> {}", req.method));
                        }
                        if let Some(id) = req.id {
                            let mut guard = shared_graph.lock().unwrap();
                            let mut unused_mtime = None;
                            handle_request(id, &req.method, &req.params, &mut guard, &mut unused_mtime)
                                .to_string()
                        } else {
                            String::new()
                        }
                    }
                    Err(e) => json!({
                        "jsonrpc": "2.0",
                        "id": Value::Null,
                        "error": { "code": -32700, "message": format!("Parse error: {e}") }
                    })
                    .to_string(),
                };

                let http_resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_json.len(),
                    resp_json
                );
                let _ = stream.write_all(http_resp.as_bytes());
            }
            Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(80));
            }
            Err(_) => break,
        }
    }

    if let Ok(mut l) = logs.lock() {
        l.push("[server] Server stopped.".into());
    }
}
