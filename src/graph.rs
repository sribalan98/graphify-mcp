use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    File,
    Function,
    StructOrClass,
    Module,
    Table,
    DocumentSection,
    Symbol,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphNode {
    pub id: String,
    pub label: String,
    pub kind: NodeKind,
    #[serde(default)]
    pub file: String,
    #[serde(default)]
    pub line: usize,
    #[serde(default)]
    pub language: String,
    #[serde(default)]
    pub metadata: HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum EdgeKind {
    Defines,
    Calls,
    Imports,
    References,
    Contains,
    ForeignKey,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphEdge {
    pub source: String,
    pub target: String,
    pub kind: EdgeKind,
    #[serde(default)]
    pub weight: f32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct KnowledgeGraph {
    pub root: String,
    pub nodes: HashMap<String, GraphNode>,
    pub edges: Vec<GraphEdge>,
    #[serde(skip)]
    outgoing: HashMap<String, Vec<usize>>,
    #[serde(skip)]
    incoming: HashMap<String, Vec<usize>>,
    #[serde(skip)]
    edge_set: HashSet<(String, String, EdgeKind)>,
}

#[derive(Debug, Serialize)]
pub struct GraphStats {
    pub root: String,
    pub total_nodes: usize,
    pub total_edges: usize,
    pub nodes_by_kind: HashMap<String, usize>,
    pub edges_by_kind: HashMap<String, usize>,
    pub files_by_language: HashMap<String, usize>,
}

#[derive(Debug, Serialize)]
pub struct NeighborInfo {
    pub direction: String,
    pub edge_kind: EdgeKind,
    pub node: GraphNode,
}

impl KnowledgeGraph {
    pub fn new(root: impl Into<String>) -> Self {
        Self {
            root: root.into(),
            ..Default::default()
        }
    }

    pub fn add_node(&mut self, node: GraphNode) {
        self.nodes.insert(node.id.clone(), node);
    }

    pub fn add_edge(&mut self, source: impl Into<String>, target: impl Into<String>, kind: EdgeKind) {
        let source = source.into();
        let target = target.into();
        if source == target {
            return;
        }
        let key = (source.clone(), target.clone(), kind.clone());
        if self.edge_set.contains(&key) {
            return;
        }
        self.edge_set.insert(key);
        let idx = self.edges.len();
        self.outgoing.entry(source.clone()).or_default().push(idx);
        self.incoming.entry(target.clone()).or_default().push(idx);
        self.edges.push(GraphEdge {
            source,
            target,
            kind,
            weight: 1.0,
        });
    }

    pub fn rebuild_indices(&mut self) {
        self.outgoing.clear();
        self.incoming.clear();
        self.edge_set.clear();
        for (idx, edge) in self.edges.iter().enumerate() {
            self.edge_set
                .insert((edge.source.clone(), edge.target.clone(), edge.kind.clone()));
            self.outgoing.entry(edge.source.clone()).or_default().push(idx);
            self.incoming.entry(edge.target.clone()).or_default().push(idx);
        }
    }

    pub fn save_json(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("Failed to create dir: {e}"))?;
        }
        let data = serde_json::to_string_pretty(self)
            .map_err(|e| format!("Failed to serialize graph: {e}"))?;
        fs::write(path, data).map_err(|e| format!("Failed to write {}: {e}", path.display()))
    }

    pub fn load_json(path: &Path) -> Result<Self, String> {
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
        let mut graph: KnowledgeGraph =
            serde_json::from_str(&raw).map_err(|e| format!("Invalid graph JSON: {e}"))?;
        graph.rebuild_indices();
        Ok(graph)
    }

    /// Returns the shared cache file path (`~/.graphify/active_graph.json`) used
    /// to share the latest indexed graph between the GUI and `--stdio` MCP servers.
    pub fn default_cache_path() -> Option<PathBuf> {
        let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
        Some(PathBuf::from(home).join(".graphify").join("active_graph.json"))
    }

    pub fn stats(&self) -> GraphStats {
        let mut nodes_by_kind = HashMap::new();
        let mut files_by_language = HashMap::new();
        for node in self.nodes.values() {
            let kind_key = format!("{:?}", node.kind).to_lowercase();
            *nodes_by_kind.entry(kind_key).or_insert(0) += 1;
            if node.kind == NodeKind::File && !node.language.is_empty() {
                *files_by_language.entry(node.language.clone()).or_insert(0) += 1;
            }
        }
        let mut edges_by_kind = HashMap::new();
        for edge in &self.edges {
            let kind_key = format!("{:?}", edge.kind).to_lowercase();
            *edges_by_kind.entry(kind_key).or_insert(0) += 1;
        }
        GraphStats {
            root: self.root.clone(),
            total_nodes: self.nodes.len(),
            total_edges: self.edges.len(),
            nodes_by_kind,
            edges_by_kind,
            files_by_language,
        }
    }

    pub fn search(&self, query: &str, kind_filter: Option<&NodeKind>, limit: usize) -> Vec<&GraphNode> {
        let q = query.to_lowercase();
        let mut matches: Vec<&GraphNode> = self
            .nodes
            .values()
            .filter(|n| {
                if let Some(k) = kind_filter
                    && &n.kind != k
                {
                    return false;
                }
                q.is_empty()
                    || n.label.to_lowercase().contains(&q)
                    || n.id.to_lowercase().contains(&q)
                    || n.file.to_lowercase().contains(&q)
            })
            .collect();

        matches.sort_by(|a, b| {
            let a_exact = a.label.eq_ignore_ascii_case(query);
            let b_exact = b.label.eq_ignore_ascii_case(query);
            b_exact
                .cmp(&a_exact)
                .then_with(|| a.label.len().cmp(&b.label.len()))
                .then_with(|| a.id.cmp(&b.id))
        });
        matches.truncate(limit);
        matches
    }

    pub fn neighbors(&self, node_id: &str) -> Vec<NeighborInfo> {
        let mut out = Vec::new();
        if let Some(indices) = self.outgoing.get(node_id) {
            for &idx in indices {
                let edge = &self.edges[idx];
                if let Some(target) = self.nodes.get(&edge.target) {
                    out.push(NeighborInfo {
                        direction: "outgoing".to_string(),
                        edge_kind: edge.kind.clone(),
                        node: target.clone(),
                    });
                }
            }
        }
        if let Some(indices) = self.incoming.get(node_id) {
            for &idx in indices {
                let edge = &self.edges[idx];
                if let Some(source) = self.nodes.get(&edge.source) {
                    out.push(NeighborInfo {
                        direction: "incoming".to_string(),
                        edge_kind: edge.kind.clone(),
                        node: source.clone(),
                    });
                }
            }
        }
        out
    }

    pub fn trace_path(&self, from_id: &str, to_id: &str, max_depth: usize) -> Option<Vec<String>> {
        if !self.nodes.contains_key(from_id) || !self.nodes.contains_key(to_id) {
            return None;
        }
        if from_id == to_id {
            return Some(vec![from_id.to_string()]);
        }

        let mut visited: HashSet<String> = HashSet::new();
        let mut parent: HashMap<String, String> = HashMap::new();
        let mut queue: VecDeque<(String, usize)> = VecDeque::new();

        visited.insert(from_id.to_string());
        queue.push_back((from_id.to_string(), 0));

        while let Some((curr, depth)) = queue.pop_front() {
            if depth >= max_depth {
                continue;
            }
            if let Some(indices) = self.outgoing.get(&curr) {
                for &idx in indices {
                    let next = &self.edges[idx].target;
                    if !visited.contains(next) {
                        visited.insert(next.clone());
                        parent.insert(next.clone(), curr.clone());
                        if next == to_id {
                            let mut path = vec![to_id.to_string()];
                            let mut p = to_id;
                            while let Some(prev) = parent.get(p) {
                                path.push(prev.clone());
                                p = prev;
                            }
                            path.reverse();
                            return Some(path);
                        }
                        queue.push_back((next.clone(), depth + 1));
                    }
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_graph_neighbors_and_path() {
        let mut g = KnowledgeGraph::new("test");
        g.add_node(GraphNode {
            id: "a".into(),
            label: "alpha".into(),
            kind: NodeKind::Function,
            file: "main.rs".into(),
            line: 1,
            language: "rust".into(),
            metadata: HashMap::new(),
        });
        g.add_node(GraphNode {
            id: "b".into(),
            label: "beta".into(),
            kind: NodeKind::Function,
            file: "main.rs".into(),
            line: 10,
            language: "rust".into(),
            metadata: HashMap::new(),
        });
        g.add_node(GraphNode {
            id: "c".into(),
            label: "gamma".into(),
            kind: NodeKind::Function,
            file: "lib.rs".into(),
            line: 5,
            language: "rust".into(),
            metadata: HashMap::new(),
        });
        g.add_edge("a", "b", EdgeKind::Calls);
        g.add_edge("b", "c", EdgeKind::Calls);

        assert_eq!(g.neighbors("a").len(), 1);
        assert_eq!(
            g.trace_path("a", "c", 5),
            Some(vec!["a".into(), "b".into(), "c".into()])
        );
    }
}
