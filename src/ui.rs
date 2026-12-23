use crate::graph::KnowledgeGraph;
use crate::indexer::{self, ProgressTracker};
use crate::mcp;
use eframe::egui;
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

pub struct GraphifyApp {
    workspace_path: String,
    ignore_patterns: String,
    search_query: String,
    search_results: String,
    port: u16,
    running: Arc<AtomicBool>,
    graph: Arc<Mutex<Option<KnowledgeGraph>>>,
    logs: Arc<Mutex<Vec<String>>>,
    indexing: Arc<AtomicBool>,
    progress_total: Arc<AtomicUsize>,
    progress_done: Arc<AtomicUsize>,
    progress_file: Arc<Mutex<String>>,
    cancel_index: Arc<AtomicBool>,
    status_note: String,
    local_injected: bool,
    global_injected: bool,
}

impl GraphifyApp {
    pub fn new(_cc: &eframe::CreationContext<'_>) -> Self {
        let local_injected = is_mcp_injected(McpScope::Local);
        let global_injected = is_mcp_injected(McpScope::Global);
        Self {
            workspace_path: String::new(),
            ignore_patterns: "node_modules, .git, target, dist, build, .next, out, .venv, __pycache__".into(),
            search_query: String::new(),
            search_results: String::new(),
            port: 7842,
            running: Arc::new(AtomicBool::new(false)),
            graph: Arc::new(Mutex::new(None)),
            logs: Arc::new(Mutex::new(vec![
                "[init] Graphify MCP Dashboard ready. Browse or paste a project path to index, or use Inject Local / Inject Global to register MCP.".into(),
            ])),
            indexing: Arc::new(AtomicBool::new(false)),
            progress_total: Arc::new(AtomicUsize::new(0)),
            progress_done: Arc::new(AtomicUsize::new(0)),
            progress_file: Arc::new(Mutex::new(String::new())),
            cancel_index: Arc::new(AtomicBool::new(false)),
            status_note: String::new(),
            local_injected,
            global_injected,
        }
    }

    fn log(&self, msg: impl Into<String>) {
        if let Ok(mut logs) = self.logs.lock() {
            logs.push(msg.into());
            if logs.len() > 500 {
                let drain = logs.len() - 500;
                logs.drain(0..drain);
            }
        }
    }

    fn reset_all(&mut self) {
        self.workspace_path.clear();
        self.search_query.clear();
        self.search_results.clear();
        self.progress_total.store(0, Ordering::SeqCst);
        self.progress_done.store(0, Ordering::SeqCst);
        self.status_note = "Reset complete.".into();
        if let Ok(mut guard) = self.graph.lock() {
            *guard = None;
        }
        self.log("[ui] Workspace path, search, and loaded graph reset.");
    }

    fn browse_folder(&mut self) {
        if let Some(folder) = rfd::FileDialog::new().pick_folder() {
            let p = folder.to_string_lossy().to_string();
            self.workspace_path = p.clone();
            self.log(format!("[ui] Selected project folder: {p}"));
        }
    }

    fn toggle_mcp(&mut self, scope: McpScope) {
        let currently_injected = match scope {
            McpScope::Local => self.local_injected,
            McpScope::Global => self.global_injected,
        };
        let inject = !currently_injected;
        let label = scope.label();
        match set_mcp_injection(scope, inject) {
            Ok(path) => {
                match scope {
                    McpScope::Local => self.local_injected = inject,
                    McpScope::Global => self.global_injected = inject,
                }
                if inject {
                    self.status_note = format!("{label} MCP injected!");
                    self.log(format!("[mcp] Injected 'graphify' ({label}) into {}", path.display()));
                } else {
                    self.status_note = format!("{label} MCP un-injected.");
                    self.log(format!("[mcp] Removed 'graphify' ({label}) from {}", path.display()));
                }
            }
            Err(e) => {
                self.status_note = format!("{label} MCP update failed.");
                self.log(format!("[error] {label} MCP update failed: {e}"));
            }
        }
    }

    fn start_server(&mut self) {
        if self.running.load(Ordering::SeqCst) {
            return;
        }
        self.running.store(true, Ordering::SeqCst);
        let running = Arc::clone(&self.running);
        let graph = Arc::clone(&self.graph);
        let logs = Arc::clone(&self.logs);
        let port = self.port;

        self.log(format!(
            "[server] Starting Graphify MCP HTTP/JSON-RPC server on 127.0.0.1:{port}..."
        ));
        thread::spawn(move || {
            mcp::run_http_server(port, running, graph, logs);
        });
    }

    fn stop_server(&mut self) {
        if !self.running.load(Ordering::SeqCst) {
            return;
        }
        self.running.store(false, Ordering::SeqCst);
        self.log("[server] Stopping Graphify MCP server...");
    }

    fn start_index(&mut self) {
        if self.indexing.load(Ordering::SeqCst) {
            return;
        }
        let path = PathBuf::from(self.workspace_path.trim());
        let custom_ignores: Vec<String> = self
            .ignore_patterns
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let graph = Arc::clone(&self.graph);
        let logs = Arc::clone(&self.logs);
        let indexing = Arc::clone(&self.indexing);
        self.progress_total.store(0, Ordering::SeqCst);
        self.progress_done.store(0, Ordering::SeqCst);
        self.cancel_index.store(false, Ordering::SeqCst);
        if let Ok(mut f) = self.progress_file.lock() {
            f.clear();
        }
        let tracker = ProgressTracker {
            total: Arc::clone(&self.progress_total),
            done: Arc::clone(&self.progress_done),
            current_file: Arc::clone(&self.progress_file),
            cancel: Arc::clone(&self.cancel_index),
        };
        indexing.store(true, Ordering::SeqCst);

        self.log(format!("[index] Scanning {} ...", path.display()));
        thread::spawn(move || {
            match indexer::index_directory_with_progress(&path, Some(&tracker), &custom_ignores) {
                Ok(g) => {
                    let stats = g.stats();
                    let cache_msg = match KnowledgeGraph::default_cache_path() {
                        Some(cache_path) => match g.save_json(&cache_path) {
                            Ok(()) => Some(format!("[cache] Saved active graph to {}", cache_path.display())),
                            Err(e) => Some(format!("[cache] Warning: failed to save active graph: {e}")),
                        },
                        None => None,
                    };
                    if let Ok(mut guard) = graph.lock() {
                        *guard = Some(g);
                    }
                    if let Ok(mut l) = logs.lock() {
                        l.push(format!(
                            "[index] Done: {} nodes, {} edges ({:?})",
                            stats.total_nodes, stats.total_edges, stats.files_by_language
                        ));
                        if let Some(msg) = cache_msg {
                            l.push(msg);
                        }
                    }
                }
                Err(e) => {
                    if let Ok(mut l) = logs.lock() {
                        l.push(format!("[index] {e}"));
                    }
                }
            }
            indexing.store(false, Ordering::SeqCst);
        });
    }

    fn run_search(&mut self) {
        let q = self.search_query.trim().to_string();
        if let Ok(guard) = self.graph.lock() {
            if let Some(ref g) = *guard {
                let hits = g.search(&q, None, 15);
                if hits.is_empty() {
                    self.search_results = "No matching nodes found.".into();
                } else {
                    self.search_results = hits
                        .iter()
                        .map(|n| format!("[{:?}] {}  ({}:{})", n.kind, n.label, n.file, n.line))
                        .collect::<Vec<_>>()
                        .join("\n");
                }
                self.log(format!("[search] Query '{q}' -> {} results", hits.len()));
            } else {
                self.search_results = "No graph loaded. Click 'Index Workspace' first.".into();
            }
        }
    }
}

#[derive(Clone, Copy)]
enum McpScope {
    Local,
    Global,
}

impl McpScope {
    fn label(self) -> &'static str {
        match self {
            McpScope::Local => "Local",
            McpScope::Global => "Global",
        }
    }

    fn dir_name(self) -> &'static str {
        match self {
            McpScope::Local => "antigravity",
            McpScope::Global => "config",
        }
    }
}

fn mcp_config_path(scope: McpScope) -> Option<PathBuf> {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
    Some(
        PathBuf::from(home)
            .join(".gemini")
            .join(scope.dir_name())
            .join("mcp_config.json"),
    )
}

fn is_mcp_injected(scope: McpScope) -> bool {
    let Some(path) = mcp_config_path(scope) else {
        return false;
    };
    let Ok(raw) = fs::read_to_string(path) else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    val.get("mcpServers")
        .and_then(|s| s.get("graphify"))
        .is_some()
}

fn set_mcp_injection(scope: McpScope, inject: bool) -> Result<PathBuf, String> {
    let path = mcp_config_path(scope).ok_or("Could not resolve home directory")?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed to create dir: {e}"))?;
    }

    let mut root: Value = if path.exists() {
        let raw = fs::read_to_string(&path).map_err(|e| format!("Failed to read config: {e}"))?;
        if raw.trim().is_empty() {
            json!({ "mcpServers": {} })
        } else {
            serde_json::from_str(&raw).map_err(|e| format!("Invalid JSON in mcp_config.json: {e}"))?
        }
    } else {
        json!({ "mcpServers": {} })
    };

    let obj = root
        .as_object_mut()
        .ok_or("mcp_config.json root must be a JSON object")?;
    if !obj.contains_key("mcpServers") {
        obj.insert("mcpServers".to_string(), json!({}));
    }
    let servers = obj
        .get_mut("mcpServers")
        .and_then(|v| v.as_object_mut())
        .ok_or("mcpServers must be a JSON object")?;

    if inject {
        let exe = std::env::current_exe()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| "graphify-mcp.exe".into());
        servers.insert(
            "graphify".to_string(),
            json!({
                "command": exe,
                "args": ["--stdio"]
            }),
        );
    } else {
        servers.remove("graphify");
    }

    let formatted =
        serde_json::to_string_pretty(&root).map_err(|e| format!("Failed to serialize: {e}"))?;
    fs::write(&path, formatted).map_err(|e| format!("Failed to write config: {e}"))?;
    Ok(path)
}

impl eframe::App for GraphifyApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        ctx.request_repaint_after(std::time::Duration::from_millis(250));

        let is_running = self.running.load(Ordering::SeqCst);
        let is_indexing = self.indexing.load(Ordering::SeqCst);

        egui::TopBottomPanel::top("header").show(ctx, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.heading("Graphify MCP");
                ui.separator();

                let (status_text, status_color) = if is_running {
                    (
                        format!("RUNNING  127.0.0.1:{}", self.port),
                        egui::Color32::from_rgb(70, 210, 120),
                    )
                } else {
                    ("STOPPED".to_string(), egui::Color32::from_rgb(220, 90, 90))
                };
                ui.colored_label(status_color, egui::RichText::new(status_text).strong());

                ui.separator();
                if self.local_injected {
                    ui.colored_label(
                        egui::Color32::from_rgb(70, 210, 120),
                        egui::RichText::new("Local: INJECTED").strong(),
                    );
                } else {
                    ui.weak("Local: OFF");
                }
                ui.separator();
                if self.global_injected {
                    ui.colored_label(
                        egui::Color32::from_rgb(70, 210, 120),
                        egui::RichText::new("Global: INJECTED").strong(),
                    );
                } else {
                    ui.weak("Global: OFF");
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled(is_running, egui::Button::new("Stop"))
                        .clicked()
                    {
                        self.stop_server();
                    }
                    if ui
                        .add_enabled(!is_running, egui::Button::new("Start"))
                        .clicked()
                    {
                        self.start_server();
                    }
                    ui.separator();
                    let global_label = if self.global_injected {
                        "Uninject Global"
                    } else {
                        "Inject Global"
                    };
                    if ui.button(global_label).clicked() {
                        self.toggle_mcp(McpScope::Global);
                    }
                    let local_label = if self.local_injected {
                        "Uninject Local"
                    } else {
                        "Inject Local"
                    };
                    if ui.button(local_label).clicked() {
                        self.toggle_mcp(McpScope::Local);
                    }
                });
            });
            ui.add_space(6.0);
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.group(|ui| {
                ui.label(egui::RichText::new("Workspace Indexer").strong());
                ui.horizontal(|ui| {
                    ui.label("Path:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.workspace_path)
                            .hint_text("Browse or paste any project folder path...")
                            .desired_width(ui.available_width() - 280.0),
                    );
                    if ui.button("Browse...").clicked() {
                        self.browse_folder();
                    }
                    let btn_label = if is_indexing {
                        "Indexing..."
                    } else {
                        "Index Workspace"
                    };
                    let can_index = !is_indexing && !self.workspace_path.trim().is_empty();
                    if ui
                        .add_enabled(can_index, egui::Button::new(btn_label))
                        .clicked()
                    {
                        self.start_index();
                    }
                    if ui.button("Reset").clicked() {
                        self.reset_all();
                    }
                });

                ui.horizontal(|ui| {
                    ui.label("Ignore:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.ignore_patterns)
                            .hint_text("Comma-separated folders to skip (e.g. build, dist, node_modules)")
                            .desired_width(ui.available_width() - 10.0),
                    );
                });

                let total = self.progress_total.load(Ordering::SeqCst);
                let done = self.progress_done.load(Ordering::SeqCst);
                if is_indexing || total > 0 {
                    let cur_file = self
                        .progress_file
                        .lock()
                        .map(|s| s.clone())
                        .unwrap_or_default();
                    let (frac, label) = if total > 0 {
                        let f = (done as f32 / total as f32).clamp(0.0, 1.0);
                        if is_indexing {
                            (
                                f,
                                format!("{:.0}% ({done}/{total} files)  {cur_file}", f * 100.0),
                            )
                        } else {
                            (1.0, format!("100% ({done}/{total} files) — Complete"))
                        }
                    } else {
                        (0.0, "Discovering files...".to_string())
                    };
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::ProgressBar::new(frac)
                                .text(label)
                                .animate(is_indexing)
                                .desired_width(ui.available_width() - if is_indexing { 80.0 } else { 10.0 }),
                        );
                        if is_indexing && ui.button("Cancel").clicked() {
                            self.cancel_index.store(true, Ordering::SeqCst);
                            self.log("[index] Cancelling scan...");
                        }
                    });
                }

                if let Ok(guard) = self.graph.lock() {
                    if let Some(ref g) = *guard {
                        let s = g.stats();
                        let mut langs: Vec<_> = s.files_by_language.iter().collect();
                        langs.sort_by(|a, b| b.1.cmp(a.1));
                        let lang_str = langs
                            .into_iter()
                            .map(|(k, v)| format!("{k}: {v}"))
                            .collect::<Vec<_>>()
                            .join(", ");
                        ui.horizontal_wrapped(|ui| {
                            ui.label(format!("Nodes: {}", s.total_nodes));
                            ui.separator();
                            ui.label(format!("Edges: {}", s.total_edges));
                            ui.separator();
                            ui.label(format!("Languages: {lang_str}"));
                        });
                    } else {
                        ui.weak("No graph loaded yet.");
                    }
                }
            });

            ui.add_space(6.0);

            ui.group(|ui| {
                ui.label(egui::RichText::new("Quick Node Search").strong());
                ui.horizontal(|ui| {
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.search_query)
                            .hint_text("Search function, file, struct, table...")
                            .desired_width(ui.available_width() - 90.0),
                    );
                    if (resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                        || ui.button("Search").clicked()
                    {
                        self.run_search();
                    }
                });
                if !self.search_results.is_empty() {
                    egui::ScrollArea::vertical()
                        .id_salt("search_scroll")
                        .max_height(110.0)
                        .show(ui, |ui| {
                            ui.monospace(&self.search_results);
                        });
                }
            });

            ui.add_space(6.0);

            ui.group(|ui| {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Live Activity Log").strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Clear").clicked()
                            && let Ok(mut logs) = self.logs.lock()
                        {
                            logs.clear();
                        }
                        if !self.status_note.is_empty() {
                            ui.weak(&self.status_note);
                        }
                    });
                });
                ui.separator();

                egui::ScrollArea::vertical()
                    .id_salt("log_scroll")
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        if let Ok(logs) = self.logs.lock() {
                            for line in logs.iter() {
                                ui.monospace(line);
                            }
                        }
                    });
            });
        });
    }
}

pub fn run_gui() -> Result<(), String> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([840.0, 560.0])
            .with_min_inner_size([680.0, 420.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Graphify MCP",
        options,
        Box::new(|cc| Ok(Box::new(GraphifyApp::new(cc)))),
    )
    .map_err(|e| format!("GUI error: {e}"))
}
