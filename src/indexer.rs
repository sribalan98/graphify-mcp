use crate::graph::{EdgeKind, GraphNode, KnowledgeGraph, NodeKind};
use ignore::WalkBuilder;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tree_sitter::{Language, Node, Parser};

pub struct ProgressTracker {
    pub total: Arc<AtomicUsize>,
    pub done: Arc<AtomicUsize>,
    pub current_file: Arc<Mutex<String>>,
    pub cancel: Arc<AtomicBool>,
}

#[derive(Debug, Clone, Copy)]
enum LangKind {
    Rust,
    Lua,
    Python,
    JavaScript,
    TypeScript,
    Tsx,
    Markdown,
    Sql,
}

impl LangKind {
    fn from_extension(ext: &str) -> Option<Self> {
        match ext.to_ascii_lowercase().as_str() {
            "rs" => Some(Self::Rust),
            "lua" => Some(Self::Lua),
            "py" => Some(Self::Python),
            "js" | "mjs" | "cjs" => Some(Self::JavaScript),
            "ts" => Some(Self::TypeScript),
            "tsx" | "jsx" => Some(Self::Tsx),
            "md" | "markdown" => Some(Self::Markdown),
            "sql" => Some(Self::Sql),
            _ => None,
        }
    }

    fn as_str(&self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Lua => "lua",
            Self::Python => "python",
            Self::JavaScript => "javascript",
            Self::TypeScript => "typescript",
            Self::Tsx => "tsx",
            Self::Markdown => "markdown",
            Self::Sql => "sql",
        }
    }

    fn ts_language(&self) -> Option<Language> {
        match self {
            Self::Rust => Some(tree_sitter_rust::LANGUAGE.into()),
            Self::Lua => Some(tree_sitter_lua::LANGUAGE.into()),
            Self::Python => Some(tree_sitter_python::LANGUAGE.into()),
            Self::JavaScript => Some(tree_sitter_javascript::LANGUAGE.into()),
            Self::TypeScript => Some(tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()),
            Self::Tsx => Some(tree_sitter_typescript::LANGUAGE_TSX.into()),
            Self::Markdown | Self::Sql => None,
        }
    }
}

struct PendingCall {
    caller_id: String,
    callee_name: String,
}

pub fn index_directory(root: &Path) -> Result<KnowledgeGraph, String> {
    index_directory_with_progress(root, None, &[])
}

fn is_ignored_dir(name: &str, custom_ignores: &[String]) -> bool {
    let default_ignored = matches!(
        name,
        ".git" | "node_modules" | "target" | "dist" | "build" | "__pycache__" | ".venv" | "venv"
    );
    default_ignored || custom_ignores.iter().any(|ig| ig.eq_ignore_ascii_case(name))
}

pub fn index_directory_with_progress(
    root: &Path,
    progress: Option<&ProgressTracker>,
    custom_ignores: &[String],
) -> Result<KnowledgeGraph, String> {
    if !root.exists() {
        return Err(format!("Path does not exist: {}", root.display()));
    }
    let abs_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut graph = KnowledgeGraph::new(abs_root.to_string_lossy().to_string());

    let mut symbol_index: HashMap<String, Vec<String>> = HashMap::new();
    let mut pending_calls: Vec<PendingCall> = Vec::new();
    let mut pending_imports: Vec<(String, String)> = Vec::new();

    // Pass 1: collect indexable files so we know exact total for percentage progress
    let mut files_to_index: Vec<(PathBuf, LangKind)> = Vec::new();
    let ignores_owned: Vec<String> = custom_ignores.to_vec();
    let walker = WalkBuilder::new(&abs_root)
        .hidden(true)
        .git_ignore(true)
        .git_global(true)
        .filter_entry(move |e| {
            if let Some(name) = e.file_name().to_str()
                && is_ignored_dir(name, &ignores_owned)
            {
                return false;
            }
            true
        })
        .build();

    for entry in walker.flatten() {
        if let Some(p) = progress
            && p.cancel.load(Ordering::SeqCst)
        {
            return Err("Indexing cancelled by user.".into());
        }
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        let Some(lang) = LangKind::from_extension(ext) else {
            continue;
        };
        files_to_index.push((path.to_path_buf(), lang));
    }

    if let Some(p) = progress {
        p.total.store(files_to_index.len(), Ordering::SeqCst);
        p.done.store(0, Ordering::SeqCst);
    }

    // Pass 2: parse files and update progress
    for (idx, (path, lang)) in files_to_index.into_iter().enumerate() {
        if let Some(p) = progress {
            if p.cancel.load(Ordering::SeqCst) {
                return Err("Indexing cancelled by user.".into());
            }
            if let Ok(mut cur) = p.current_file.lock() {
                *cur = path
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default();
            }
        }

        let Ok(source) = fs::read_to_string(&path) else {
            if let Some(p) = progress {
                p.done.store(idx + 1, Ordering::SeqCst);
            }
            continue;
        };
        if source.len() > 2 * 1024 * 1024 {
            if let Some(p) = progress {
                p.done.store(idx + 1, Ordering::SeqCst);
            }
            continue;
        }

        let rel_path = path
            .strip_prefix(&abs_root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");

        let file_id = format!("file:{rel_path}");
        graph.add_node(GraphNode {
            id: file_id.clone(),
            label: path
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| rel_path.clone()),
            kind: NodeKind::File,
            file: rel_path.clone(),
            line: 1,
            language: lang.as_str().to_string(),
            metadata: HashMap::new(),
        });

        match lang {
            LangKind::Markdown => index_markdown(&rel_path, &file_id, &source, &mut graph),
            LangKind::Sql => index_sql(&rel_path, &file_id, &source, &mut graph, &mut symbol_index),
            _ => {
                if let Some(ts_lang) = lang.ts_language() {
                    index_ast(
                        lang,
                        ts_lang,
                        &rel_path,
                        &file_id,
                        &source,
                        &mut graph,
                        &mut symbol_index,
                        &mut pending_calls,
                        &mut pending_imports,
                    );
                }
            }
        }

        if let Some(p) = progress {
            p.done.store(idx + 1, Ordering::SeqCst);
        }
    }

    // Resolve call edges against known function/symbol definitions
    for call in pending_calls {
        let short = call
            .callee_name
            .rsplit(['.', ':', '/'])
            .next()
            .unwrap_or(&call.callee_name);
        if let Some(targets) = symbol_index.get(short) {
            for target_id in targets {
                graph.add_edge(call.caller_id.clone(), target_id.clone(), EdgeKind::Calls);
            }
        }
    }

    // Resolve import edges against files or modules
    for (file_id, target_name) in pending_imports {
        let norm = target_name.trim_matches(['"', '\'', ' ']).replace('\\', "/");
        let base = norm.rsplit('/').next().unwrap_or(&norm);
        if let Some(targets) = symbol_index.get(base) {
            for t in targets {
                graph.add_edge(file_id.clone(), t.clone(), EdgeKind::Imports);
            }
        } else {
            let mod_id = format!("module:{norm}");
            graph.add_node(GraphNode {
                id: mod_id.clone(),
                label: norm.clone(),
                kind: NodeKind::Module,
                file: String::new(),
                line: 0,
                language: String::new(),
                metadata: HashMap::new(),
            });
            graph.add_edge(file_id, mod_id, EdgeKind::Imports);
        }
    }

    Ok(graph)
}

#[allow(clippy::too_many_arguments)]
fn index_ast(
    lang: LangKind,
    ts_lang: Language,
    rel_path: &str,
    file_id: &str,
    source: &str,
    graph: &mut KnowledgeGraph,
    symbol_index: &mut HashMap<String, Vec<String>>,
    pending_calls: &mut Vec<PendingCall>,
    pending_imports: &mut Vec<(String, String)>,
) {
    let mut parser = Parser::new();
    if parser.set_language(&ts_lang).is_err() {
        return;
    }
    let Some(tree) = parser.parse(source, None) else {
        return;
    };
    let bytes = source.as_bytes();
    let root = tree.root_node();

    visit_node(
        lang,
        root,
        bytes,
        rel_path,
        file_id,
        file_id,
        graph,
        symbol_index,
        pending_calls,
        pending_imports,
    );
}

#[allow(clippy::too_many_arguments)]
fn visit_node(
    lang: LangKind,
    node: Node,
    bytes: &[u8],
    rel_path: &str,
    file_id: &str,
    current_scope: &str,
    graph: &mut KnowledgeGraph,
    symbol_index: &mut HashMap<String, Vec<String>>,
    pending_calls: &mut Vec<PendingCall>,
    pending_imports: &mut Vec<(String, String)>,
) {
    let kind = node.kind();
    let line = node.start_position().row + 1;
    let mut next_scope = current_scope.to_string();

    if is_function_node(kind) {
        if let Some(name) = extract_name(node, bytes) {
            let fn_id = format!("fn:{rel_path}:{name}:{line}");
            graph.add_node(GraphNode {
                id: fn_id.clone(),
                label: name.clone(),
                kind: NodeKind::Function,
                file: rel_path.to_string(),
                line,
                language: lang.as_str().to_string(),
                metadata: HashMap::new(),
            });
            graph.add_edge(current_scope, fn_id.clone(), EdgeKind::Defines);
            symbol_index.entry(name).or_default().push(fn_id.clone());
            next_scope = fn_id;
        }
    } else if is_type_node(kind) {
        if let Some(name) = extract_name(node, bytes) {
            let ty_id = format!("type:{rel_path}:{name}:{line}");
            graph.add_node(GraphNode {
                id: ty_id.clone(),
                label: name.clone(),
                kind: NodeKind::StructOrClass,
                file: rel_path.to_string(),
                line,
                language: lang.as_str().to_string(),
                metadata: HashMap::new(),
            });
            graph.add_edge(current_scope, ty_id.clone(), EdgeKind::Defines);
            symbol_index.entry(name).or_default().push(ty_id.clone());
            next_scope = ty_id;
        }
    } else if is_call_node(kind) {
        if let Some(callee) = extract_callee(node, bytes) {
            pending_calls.push(PendingCall {
                caller_id: current_scope.to_string(),
                callee_name: callee,
            });
        }
    } else if is_import_node(kind) {
        if let Ok(text) = node.utf8_text(bytes) {
            let cleaned = text
                .lines()
                .next()
                .unwrap_or("")
                .trim()
                .trim_end_matches(';');
            if !cleaned.is_empty() {
                pending_imports.push((file_id.to_string(), cleaned.to_string()));
            }
        }
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        visit_node(
            lang,
            child,
            bytes,
            rel_path,
            file_id,
            &next_scope,
            graph,
            symbol_index,
            pending_calls,
            pending_imports,
        );
    }
}

fn is_function_node(kind: &str) -> bool {
    matches!(
        kind,
        "function_item"
            | "function_definition"
            | "function_declaration"
            | "method_definition"
            | "function_statement"
            | "local_function_statement"
    )
}

fn is_type_node(kind: &str) -> bool {
    matches!(
        kind,
        "struct_item"
            | "enum_item"
            | "trait_item"
            | "impl_item"
            | "class_definition"
            | "class_declaration"
            | "interface_declaration"
    )
}

fn is_call_node(kind: &str) -> bool {
    matches!(
        kind,
        "call_expression" | "call" | "function_call" | "method_call_expression"
    )
}

fn is_import_node(kind: &str) -> bool {
    matches!(
        kind,
        "use_declaration" | "import_statement" | "import_from_statement" | "import_declaration"
    )
}

fn extract_name(node: Node, bytes: &[u8]) -> Option<String> {
    if let Some(name_node) = node.child_by_field_name("name") {
        return name_node
            .utf8_text(bytes)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
    }
    if let Some(ty_node) = node.child_by_field_name("type") {
        return ty_node
            .utf8_text(bytes)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if matches!(
            child.kind(),
            "identifier" | "type_identifier" | "property_identifier"
        ) {
            return child
                .utf8_text(bytes)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
        }
    }
    None
}

fn extract_callee(node: Node, bytes: &[u8]) -> Option<String> {
    let target = node
        .child_by_field_name("function")
        .or_else(|| node.child_by_field_name("name"))
        .or_else(|| node.child(0))?;
    let text = target.utf8_text(bytes).ok()?.trim();
    if text.is_empty() || text.len() > 80 {
        return None;
    }
    Some(text.to_string())
}

fn index_markdown(rel_path: &str, file_id: &str, source: &str, graph: &mut KnowledgeGraph) {
    for (idx, line) in source.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            let title = trimmed.trim_start_matches('#').trim();
            if !title.is_empty() {
                let line_no = idx + 1;
                let sec_id = format!("doc:{rel_path}:{line_no}");
                graph.add_node(GraphNode {
                    id: sec_id.clone(),
                    label: title.to_string(),
                    kind: NodeKind::DocumentSection,
                    file: rel_path.to_string(),
                    line: line_no,
                    language: "markdown".to_string(),
                    metadata: HashMap::new(),
                });
                graph.add_edge(file_id, sec_id, EdgeKind::Contains);
            }
        }
    }
}

fn index_sql(
    rel_path: &str,
    file_id: &str,
    source: &str,
    graph: &mut KnowledgeGraph,
    symbol_index: &mut HashMap<String, Vec<String>>,
) {
    let mut current_table: Option<String> = None;
    for (idx, line) in source.lines().enumerate() {
        let line_no = idx + 1;
        let upper = line.to_ascii_uppercase();
        if let Some(pos) = upper.find("CREATE TABLE") {
            let rest = line[pos + "CREATE TABLE".len()..].trim();
            let rest = rest
                .strip_prefix("IF NOT EXISTS")
                .or_else(|| rest.strip_prefix("if not exists"))
                .unwrap_or(rest)
                .trim();
            let name = rest
                .split(['(', ' ', '`', '"', ';'])
                .find(|s| !s.is_empty())
                .unwrap_or("");
            if !name.is_empty() {
                let tbl_id = format!("table:{name}");
                graph.add_node(GraphNode {
                    id: tbl_id.clone(),
                    label: name.to_string(),
                    kind: NodeKind::Table,
                    file: rel_path.to_string(),
                    line: line_no,
                    language: "sql".to_string(),
                    metadata: HashMap::new(),
                });
                graph.add_edge(file_id, tbl_id.clone(), EdgeKind::Defines);
                symbol_index
                    .entry(name.to_string())
                    .or_default()
                    .push(tbl_id.clone());
                current_table = Some(tbl_id);
            }
        } else if let Some(ref tbl_id) = current_table
            && let Some(pos) = upper.find("REFERENCES")
        {
            let rest = line[pos + "REFERENCES".len()..].trim();
            let ref_name = rest
                .split(['(', ' ', '`', '"'])
                .find(|s| !s.is_empty())
                .unwrap_or("");
            if !ref_name.is_empty() {
                graph.add_edge(tbl_id.clone(), format!("table:{ref_name}"), EdgeKind::ForeignKey);
            }
        }
    }
}
