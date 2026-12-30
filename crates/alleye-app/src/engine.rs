use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use alleye_core::{FileIndex, SearchQuery, SearchResult, SourceId, SourceKind};
use alleye_local::{discover_local_drives, scan_folder_parallel, scan_local_drive, ScanMethod};
use alleye_nas::{
    crawl_nas_share_with_progress, discover_nas_drives, discover_server_shares, refresh_nas_share,
    CrawlOptions, NasChangeKind, NasError, NasEvent, NasShare, NasWatcher,
};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

pub const WM_APP_WORKER_MSG: u32 = 0x8000 + 1;
pub const MAX_DISPLAY_HITS: usize = 5_000;

pub enum WorkerMsg {
    PcStatus(String),
    NasStatus(String),
    SourceUpdated {
        is_nas: bool,
        label: String,
        entries: usize,
        elapsed_ms: u64,
        note: String,
    },
    NasProgress {
        label: String,
        count: usize,
        streamed: bool,
    },
    SourceOffline {
        source_id: SourceId,
        reason: String,
    },
    PcScanFinished {
        saved_ok: bool,
        elapsed_ms: u64,
    },
    NasScanFinished {
        saved_ok: bool,
        elapsed_ms: u64,
    },
}

struct ActiveWatcher {
    source_id: SourceId,
    _guard: NasWatcher,
    rx: Receiver<NasEvent>,
}

pub struct AlleyeEngine {
    pub index: Arc<RwLock<FileIndex>>,
    pub db_path: PathBuf,
    pub custom_sources_path: PathBuf,
    pub pc_status: String,
    pub nas_status: String,
    pub pc_scanning: Arc<AtomicBool>,
    pub pc_cancel: Arc<AtomicBool>,
    pub nas_scanning: Arc<AtomicBool>,
    pub nas_cancel: Arc<AtomicBool>,
    pub nas_changes_pending: HashSet<SourceId>,
    worker_rx: Receiver<WorkerMsg>,
    worker_tx: Sender<WorkerMsg>,
    watchers: Vec<ActiveWatcher>,
    dirty_save_since: Option<Instant>,
    hwnd_raw: usize,
}

fn resolve_data_dir(exe_dir: Option<&std::path::Path>) -> PathBuf {
    if let Some(dir) = exe_dir {
        let marker = dir.join("portable.txt");
        let portable_data = dir.join("data");
        if marker.exists() || portable_data.is_dir() {
            return portable_data;
        }
    }
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("Alleye")
}

fn index_new_subdir_bounded(
    index: &mut FileIndex,
    source_id: SourceId,
    root: &str,
    rel_dir: &str,
    max_items: usize,
) {
    let mut stack = vec![rel_dir.to_string()];
    let mut added = 0usize;
    while let Some(cur_rel) = stack.pop() {
        if added >= max_items {
            break;
        }
        let full_dir = format!(r"{root}\{cur_rel}");
        let Ok(entries) = fs::read_dir(&full_dir) else {
            continue;
        };
        for ent in entries.flatten() {
            if added >= max_items {
                break;
            }
            let name = ent.file_name().to_string_lossy().into_owned();
            if name.eq_ignore_ascii_case("#recycle") || name.eq_ignore_ascii_case("@eaDir") {
                continue;
            }
            let Ok(meta) = ent.metadata() else {
                continue;
            };
            let is_dir = meta.is_dir();
            let size = if is_dir { 0 } else { meta.len() };
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let child_rel = format!(r"{cur_rel}\{name}");
            index.upsert_by_rel_path(source_id, &child_rel, is_dir, size, mtime);
            added += 1;
            if is_dir {
                stack.push(child_rel);
            }
        }
    }
}

pub(crate) fn data_dir() -> PathBuf {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()));
    let dir = resolve_data_dir(exe_dir.as_deref());
    let _ = fs::create_dir_all(&dir);
    dir
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portable_mode_uses_local_data_dir() {
        let tmp = std::env::temp_dir().join(format!("alleye_portable_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let fallback = resolve_data_dir(Some(&tmp));
        assert!(fallback.ends_with("Alleye"), "expected AppData\\Alleye fallback, got {fallback:?}");

        fs::write(tmp.join("portable.txt"), b"portable").unwrap();
        let portable = resolve_data_dir(Some(&tmp));
        assert_eq!(portable, tmp.join("data"));

        let _ = fs::remove_dir_all(&tmp);
    }
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn load_custom_sources(path: &PathBuf) -> Vec<String> {
    fs::read_to_string(path)
        .map(|txt| {
            txt.lines()
                .map(|l| l.trim())
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .map(|l| l.to_string())
                .collect()
        })
        .unwrap_or_default()
}

fn save_custom_source(path: &PathBuf, entry: &str) {
    let mut existing = load_custom_sources(path);
    if existing.iter().any(|s| s.eq_ignore_ascii_case(entry)) {
        return;
    }
    existing.push(entry.to_string());
    let _ = fs::write(path, existing.join("\n") + "\n");
}

fn ensure_discovered_sources(index: &mut FileIndex, custom_path: &PathBuf) {
    let local_drives = discover_local_drives();
    for d in &local_drives {
        if !index
            .sources()
            .iter()
            .any(|s| s.root_path.eq_ignore_ascii_case(&d.root_path))
        {
            index.add_source(d.display_name(), &d.root_path, SourceKind::LocalNtfs);
        }
    }

    let nas_shares = discover_nas_drives();
    for sh in &nas_shares {
        let existing_id = index
            .sources()
            .iter()
            .find(|s| s.root_path.eq_ignore_ascii_case(&sh.unc_path))
            .map(|s| s.id);
        let id = match existing_id {
            Some(id) => id,
            None => index.add_source(&sh.display_label, &sh.unc_path, SourceKind::NasSmb),
        };
        if let Some(ch) = sh.drive_letter {
            let alias = ch.to_ascii_uppercase() as u8;
            let stale: Vec<SourceId> = index
                .sources()
                .iter()
                .filter(|s| s.id != id && s.alias_drive == Some(alias))
                .map(|s| s.id)
                .collect();
            for old_id in stale {
                index.set_source_alias(old_id, None);
            }
            index.set_source_alias(id, Some(alias));
        }
    }

    for custom in load_custom_sources(custom_path) {
        let norm = custom.trim_end_matches(['\\', '/']);
        if index
            .sources()
            .iter()
            .any(|s| s.root_path.trim_end_matches(['\\', '/']).eq_ignore_ascii_case(norm))
        {
            continue;
        }
        let kind = if custom.starts_with(r"\\") {
            SourceKind::NasSmb
        } else {
            SourceKind::LocalFolder
        };
        let label = custom
            .rsplit('\\')
            .find(|s| !s.is_empty())
            .unwrap_or(&custom)
            .to_string();
        index.add_source(label, &custom, kind);
    }
}

fn spawn_watchers(index: &FileIndex) -> Vec<ActiveWatcher> {
    let mut out = Vec::new();
    for src in index.sources() {
        if !src.kind.is_nas() {
            continue;
        }
        let sh = NasShare {
            drive_letter: src.alias_drive.map(|b| b as char),
            unc_path: src.root_path.clone(),
            display_label: src.label.clone(),
        };
        if let Ok((guard, rx)) = NasWatcher::start(&sh) {
            out.push(ActiveWatcher {
                source_id: src.id,
                _guard: guard,
                rx,
            });
        }
    }
    out
}

pub fn source_entry_counts(index: &FileIndex) -> (usize, usize) {
    let mut pc = 0usize;
    let mut nas = 0usize;
    let sources = index.sources();
    for rec in index.entries() {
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

fn notify(hwnd_raw: usize) {
    unsafe {
        PostMessageW(hwnd_raw as HWND, WM_APP_WORKER_MSG, 0, 0);
    }
}

impl AlleyeEngine {
    pub fn new(hwnd: HWND) -> Self {
        let dir = data_dir();
        let db_path = dir.join("alleye.db");
        let custom_sources_path = dir.join("custom_sources.txt");

        let had_db = db_path.exists();
        let mut idx = FileIndex::load(&db_path).unwrap_or_default();
        ensure_discovered_sources(&mut idx, &custom_sources_path);
        if !had_db {
            let _ = idx.save_atomic(&db_path);
        }
        let watchers = spawn_watchers(&idx);
        let (pc_count, nas_count) = source_entry_counts(&idx);
        let has_empty_nas = idx.sources().iter().any(|src| {
            src.kind.is_nas() && !idx.entries().iter().any(|rec| rec.source_id == src.id)
        });
        let has_any_nas = idx.sources().iter().any(|src| src.kind.is_nas());
        let has_empty_pc = pc_count == 0;

        let (worker_tx, worker_rx) = mpsc::channel();
        let mut engine = Self {
            index: Arc::new(RwLock::new(idx)),
            db_path,
            custom_sources_path,
            pc_status: if pc_count > 0 {
                format!("PC cache: {pc_count}")
            } else {
                "PC: idle".to_string()
            },
            nas_status: if nas_count > 0 {
                format!("NAS cache: {nas_count}")
            } else {
                "NAS: idle".to_string()
            },
            pc_scanning: Arc::new(AtomicBool::new(false)),
            pc_cancel: Arc::new(AtomicBool::new(false)),
            nas_scanning: Arc::new(AtomicBool::new(false)),
            nas_cancel: Arc::new(AtomicBool::new(false)),
            nas_changes_pending: HashSet::new(),
            worker_rx,
            worker_tx,
            watchers,
            dirty_save_since: None,
            hwnd_raw: hwnd as usize,
        };

        if !had_db || has_empty_pc {
            engine.start_pc_scan();
        }
        if !had_db || has_empty_nas {
            engine.start_nas_scan();
        } else if has_any_nas {
            // Auto incremental refresh on every startup so files uploaded while offline appear automatically.
            engine.start_nas_incremental_refresh_all();
        }
        engine
    }

    pub fn search(&self, query: &str) -> (SearchResult, Vec<bool>) {
        let q = SearchQuery::parse(query);
        let guard = self.index.read().unwrap();
        let res = guard.search(&q, MAX_DISPLAY_HITS);
        let is_nas_map: Vec<bool> = guard.sources().iter().map(|s| s.kind.is_nas()).collect();
        (res, is_nas_map)
    }

    pub fn counts(&self) -> (usize, usize) {
        let guard = self.index.read().unwrap();
        source_entry_counts(&guard)
    }

    pub fn start_pc_scan(&mut self) {
        if self.pc_scanning.swap(true, Ordering::SeqCst) {
            return;
        }
        self.pc_cancel.store(false, Ordering::SeqCst);
        let index = Arc::clone(&self.index);
        let tx = self.worker_tx.clone();
        let scanning = Arc::clone(&self.pc_scanning);
        let cancel = Arc::clone(&self.pc_cancel);
        let db_path = self.db_path.clone();
        let hwnd_raw = self.hwnd_raw;

        thread::spawn(move || {
            let t_all = std::time::Instant::now();
            let sources = index.read().unwrap().sources().to_vec();
            let local_drives = discover_local_drives();

            for src in sources {
                if cancel.load(Ordering::Relaxed) {
                    let _ = tx.send(WorkerMsg::PcStatus("PC scan cancelled.".into()));
                    notify(hwnd_raw);
                    break;
                }
                match src.kind {
                    SourceKind::LocalNtfs => {
                        let Some(drv) = local_drives
                            .iter()
                            .find(|d| d.root_path.eq_ignore_ascii_case(&src.root_path))
                        else {
                            continue;
                        };
                        let _ = tx.send(WorkerMsg::PcStatus(format!("Scanning {} ...", src.label)));
                        notify(hwnd_raw);
                        match scan_local_drive(drv, &cancel, None) {
                            Ok(batch) => {
                                let method = match batch.method {
                                    ScanMethod::NtfsMft => "MFT",
                                    ScanMethod::ParallelWin32 => "Win32",
                                };
                                index.write().unwrap().replace_source_entries(
                                    src.id,
                                    &batch.entries,
                                    &batch.names,
                                    &batch.names_lower,
                                    now_unix(),
                                );
                                let _ = tx.send(WorkerMsg::SourceUpdated {
                                    is_nas: false,
                                    label: src.label,
                                    entries: batch.entries.len(),
                                    elapsed_ms: batch.elapsed_ms,
                                    note: method.to_string(),
                                });
                                notify(hwnd_raw);
                            }
                            Err(e) => {
                                let _ = tx.send(WorkerMsg::PcStatus(format!(
                                    "PC error {}: {e}",
                                    src.label
                                )));
                                notify(hwnd_raw);
                            }
                        }
                    }
                    SourceKind::LocalFolder => {
                        let _ = tx.send(WorkerMsg::PcStatus(format!("Scanning {} ...", src.label)));
                        notify(hwnd_raw);
                        if let Ok(batch) = scan_folder_parallel(&src.root_path, &cancel, None) {
                            index.write().unwrap().replace_source_entries(
                                src.id,
                                &batch.entries,
                                &batch.names,
                                &batch.names_lower,
                                now_unix(),
                            );
                            let _ = tx.send(WorkerMsg::SourceUpdated {
                                is_nas: false,
                                label: src.label,
                                entries: batch.entries.len(),
                                elapsed_ms: batch.elapsed_ms,
                                note: "Folder".to_string(),
                            });
                            notify(hwnd_raw);
                        }
                    }
                    SourceKind::NasSmb => {}
                }
            }

            let saved_ok = index.read().unwrap().save_atomic(&db_path).is_ok();
            scanning.store(false, Ordering::SeqCst);
            let _ = tx.send(WorkerMsg::PcScanFinished {
                saved_ok,
                elapsed_ms: t_all.elapsed().as_millis() as u64,
            });
            notify(hwnd_raw);
        });
    }

    pub fn start_nas_scan(&mut self) {
        if self.nas_scanning.swap(true, Ordering::SeqCst) {
            return;
        }
        self.nas_cancel.store(false, Ordering::SeqCst);
        self.nas_changes_pending.clear();
        let index = Arc::clone(&self.index);
        let tx = self.worker_tx.clone();
        let scanning = Arc::clone(&self.nas_scanning);
        let cancel = Arc::clone(&self.nas_cancel);
        let db_path = self.db_path.clone();
        let hwnd_raw = self.hwnd_raw;

        thread::spawn(move || {
            let t_all = std::time::Instant::now();
            let nas_sources: Vec<_> = index
                .read()
                .unwrap()
                .sources()
                .iter()
                .filter(|s| s.kind.is_nas())
                .cloned()
                .collect();
            if nas_sources.is_empty() {
                let _ = tx.send(WorkerMsg::NasStatus(
                    "No NAS shares found — click + Source.".into(),
                ));
                scanning.store(false, Ordering::SeqCst);
                notify(hwnd_raw);
                return;
            }

            for src in nas_sources {
                if cancel.load(Ordering::Relaxed) {
                    let _ = tx.send(WorkerMsg::NasStatus("NAS scan cancelled.".into()));
                    notify(hwnd_raw);
                    break;
                }
                let had_cached_entries = index
                    .read()
                    .unwrap()
                    .entries()
                    .iter()
                    .any(|rec| rec.source_id == src.id);
                let _ = tx.send(WorkerMsg::NasStatus(format!("Crawling {} ...", src.label)));
                notify(hwnd_raw);

                let share = NasShare {
                    drive_letter: src.alias_drive.map(|b| b as char),
                    unc_path: src.root_path.clone(),
                    display_label: src.label.clone(),
                };
                let t0 = std::time::Instant::now();
                let opts = CrawlOptions {
                    threads: 8,
                    max_entries: None,
                    max_depth: None,
                };
                let src_id = src.id;
                let label_cb = src.label.clone();
                let index_cb = Arc::clone(&index);
                let tx_cb = tx.clone();

                let result = crawl_nas_share_with_progress(
                    &share,
                    opts,
                    &cancel,
                    !had_cached_entries,
                    |prog| {
                        let streamed = if let Some(partial) = prog.batch {
                            index_cb.write().unwrap().replace_source_entries(
                                src_id,
                                &partial.entries,
                                &partial.names,
                                &partial.names_lower,
                                0,
                            );
                            true
                        } else {
                            false
                        };
                        let _ = tx_cb.send(WorkerMsg::NasProgress {
                            label: label_cb.clone(),
                            count: prog.count,
                            streamed,
                        });
                        notify(hwnd_raw);
                    },
                );

                match result {
                    Ok(batch) => {
                        let count = batch.entries.len();
                        let applied = batch.apply(&mut index.write().unwrap(), src.id, now_unix());
                        match applied {
                            Ok(()) => {
                                let _ = tx.send(WorkerMsg::SourceUpdated {
                                    is_nas: true,
                                    label: src.label,
                                    entries: count,
                                    elapsed_ms: t0.elapsed().as_millis() as u64,
                                    note: "SMB x8".to_string(),
                                });
                            }
                            Err(e) => {
                                let _ = tx.send(WorkerMsg::SourceOffline {
                                    source_id: src.id,
                                    reason: e.to_string(),
                                });
                            }
                        }
                        notify(hwnd_raw);
                    }
                    Err(NasError::Cancelled) => {
                        let _ = tx.send(WorkerMsg::NasStatus("NAS scan cancelled.".into()));
                        notify(hwnd_raw);
                        break;
                    }
                    Err(NasError::Io(ref e)) if e.raw_os_error() == Some(5) => {
                        let _ = tx.send(WorkerMsg::NasStatus(format!(
                            "Skipped {} (no access)",
                            src.label
                        )));
                        notify(hwnd_raw);
                    }
                    Err(e) => {
                        let _ = tx.send(WorkerMsg::SourceOffline {
                            source_id: src.id,
                            reason: e.to_string(),
                        });
                        notify(hwnd_raw);
                    }
                }
            }

            let saved_ok = index.read().unwrap().save_atomic(&db_path).is_ok();
            scanning.store(false, Ordering::SeqCst);
            let _ = tx.send(WorkerMsg::NasScanFinished {
                saved_ok,
                elapsed_ms: t_all.elapsed().as_millis() as u64,
            });
            notify(hwnd_raw);
        });
    }

    /// Returns true if search results need refreshing.
    pub fn poll_messages(&mut self) -> bool {
        let mut dirty = false;
        while let Ok(msg) = self.worker_rx.try_recv() {
            match msg {
                WorkerMsg::PcStatus(s) => self.pc_status = s,
                WorkerMsg::NasStatus(s) => self.nas_status = s,
                WorkerMsg::SourceUpdated {
                    is_nas,
                    label,
                    entries,
                    elapsed_ms,
                    note,
                } => {
                    let text = format!("{label}: {entries} items ({elapsed_ms} ms, {note})");
                    if is_nas {
                        self.nas_status = text;
                    } else {
                        self.pc_status = text;
                    }
                    dirty = true;
                }
                WorkerMsg::NasProgress {
                    label,
                    count,
                    streamed,
                } => {
                    self.nas_status = format!("Crawling {label}: {count} items...");
                    if streamed {
                        dirty = true;
                    }
                }
                WorkerMsg::SourceOffline { source_id, reason } => {
                    self.index.write().unwrap().set_source_online(source_id, false);
                    self.nas_status = format!("NAS offline/kept cache: {reason}");
                }
                WorkerMsg::PcScanFinished {
                    saved_ok,
                    elapsed_ms,
                } => {
                    self.pc_status = format!(
                        "PC done in {:.1}s (saved: {saved_ok})",
                        elapsed_ms as f64 / 1000.0
                    );
                    dirty = true;
                }
                WorkerMsg::NasScanFinished {
                    saved_ok,
                    elapsed_ms,
                } => {
                    self.nas_status = format!(
                        "NAS done in {:.1}s (saved: {saved_ok})",
                        elapsed_ms as f64 / 1000.0
                    );
                    dirty = true;
                }
            }
        }
        dirty
    }

    pub fn poll_watchers(&mut self) -> bool {
        let mut changed = false;
        let mut to_refresh: Vec<SourceId> = Vec::new();
        let mut events: Vec<(SourceId, NasEvent)> = Vec::new();

        for w in &self.watchers {
            while let Ok(ev) = w.rx.try_recv() {
                events.push((w.source_id, ev));
            }
        }

        for (source_id, ev) in events {
            match ev {
                NasEvent::Changes(list) => {
                    let root = self
                        .index
                        .read()
                        .unwrap()
                        .source(source_id)
                        .map(|s| s.root_path.clone());
                    let Some(root) = root else {
                        continue;
                    };
                    let mut last_note = None;
                    let mut touched = 0usize;
                    let mut guard = self.index.write().unwrap();
                    guard.set_source_online(source_id, true);
                    for ch in list {
                        let leaf = ch
                            .rel_path
                            .rsplit(['\\', '/'])
                            .next()
                            .unwrap_or(&ch.rel_path);
                        match ch.kind {
                            NasChangeKind::Removed | NasChangeKind::RenamedOld => {
                                let removed = guard.remove_by_rel_path(source_id, &ch.rel_path);
                                if removed > 0 {
                                    touched += removed;
                                    last_note = Some(format!("Live: -{leaf}"));
                                }
                            }
                            NasChangeKind::Added
                            | NasChangeKind::Modified
                            | NasChangeKind::RenamedNew => {
                                let full = format!(r"{root}\{}", ch.rel_path);
                                if let Ok(meta) = fs::metadata(&full) {
                                    let is_dir = meta.is_dir();
                                    let size = if is_dir { 0 } else { meta.len() };
                                    let mtime = meta
                                        .modified()
                                        .ok()
                                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                                        .map(|d| d.as_secs() as i64)
                                        .unwrap_or(0);
                                    guard.upsert_by_rel_path(
                                        source_id,
                                        &ch.rel_path,
                                        is_dir,
                                        size,
                                        mtime,
                                    );
                                    touched += 1;
                                    let sym = if ch.kind == NasChangeKind::Modified {
                                        "~"
                                    } else {
                                        "+"
                                    };
                                    last_note = Some(format!("Live: {sym}{leaf}"));
                                    if is_dir && ch.kind != NasChangeKind::Modified {
                                        index_new_subdir_bounded(
                                            &mut guard,
                                            source_id,
                                            &root,
                                            &ch.rel_path,
                                            500,
                                        );
                                    }
                                }
                            }
                        }
                    }
                    drop(guard);
                    if touched > 0 {
                        if let Some(note) = last_note {
                            self.nas_status = note;
                        }
                        self.dirty_save_since = Some(Instant::now());
                        changed = true;
                    }
                }
                NasEvent::Overflow | NasEvent::Reconnected => {
                    self.index.write().unwrap().set_source_online(source_id, true);
                    self.nas_changes_pending.insert(source_id);
                    if !to_refresh.contains(&source_id) {
                        to_refresh.push(source_id);
                    }
                    changed = true;
                }
                NasEvent::Disconnected => {
                    self.index.write().unwrap().set_source_online(source_id, false);
                    changed = true;
                }
            }
        }

        for sid in to_refresh {
            self.start_nas_incremental_refresh(sid);
        }
        changed
    }

    /// Saves live-patched NAS updates to `alleye.db` in the background after 5s of quiet.
    pub fn flush_pending_save(&mut self) {
        let Some(since) = self.dirty_save_since else {
            return;
        };
        if since.elapsed() < Duration::from_secs(5) {
            return;
        }
        if self.pc_scanning.load(Ordering::Relaxed) || self.nas_scanning.load(Ordering::Relaxed) {
            return;
        }
        self.dirty_save_since = None;
        let index = Arc::clone(&self.index);
        let db_path = self.db_path.clone();
        thread::spawn(move || {
            let _ = index.read().unwrap().save_atomic(&db_path);
        });
    }

    /// Tier 2: incremental directory-mtime refresh for a single NAS share after overflow/reconnect.
    pub fn start_nas_incremental_refresh(&mut self, source_id: SourceId) {
        if self.nas_scanning.swap(true, Ordering::SeqCst) {
            return;
        }
        self.nas_cancel.store(false, Ordering::SeqCst);
        self.nas_changes_pending.remove(&source_id);
        let index = Arc::clone(&self.index);
        let tx = self.worker_tx.clone();
        let scanning = Arc::clone(&self.nas_scanning);
        let cancel = Arc::clone(&self.nas_cancel);
        let db_path = self.db_path.clone();
        let hwnd_raw = self.hwnd_raw;

        thread::spawn(move || {
            let t0 = Instant::now();
            let src_opt = index.read().unwrap().source(source_id).cloned();
            let Some(src) = src_opt else {
                scanning.store(false, Ordering::SeqCst);
                return;
            };
            let share = NasShare {
                drive_letter: src.alias_drive.map(|b| b as char),
                unc_path: src.root_path.clone(),
                display_label: src.label.clone(),
            };
            let opts = CrawlOptions {
                threads: 8,
                max_entries: None,
                max_depth: None,
            };
            let _ = tx.send(WorkerMsg::NasStatus(format!(
                "Syncing {} (incremental)...",
                src.label
            )));
            notify(hwnd_raw);

            let snapshot = index.read().unwrap().clone();
            let has_entries = snapshot.entries().iter().any(|r| r.source_id == src.id);
            let res = if has_entries {
                refresh_nas_share(&share, opts, &cancel, &snapshot, src.id)
            } else {
                crawl_nas_share_with_progress(&share, opts, &cancel, false, |_| {})
            };

            match res {
                Ok(batch) => {
                    let count = batch.entries.len();
                    let applied = batch.apply(&mut index.write().unwrap(), src.id, now_unix());
                    if applied.is_ok() {
                        let _ = tx.send(WorkerMsg::SourceUpdated {
                            is_nas: true,
                            label: src.label,
                            entries: count,
                            elapsed_ms: t0.elapsed().as_millis() as u64,
                            note: "Incremental".to_string(),
                        });
                    }
                }
                Err(NasError::Cancelled) => {
                    let _ = tx.send(WorkerMsg::NasStatus("NAS sync cancelled.".into()));
                }
                Err(e) => {
                    let _ = tx.send(WorkerMsg::SourceOffline {
                        source_id: src.id,
                        reason: e.to_string(),
                    });
                }
            }

            let _ = index.read().unwrap().save_atomic(&db_path);
            scanning.store(false, Ordering::SeqCst);
            notify(hwnd_raw);
        });
    }

    /// Runs Tier 2 incremental refresh across all cached NAS shares (used automatically on startup).
    pub fn start_nas_incremental_refresh_all(&mut self) {
        if self.nas_scanning.swap(true, Ordering::SeqCst) {
            return;
        }
        self.nas_cancel.store(false, Ordering::SeqCst);
        self.nas_changes_pending.clear();
        let index = Arc::clone(&self.index);
        let tx = self.worker_tx.clone();
        let scanning = Arc::clone(&self.nas_scanning);
        let cancel = Arc::clone(&self.nas_cancel);
        let db_path = self.db_path.clone();
        let hwnd_raw = self.hwnd_raw;

        thread::spawn(move || {
            let t_all = Instant::now();
            let nas_sources: Vec<_> = index
                .read()
                .unwrap()
                .sources()
                .iter()
                .filter(|s| s.kind.is_nas())
                .cloned()
                .collect();

            for src in nas_sources {
                if cancel.load(Ordering::Relaxed) {
                    let _ = tx.send(WorkerMsg::NasStatus("NAS sync cancelled.".into()));
                    notify(hwnd_raw);
                    break;
                }
                let share = NasShare {
                    drive_letter: src.alias_drive.map(|b| b as char),
                    unc_path: src.root_path.clone(),
                    display_label: src.label.clone(),
                };
                let opts = CrawlOptions {
                    threads: 8,
                    max_entries: None,
                    max_depth: None,
                };
                let _ = tx.send(WorkerMsg::NasStatus(format!(
                    "Auto-sync {} ...",
                    src.label
                )));
                notify(hwnd_raw);

                let t0 = Instant::now();
                let snapshot = index.read().unwrap().clone();
                let has_entries = snapshot.entries().iter().any(|r| r.source_id == src.id);
                let res = if has_entries {
                    refresh_nas_share(&share, opts, &cancel, &snapshot, src.id)
                } else {
                    crawl_nas_share_with_progress(&share, opts, &cancel, true, |_| {})
                };

                match res {
                    Ok(batch) => {
                        let count = batch.entries.len();
                        let applied = batch.apply(&mut index.write().unwrap(), src.id, now_unix());
                        if applied.is_ok() {
                            let _ = tx.send(WorkerMsg::SourceUpdated {
                                is_nas: true,
                                label: src.label,
                                entries: count,
                                elapsed_ms: t0.elapsed().as_millis() as u64,
                                note: "Auto-sync".to_string(),
                            });
                            notify(hwnd_raw);
                        }
                    }
                    Err(NasError::Cancelled) => {
                        let _ = tx.send(WorkerMsg::NasStatus("NAS sync cancelled.".into()));
                        notify(hwnd_raw);
                        break;
                    }
                    Err(NasError::Io(ref e)) if e.raw_os_error() == Some(5) => {
                        let _ = tx.send(WorkerMsg::NasStatus(format!(
                            "Skipped {} (no access)",
                            src.label
                        )));
                        notify(hwnd_raw);
                    }
                    Err(e) => {
                        let _ = tx.send(WorkerMsg::SourceOffline {
                            source_id: src.id,
                            reason: e.to_string(),
                        });
                        notify(hwnd_raw);
                    }
                }
            }

            let saved_ok = index.read().unwrap().save_atomic(&db_path).is_ok();
            scanning.store(false, Ordering::SeqCst);
            let _ = tx.send(WorkerMsg::NasScanFinished {
                saved_ok,
                elapsed_ms: t_all.elapsed().as_millis() as u64,
            });
            notify(hwnd_raw);
        });
    }

    pub fn add_custom_source(&mut self, raw: &str) {
        let raw = raw.trim().trim_end_matches(['\\', '/']);
        if raw.is_empty() {
            return;
        }
        // If user enters a bare NAS server (e.g. \\192.168.1.10), auto-enumerate all its disk shares.
        if let Some(tail) = raw.strip_prefix(r"\\") {
            if !tail.contains('\\') {
                let discovered = discover_server_shares(raw);
                if !discovered.is_empty() {
                    let mut added = 0usize;
                    for sh in discovered {
                        self.add_single_custom_source(&sh.unc_path);
                        added += 1;
                    }
                    self.nas_status = format!("Added {added} shares from {raw} — click Rescan NAS.");
                    return;
                }
            }
        }
        self.add_single_custom_source(raw);
    }

    fn add_single_custom_source(&mut self, raw: &str) {
        save_custom_source(&self.custom_sources_path, raw);
        let kind = if raw.starts_with(r"\\") {
            SourceKind::NasSmb
        } else {
            SourceKind::LocalFolder
        };
        let label = raw
            .rsplit('\\')
            .find(|s| !s.is_empty())
            .unwrap_or(raw)
            .to_string();
        let added_id = {
            let mut guard = self.index.write().unwrap();
            if guard
                .sources()
                .iter()
                .any(|s| s.root_path.eq_ignore_ascii_case(raw.trim_end_matches('\\')))
            {
                None
            } else {
                Some(guard.add_source(label, raw, kind))
            }
        };
        if let Some(id) = added_id {
            if kind.is_nas() {
                let sh = NasShare {
                    drive_letter: None,
                    unc_path: raw.to_string(),
                    display_label: raw.to_string(),
                };
                if let Ok((guard, rx)) = NasWatcher::start(&sh) {
                    self.watchers.push(ActiveWatcher {
                        source_id: id,
                        _guard: guard,
                        rx,
                    });
                }
                self.nas_status = format!("Added {raw} — click Rescan NAS.");
            } else {
                self.pc_status = format!("Added {raw} — click Rescan PC.");
            }
        }
    }
}
