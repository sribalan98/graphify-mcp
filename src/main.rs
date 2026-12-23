#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod graph;
mod indexer;
mod mcp;
mod ui;

use std::env;
use std::path::PathBuf;
use std::process;

fn main() {
    let args: Vec<String> = env::args().collect();

    // Quick CLI indexing mode: graphify-mcp --index <dir> [out.json]
    if args.get(1).map(|s| s.as_str()) == Some("--index") {
        let Some(dir) = args.get(2) else {
            eprintln!("Usage: graphify-mcp --index <directory> [output.json]");
            process::exit(1);
        };
        let out_path = args.get(3).map(PathBuf::from);
        match indexer::index_directory(&PathBuf::from(dir)) {
            Ok(g) => {
                let stats = g.stats();
                if let Some(p) = out_path
                    && let Err(e) = g.save_json(&p)
                {
                    eprintln!("Error saving graph: {e}");
                    process::exit(1);
                }
                println!("{}", serde_json::to_string_pretty(&stats).unwrap());
                return;
            }
            Err(e) => {
                eprintln!("Indexing failed: {e}");
                process::exit(1);
            }
        }
    }

    // Headless stdio MCP mode for Antigravity / Claude Code / Cursor
    if args.iter().any(|a| a == "--stdio") {
        let initial_root = args
            .iter()
            .skip(1)
            .find(|a| !a.starts_with('-'))
            .map(PathBuf::from);

        if let Err(e) = mcp::run_stdio_server(initial_root) {
            eprintln!("graphify-mcp error: {e}");
            process::exit(1);
        }
        return;
    }

    // Default: launch native Rust dashboard UI
    if let Err(e) = ui::run_gui() {
        eprintln!("graphify-mcp UI error: {e}");
        process::exit(1);
    }
}
