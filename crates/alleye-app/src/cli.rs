//! Headless CLI and minimal stdio MCP server (zero extra dependencies, 0% GPU).
//!
//! Token usage note:
//! - CLI (`--search`, `--stats`) adds 0 tool-schema tokens on idle turns and outputs compact TSV.
//! - MCP (`--mcp`) keeps the index hot in RAM (2–5 ms queries, auto-reloads on `alleye.db` mtime
//!   change) with only 2 compact tools (< 250 tokens schema).

use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use alleye_core::{FileIndex, SearchQuery};

#[link(name = "kernel32")]
extern "system" {
    fn AttachConsole(dw_process_id: u32) -> i32;
    fn GetFileType(h_file: *mut core::ffi::c_void) -> u32;
    fn GetStdHandle(n_std_handle: u32) -> *mut core::ffi::c_void;
}

const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
const FILE_TYPE_UNKNOWN: u32 = 0x0000;
const ATTACH_PARENT_PROCESS: u32 = u32::MAX;

fn ensure_console_if_unredirected() {
    unsafe {
        let h_out = GetStdHandle(STD_OUTPUT_HANDLE);
        if h_out.is_null() || GetFileType(h_out) == FILE_TYPE_UNKNOWN {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

fn default_db_path() -> PathBuf {
    if let Some(env_db) = std::env::var_os("ALLEYE_DB") {
        if !env_db.is_empty() {
            return PathBuf::from(env_db);
        }
    }
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
    {
        let portable_db = dir.join("data").join("alleye.db");
        if dir.join("portable.txt").exists() || portable_db.exists() {
            return portable_db;
        }
    }
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("Alleye").join("alleye.db")
}

fn count_pc_nas(idx: &FileIndex) -> (usize, usize) {
    let mut pc = 0usize;
    let mut nas = 0usize;
    let sources = idx.sources();
    for rec in idx.entries() {
        if rec.is_deleted() {
            continue;
        }
        let is_nas = sources
            .get(rec.source_id as usize)
            .map(|s| s.kind.is_nas())
            .unwrap_or(false);
        if is_nas {
            nas += 1;
        } else {
            pc += 1;
        }
    }
    (pc, nas)
}

fn print_usage() {
    println!("Alleye CLI / MCP v1.2.0");
    println!("  alleye-cli.exe --search <query> [--limit N] [--json] [--db <alleye.db>]");
    println!("  alleye-cli.exe --stats [--db <alleye.db>]");
    println!("  alleye-cli.exe --mcp [--db <alleye.db>]");
    println!("  Alleye.exe --background   (GUI minimized to tray)");
}

#[allow(dead_code)]
pub fn run_cli_main() -> i32 {
    try_run_cli_inner(true).unwrap_or(0)
}

#[allow(dead_code)]
pub fn try_run_cli() -> Option<i32> {
    try_run_cli_inner(false)
}

fn try_run_cli_inner(always_cli: bool) -> Option<i32> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        if always_cli {
            print_usage();
            return Some(0);
        }
        return None;
    }

    let mut mode = None;
    let mut query = String::new();
    let mut limit: usize = 20;
    let mut as_json = false;
    let mut db_override: Option<PathBuf> = None;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--search" | "-s" => {
                mode = Some("search");
                i += 1;
                if i < args.len() {
                    query = args[i].clone();
                }
            }
            "--limit" | "-n" => {
                i += 1;
                if i < args.len() {
                    limit = args[i].parse::<usize>().unwrap_or(20).clamp(1, 200);
                }
            }
            "--json" => as_json = true,
            "--db" => {
                i += 1;
                if i < args.len() {
                    db_override = Some(PathBuf::from(&args[i]));
                }
            }
            "--stats" => mode = Some("stats"),
            "--mcp" => mode = Some("mcp"),
            "--help" | "-h" => mode = Some("help"),
            "--background" | "--minimized" if !always_cli => return None,
            _ => {}
        }
        i += 1;
    }

    let mode = match mode {
        Some(m) => m,
        None if always_cli => "help",
        None => return None,
    };

    if !always_cli && mode != "mcp" {
        ensure_console_if_unredirected();
    }

    let db_path = db_override.unwrap_or_else(default_db_path);
    match mode {
        "help" => {
            print_usage();
            Some(0)
        }
        "stats" => match FileIndex::load(&db_path) {
            Ok(idx) => {
                println!("{}", format_stats(&db_path, &idx));
                Some(0)
            }
            Err(e) => {
                eprintln!("error: failed to load {}: {e}", db_path.display());
                Some(1)
            }
        },
        "search" => match FileIndex::load(&db_path) {
            Ok(idx) => {
                if as_json {
                    println!("{}", format_search_json(&idx, &query, limit));
                } else {
                    print!("{}", format_search_tsv(&idx, &query, limit));
                }
                Some(0)
            }
            Err(e) => {
                eprintln!("error: failed to load {}: {e}", db_path.display());
                Some(1)
            }
        },
        "mcp" => {
            run_mcp_stdio(&db_path);
            Some(0)
        }
        _ => None,
    }
}

fn format_size_short(size: u64, is_dir: bool) -> String {
    if is_dir {
        return "<DIR>".to_string();
    }
    if size >= 1_073_741_824 {
        format!("{:.1}G", size as f64 / 1_073_741_824.0)
    } else if size >= 1_048_576 {
        format!("{:.1}M", size as f64 / 1_048_576.0)
    } else if size >= 1024 {
        format!("{:.0}K", size as f64 / 1024.0)
    } else {
        format!("{size}B")
    }
}

fn format_search_tsv(idx: &FileIndex, raw_query: &str, limit: usize) -> String {
    let q = SearchQuery::parse(raw_query);
    let res = idx.search(&q, limit.clamp(1, 200));
    let sources = idx.sources();
    let mut out = format!(
        "# {} matches ({:.2} ms) | showing {}\n",
        res.total_matches,
        res.elapsed_us as f64 / 1000.0,
        res.hits.len()
    );
    for h in &res.hits {
        let tag = sources
            .get(h.source_id as usize)
            .map(|s| if s.kind.is_nas() { "NAS" } else { "PC" })
            .unwrap_or("?");
        out.push_str(&format!(
            "[{tag}]\t{}\t{}\n",
            format_size_short(h.size, h.is_dir),
            h.full_path
        ));
    }
    out
}

fn format_search_json(idx: &FileIndex, raw_query: &str, limit: usize) -> String {
    let q = SearchQuery::parse(raw_query);
    let res = idx.search(&q, limit.clamp(1, 200));
    let sources = idx.sources();
    let mut out = format!(
        "{{\"total\":{},\"ms\":{:.2},\"hits\":[",
        res.total_matches,
        res.elapsed_us as f64 / 1000.0
    );
    for (i, h) in res.hits.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let tag = sources
            .get(h.source_id as usize)
            .map(|s| if s.kind.is_nas() { "NAS" } else { "PC" })
            .unwrap_or("?");
        out.push_str(&format!(
            "{{\"src\":\"{tag}\",\"dir\":{},\"size\":{},\"path\":\"{}\"}}",
            h.is_dir,
            h.size,
            json_escape(&h.full_path)
        ));
    }
    out.push_str("]}");
    out
}

fn format_stats(db_path: &Path, idx: &FileIndex) -> String {
    let (pc, nas) = count_pc_nas(idx);
    let mut counts = vec![0usize; idx.sources().len()];
    for rec in idx.entries() {
        if !rec.is_deleted() {
            if let Some(c) = counts.get_mut(rec.source_id as usize) {
                *c += 1;
            }
        }
    }
    let mut out = format!(
        "db={} | total={} ({pc} PC, {nas} NAS) | sources={}",
        db_path.display(),
        pc + nas,
        idx.sources().len()
    );
    for (i, src) in idx.sources().iter().enumerate() {
        let tag = if src.kind.is_nas() { "NAS" } else { "PC" };
        out.push_str(&format!("\n[{tag}] {} ({}) = {}", src.label, src.root_path, counts[i]));
    }
    out
}

pub(crate) fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn extract_json_str(json: &str, key: &str) -> Option<String> {
    let pat = format!("\"{key}\"");
    let pos = json.find(&pat)?;
    let rest = &json[pos + pat.len()..];
    let colon = rest.find(':')?;
    let mut chars = rest[colon + 1..].trim_start().chars();
    if chars.next()? != '"' {
        return None;
    }
    let mut val = String::new();
    let mut escaped = false;
    while let Some(c) = chars.next() {
        if escaped {
            match c {
                '"' => val.push('"'),
                '\\' => val.push('\\'),
                '/' => val.push('/'),
                'n' => val.push('\n'),
                'r' => val.push('\r'),
                't' => val.push('\t'),
                'u' => {
                    let hex: String = chars.by_ref().take(4).collect();
                    if let Ok(code) = u32::from_str_radix(&hex, 16) {
                        if let Some(uc) = char::from_u32(code) {
                            val.push(uc);
                        }
                    }
                }
                other => val.push(other),
            }
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == '"' {
            return Some(val);
        } else {
            val.push(c);
        }
    }
    None
}

fn extract_json_u64(json: &str, key: &str) -> Option<u64> {
    let pat = format!("\"{key}\"");
    let pos = json.find(&pat)?;
    let rest = &json[pos + pat.len()..];
    let colon = rest.find(':')?;
    let val = rest[colon + 1..].trim_start();
    let digits: String = val.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<u64>().ok()
}

fn extract_json_id(json: &str) -> String {
    if let Some(pos) = json.find("\"id\"") {
        let rest = &json[pos + 4..];
        if let Some(colon) = rest.find(':') {
            let trimmed = rest[colon + 1..].trim_start();
            if trimmed.starts_with('"') {
                if let Some(s) = extract_json_str(json, "id") {
                    return format!("\"{}\"", json_escape(&s));
                }
            } else {
                let tok: String = trimmed
                    .chars()
                    .take_while(|c| c.is_ascii_digit() || *c == '-')
                    .collect();
                if !tok.is_empty() {
                    return tok;
                }
            }
        }
    }
    "null".to_string()
}

fn file_mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok().and_then(|m| m.modified().ok())
}

fn handle_mcp_line(
    line: &str,
    db_path: &Path,
    cached: &mut Option<(Option<SystemTime>, FileIndex)>,
) -> Option<String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let method = extract_json_str(trimmed, "method").unwrap_or_default();
    if method.starts_with("notifications/") {
        return None;
    }
    let id = extract_json_id(trimmed);

    match method.as_str() {
        "initialize" => Some(format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"protocolVersion\":\"2024-11-05\",\"capabilities\":{{\"tools\":{{}}}},\"serverInfo\":{{\"name\":\"alleye\",\"version\":\"1.2.0\"}}}}}}"
        )),
        "ping" => Some(format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{}}}}")),
        "tools/list" => Some(format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"tools\":[{{\"name\":\"alleye_search\",\"description\":\"Instant PC & NAS file search. Supports pc:, nas:, ext:psd;mp4, path:, !exclude, Vietnamese Unicode.\",\"inputSchema\":{{\"type\":\"object\",\"properties\":{{\"query\":{{\"type\":\"string\"}},\"limit\":{{\"type\":\"integer\",\"default\":20}}}},\"required\":[\"query\"]}}}},{{\"name\":\"alleye_stats\",\"description\":\"Index summary (PC/NAS counts and sources).\",\"inputSchema\":{{\"type\":\"object\",\"properties\":{{}}}}}}]}}}}"
        )),
        "tools/call" => {
            let cur_mtime = file_mtime(db_path);
            let need_reload = match cached {
                Some((m, _)) => *m != cur_mtime,
                None => true,
            };
            if need_reload {
                match FileIndex::load(db_path) {
                    Ok(idx) => *cached = Some((cur_mtime, idx)),
                    Err(e) => {
                        let msg = json_escape(&format!("Failed to load {}: {e}", db_path.display()));
                        return Some(format!(
                            "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"content\":[{{\"type\":\"text\",\"text\":\"{msg}\"}}],\"isError\":true}}}}"
                        ));
                    }
                }
            }
            let (_, idx) = cached.as_ref().unwrap();
            let tool = extract_json_str(trimmed, "name").unwrap_or_default();
            let text = match tool.as_str() {
                "alleye_search" => {
                    let q = extract_json_str(trimmed, "query").unwrap_or_default();
                    let limit = extract_json_u64(trimmed, "limit").unwrap_or(20) as usize;
                    format_search_tsv(idx, &q, limit)
                }
                "alleye_stats" => format_stats(db_path, idx),
                other => {
                    let msg = json_escape(&format!("Unknown tool: {other}"));
                    return Some(format!(
                        "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"content\":[{{\"type\":\"text\",\"text\":\"{msg}\"}}],\"isError\":true}}}}"
                    ));
                }
            };
            Some(format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"content\":[{{\"type\":\"text\",\"text\":\"{}\"}}]}}}}" ,
                json_escape(&text)
            ))
        }
        _ => Some(format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"error\":{{\"code\":-32601,\"message\":\"Method not found\"}}}}"
        )),
    }
}

fn run_mcp_stdio(db_path: &Path) {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let mut cached: Option<(Option<SystemTime>, FileIndex)> = None;

    for line in stdin.lock().lines() {
        let Ok(line) = line else {
            break;
        };
        if let Some(resp) = handle_mcp_line(&line, db_path, &mut cached) {
            let _ = writeln!(out, "{resp}");
            let _ = out.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alleye_core::{IndexBuilder, SourceKind, NO_PARENT};

    #[test]
    fn json_escape_handles_windows_paths_and_vietnamese() {
        assert_eq!(
            json_escape("\\\\192.168.1.10\\Share\\Thiết kế \"A\".psd"),
            "\\\\\\\\192.168.1.10\\\\Share\\\\Thiết kế \\\"A\\\".psd"
        );
    }

    #[test]
    fn mcp_initialize_list_and_search_roundtrip() {
        let mut b = IndexBuilder::new();
        let z = b.add_source("NAS", r"\\192.168.1.10\DesignShare", SourceKind::NasSmb);
        b.add_entry(z, NO_PARENT, "Banner Tết 2026.psd", false, 4096, 100);
        let idx = b.build();

        let db = std::env::temp_dir().join(format!("alleye_mcp_test_{}.db", std::process::id()));
        idx.save_atomic(&db).unwrap();
        let mut cached = None;

        let init = handle_mcp_line(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
            &db,
            &mut cached,
        )
        .unwrap();
        assert!(init.contains("\"protocolVersion\":\"2024-11-05\""));

        let list = handle_mcp_line(
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
            &db,
            &mut cached,
        )
        .unwrap();
        assert!(list.contains("alleye_search") && list.contains("alleye_stats"));

        let call = handle_mcp_line(
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"alleye_search","arguments":{"query":"tết","limit":5}}}"#,
            &db,
            &mut cached,
        )
        .unwrap();
        assert!(call.contains("Banner Tết 2026.psd"));
        assert!(call.contains("[NAS]"));

        let stats = handle_mcp_line(
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"alleye_stats","arguments":{}}}"#,
            &db,
            &mut cached,
        )
        .unwrap();
        assert!(stats.contains("1 NAS"));

        let _ = std::fs::remove_file(&db);
    }
}
