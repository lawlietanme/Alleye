use super::{long_unc, wide, win32_search_path, FileIndex, NasError, NasShare, SourceKind};
use alleye_core::{EntryRecord, IndexBuilder, SourceId, NO_PARENT};
use std::{
    collections::HashMap,
    io, ptr,
    sync::{atomic::{AtomicBool, Ordering}, Condvar, Mutex},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{Foundation::*, Storage::FileSystem::*};

#[derive(Debug, Clone, Copy)]
pub struct CrawlOptions {
    pub threads: usize,
    pub max_entries: Option<usize>,
    /// Root is depth zero. A limit of one lists direct children only.
    pub max_depth: Option<usize>,
}

impl Default for CrawlOptions {
    fn default() -> Self {
        Self { threads: 4, max_entries: None, max_depth: None }
    }
}

#[derive(Debug)]
pub struct CrawlProgress {
    pub count: usize,
    pub batch: Option<NasCrawlBatch>,
}

#[derive(Debug)]
pub struct NasCrawlBatch {
    pub entries: Vec<EntryRecord>,
    pub names: Vec<u8>,
    pub names_lower: Vec<u8>,
    pub truncated: bool,
    root: String,
}

impl NasCrawlBatch {
    /// Publish only a complete scan of the matching UNC source. Persistence stays with the caller.
    pub fn apply(&self, index: &mut FileIndex, id: SourceId, sync_unix: u64) -> Result<(), NasError> {
        if self.truncated || !same_source(index, id, &self.root) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "partial or mismatched NAS batch").into());
        }
        index.replace_source_entries(id, &self.entries, &self.names, &self.names_lower, sync_unix);
        index.set_source_online(id, true);
        Ok(())
    }
}

fn same_source(index: &FileIndex, id: SourceId, root: &str) -> bool {
    index.source(id).is_some_and(|s| {
        s.kind.is_nas() && long_unc(&s.root_path).as_deref().ok() == Some(root)
    })
}

pub fn crawl_nas_share(
    share: &NasShare, opts: CrawlOptions, cancel: &AtomicBool,
) -> Result<NasCrawlBatch, NasError> {
    crawl_nas_share_with_progress(share, opts, cancel, false, |_| {})
}

/// Crawls a NAS share while invoking `on_progress` periodically (~1.5s or first 500 entries).
/// Set `emit_batches = true` only when the source has no cached entries yet so a partial snapshot
/// can stream live results into the UI without ever overwriting a complete cache.
pub fn crawl_nas_share_with_progress<F>(
    share: &NasShare,
    opts: CrawlOptions,
    cancel: &AtomicBool,
    emit_batches: bool,
    mut on_progress: F,
) -> Result<NasCrawlBatch, NasError>
where
    F: FnMut(CrawlProgress) + Send,
{
    let mut cb = |p| on_progress(p);
    let progress = ProgressCfg {
        emit_batches,
        callback: Some(Mutex::new(&mut cb)),
    };
    run(long_unc(&share.unc_path)?, opts, cancel, None, progress)
}

struct Leaves<'a> {
    index: &'a FileIndex,
    files: HashMap<String, (i64, Vec<u32>)>,
}

/// Optional directory-mtime refresh from a complete snapshot. Use a full crawl after
/// write notifications: in-place edits need not change directory mtimes (stored in seconds).
pub fn refresh_nas_share(
    share: &NasShare, opts: CrawlOptions, cancel: &AtomicBool, index: &FileIndex, id: SourceId,
) -> Result<NasCrawlBatch, NasError> {
    let root = long_unc(&share.unc_path)?;
    if !same_source(index, id, &root) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "mismatched NAS source").into());
    }
    let leaves = cached_leaves(index, id, cancel)?;
    run(root, opts, cancel, Some(leaves), ProgressCfg::none())
}

fn cached_leaves<'a>(
    index: &'a FileIndex, id: SourceId, cancel: &AtomicBool,
) -> Result<Leaves<'a>, NasError> {
    let mut children = HashMap::<u32, Option<Vec<u32>>>::new();
    for (i, rec) in index.entries().iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err(NasError::Cancelled);
        }
        if rec.source_id != id || rec.parent_idx == NO_PARENT {
            continue;
        }
        let leaf = children.entry(rec.parent_idx).or_insert_with(|| Some(Vec::new()));
        if rec.is_dir() {
            *leaf = None;
        } else if let Some(files) = leaf {
            files.push(i as u32);
        }
    }
    let mut files = HashMap::new();
    for (parent, ids) in children {
        if cancel.load(Ordering::Relaxed) {
            return Err(NasError::Cancelled);
        }
        if let Some(ids) = ids {
            let stamp = index.entries()[parent as usize].mtime_unix;
            files.insert(long_unc(&index.full_path(parent))?, (stamp, ids));
        }
    }
    Ok(Leaves { index, files })
}

struct Dir {
    path: String,
    parent: u32,
    depth: usize,
    mtime: i64,
}

struct ProgressCfg<'a> {
    emit_batches: bool,
    callback: Option<Mutex<&'a mut (dyn FnMut(CrawlProgress) + Send + 'a)>>,
}

impl<'a> ProgressCfg<'a> {
    fn none() -> Self {
        Self {
            emit_batches: false,
            callback: None,
        }
    }
}

struct State {
    pending: Vec<Dir>,
    active: usize,
    builder: IndexBuilder,
    count: usize,
    truncated: bool,
    error: Option<NasError>,
    last_emit: Instant,
    emitted_initial: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            pending: Vec::new(),
            active: 0,
            builder: IndexBuilder::default(),
            count: 0,
            truncated: false,
            error: None,
            last_emit: Instant::now(),
            emitted_initial: false,
        }
    }
}

struct Crawl<'a> {
    root: String,
    opts: CrawlOptions,
    cancel: &'a AtomicBool,
    leaves: Option<Leaves<'a>>,
    progress: ProgressCfg<'a>,
    state: Mutex<State>,
    ready: Condvar,
}

fn run<'a>(
    root: String,
    opts: CrawlOptions,
    cancel: &'a AtomicBool,
    leaves: Option<Leaves<'a>>,
    progress: ProgressCfg<'a>,
) -> Result<NasCrawlBatch, NasError> {
    let mut state = State::default();
    state.builder.add_source("", &root, SourceKind::NasSmb);
    state.truncated = opts.max_entries == Some(0) || opts.max_depth == Some(0);
    if !state.truncated {
        state.pending.push(Dir { path: root.clone(), parent: NO_PARENT, depth: 0, mtime: 0 });
    }
    let crawl = Crawl {
        root: root.clone(),
        opts,
        cancel,
        leaves,
        progress,
        state: Mutex::new(state),
        ready: Condvar::new(),
    };
    thread::scope(|scope| {
        for _ in 1..opts.threads.max(1) {
            if let Err(e) = thread::Builder::new().spawn_scoped(scope, || crawl.worker()) {
                crawl.state.lock().unwrap().error = Some(e.into());
                crawl.ready.notify_all();
                break;
            }
        }
        crawl.worker();
    });
    let state = crawl.state.into_inner().unwrap();
    if let Some(err) = state.error {
        return Err(err);
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(NasError::Cancelled);
    }
    let (entries, names, names_lower) = state.builder.into_parts();
    Ok(NasCrawlBatch { entries, names, names_lower, truncated: state.truncated, root })
}

impl Crawl<'_> {
    fn stopped(&self, s: &State) -> bool {
        self.cancel.load(Ordering::Relaxed) || s.error.is_some()
            || self.opts.max_entries.is_some_and(|n| s.count >= n)
    }

    fn worker(&self) {
        let mut s = self.state.lock().unwrap();
        while !self.stopped(&s) {
            if let Some(dir) = s.pending.pop() {
                s.active += 1;
                drop(s);
                let result = self.scan(dir);
                s = self.state.lock().unwrap();
                s.active -= 1;
                if let Err(err) = result {
                    if s.error.is_none() || matches!(err, NasError::Disconnected(_)) {
                        s.error = Some(err);
                    }
                }
                self.ready.notify_all();
            } else if s.active == 0 {
                break;
            } else {
                s = self.ready.wait(s).unwrap();
            }
        }
    }

    fn add(&self, dir: &Dir, name: &str, attrs: u32, size: u64, mtime: i64) -> bool {
        let mut emit: Option<CrawlProgress> = None;
        let cont = {
            let mut s = self.state.lock().unwrap();
            if self.stopped(&s) {
                return false;
            }
            let folder = attrs & FILE_ATTRIBUTE_DIRECTORY != 0;
            let idx = s.builder.add_entry(0, dir.parent, name, folder, size, mtime);
            s.count += 1;
            let should_emit = self.progress.callback.is_some()
                && ((!s.emitted_initial && s.count >= 500)
                    || s.last_emit.elapsed() >= Duration::from_millis(1500));
            if should_emit {
                s.emitted_initial = true;
                s.last_emit = Instant::now();
                let batch = if self.progress.emit_batches {
                    let built = s.builder.clone_parts();
                    Some(NasCrawlBatch {
                        entries: built.0,
                        names: built.1,
                        names_lower: built.2,
                        truncated: true,
                        root: self.root.clone(),
                    })
                } else {
                    None
                };
                emit = Some(CrawlProgress {
                    count: s.count,
                    batch,
                });
            }
            if self.opts.max_entries == Some(s.count) {
                s.truncated = true;
                false
            } else {
                if folder && attrs & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
                    // Skip Synology recycle bin & thumbnail metadata trees so 70TB crawls stay fast.
                    if name.eq_ignore_ascii_case("#recycle") || name.eq_ignore_ascii_case("@eaDir") {
                        return true;
                    }
                    let depth = dir.depth + 1;
                    if self.opts.max_depth == Some(depth) {
                        s.truncated = true;
                    } else {
                        s.pending.push(Dir {
                            path: format!(r"{}\{}", dir.path, name), parent: idx, depth, mtime,
                        });
                        self.ready.notify_one();
                    }
                }
                true
            }
        };
        if let (Some(prog), Some(cb_lock)) = (emit, &self.progress.callback) {
            if let Ok(mut cb) = cb_lock.lock() {
                cb(prog);
            }
        }
        cont
    }

    fn scan(&self, dir: Dir) -> Result<(), NasError> {
        if let Some(cache) = &self.leaves {
            if let Some((stamp, files)) = cache.files.get(&dir.path) {
                if dir.mtime == *stamp && dir.parent != NO_PARENT {
                    for &id in files {
                        let rec = &cache.index.entries()[id as usize];
                        if !self.add(&dir, cache.index.name_of(id), 0, rec.size, rec.mtime_unix) {
                            break;
                        }
                    }
                    return Ok(());
                }
            }
        }
        let pattern = wide(&format!(r"{}\*", win32_search_path(&dir.path)));
        let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
        let handle = unsafe {
            FindFirstFileExW(pattern.as_ptr(), FindExInfoBasic, ptr::from_mut(&mut data).cast(),
                FindExSearchNameMatch, ptr::null(), FIND_FIRST_EX_LARGE_FETCH)
        };
        if handle == INVALID_HANDLE_VALUE {
            let e = io::Error::last_os_error();
            return match e.raw_os_error().map(|n| n as u32) {
                Some(ERROR_FILE_NOT_FOUND | ERROR_NO_MORE_FILES) => Ok(()),
                Some(ERROR_ACCESS_DENIED) if dir.parent != NO_PARENT => Ok(()),
                _ => Err(e.into()),
            };
        }
        let _guard = Search(handle);
        loop {
            let raw = data.cFileName.split(|&v| v == 0).next().unwrap();
            if raw != [46] && raw != [46, 46] {
                let name = String::from_utf16(raw)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                let size = (u64::from(data.nFileSizeHigh) << 32) | u64::from(data.nFileSizeLow);
                let time = data.ftLastWriteTime;
                let ticks = (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
                let mtime = (ticks / 10_000_000) as i64 - 11_644_473_600;
                if !self.add(&dir, &name, data.dwFileAttributes, size, mtime) {
                    return Ok(());
                }
            }
            if unsafe { FindNextFileW(handle, &mut data) } == 0 {
                let e = io::Error::last_os_error();
                return if e.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                    Ok(())
                } else {
                    Err(e.into())
                };
            }
        }
    }
}

struct Search(HANDLE);

impl Drop for Search {
    fn drop(&mut self) {
        unsafe { FindClose(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn cached_leaves_and_reparse_points() {
        let mut index = FileIndex::new();
        let id = index.add_source("test", r"\\nas\share", SourceKind::NasSmb);
        let parent = index.add_entry(id, NO_PARENT, "parent", true, 0, 10);
        let leaf = index.add_entry(id, parent, "leaf", true, 0, 20);
        let file = index.add_entry(id, leaf, "file", false, 123, 30);
        let cancel = AtomicBool::new(false);
        let mut leaves = cached_leaves(&index, id, &cancel).unwrap();
        assert_eq!(leaves.files.len(), 1);
        let path = long_unc(&index.full_path(leaf)).unwrap();
        let cached = leaves.files.remove(&path).unwrap();
        assert_eq!(cached, (20, vec![file]));
        // A cache miss here must fail locally without contacting a server.
        let path = std::env::temp_dir().join(format!("absent-{}", std::process::id()))
            .to_string_lossy().into_owned();
        leaves.files.insert(path.clone(), cached);
        let mut state = State::default();
        state.builder.add_source("test", r"\\nas\share", SourceKind::NasSmb);
        state.builder.add_entry(0, NO_PARENT, "leaf", true, 0, 20);
        let crawl = Crawl {
            root: path.clone(),
            opts: CrawlOptions::default(),
            cancel: &cancel,
            leaves: Some(leaves),
            progress: ProgressCfg::none(),
            state: Mutex::new(state),
            ready: Condvar::new(),
        };
        let dir = Dir { path: path.clone(), parent: 0, depth: 2, mtime: 20 };
        let attrs = FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT;
        assert!(crawl.add(&dir, "junction", attrs, 0, 0));
        crawl.scan(dir).unwrap();
        assert!(crawl.scan(Dir { path, parent: 0, depth: 2, mtime: 21 }).is_err());
        let state = crawl.state.into_inner().unwrap();
        assert!(state.pending.is_empty());
        let result = state.builder.build();
        assert_eq!(result.name_of(2), "file");
        assert_eq!(result.entries()[2].size, 123);
    }

    #[test]
    fn bounded_local_tree_and_cache_guard() {
        let root = std::env::temp_dir().join(format!("alleye-crawl-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        for folder in ["Team_ Folder", "second"] {
            fs::create_dir(root.join(folder)).unwrap();
            fs::write(root.join(folder).join("file.txt"), b"abc").unwrap();
        }
        let path = root.canonicalize().unwrap().to_str().unwrap().to_owned();
        let cancel = AtomicBool::new(false);
        let scan = |n, d| run(path.clone(), CrawlOptions {
            threads: 3, max_entries: Some(n), max_depth: Some(d),
        }, &cancel, None, ProgressCfg::none());
        let mut batch = scan(10, 3).unwrap();
        assert!(!batch.truncated);
        assert_eq!(batch.entries.len(), 4);

        let mut index = FileIndex::new();
        let unc = r"\\nas\share";
        let id = index.add_source("test", unc, SourceKind::NasSmb);
        batch.root = long_unc(unc).unwrap();
        batch.apply(&mut index, id, 123).unwrap();
        let paths: Vec<_> = index.entries().iter().enumerate()
            .filter(|(_, rec)| !rec.is_dir() && rec.size == 3)
            .map(|(i, _)| index.full_path(i as u32)).collect();
        assert_eq!(paths.len(), 2);
        assert!(paths.contains(&format!(r"{unc}\Team_ Folder\file.txt")));

        for mut partial in [scan(2, 3).unwrap(), scan(10, 1).unwrap()] {
            assert_eq!(partial.entries.len(), 2);
            assert!(partial.truncated);
            partial.root = batch.root.clone();
            assert!(partial.apply(&mut index, id, 456).is_err());
            assert_eq!(index.len(), 4);
            assert_eq!(index.source(id).unwrap().last_sync_unix, 123);
        }
        cancel.store(true, Ordering::Relaxed);
        assert!(matches!(scan(10, 3), Err(NasError::Cancelled)));
        fs::remove_dir_all(root).unwrap();
        cancel.store(false, Ordering::Relaxed);
        assert!(scan(10, 3).is_err());
    }

    #[test]
    fn progress_callback_emits_counts_and_batches() {
        let root = std::env::temp_dir().join(format!("alleye-prog-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir(&root).unwrap();
        for i in 0..520 {
            fs::write(root.join(format!("f{i}.txt")), b"x").unwrap();
        }
        let path = root.canonicalize().unwrap().to_str().unwrap().to_owned();
        let cancel = AtomicBool::new(false);
        let mut seen_counts = Vec::new();
        let mut seen_batch = false;
        let mut cb = |p: CrawlProgress| {
            seen_counts.push(p.count);
            if p.batch.is_some() {
                seen_batch = true;
            }
        };
        let progress = ProgressCfg {
            emit_batches: true,
            callback: Some(Mutex::new(&mut cb)),
        };
        let batch = run(
            path,
            CrawlOptions {
                threads: 2,
                max_entries: None,
                max_depth: None,
            },
            &cancel,
            None,
            progress,
        )
        .unwrap();
        let _ = fs::remove_dir_all(&root);
        assert_eq!(batch.entries.len(), 520);
        assert!(!seen_counts.is_empty(), "expected at least one progress callback");
        assert!(seen_batch, "expected streamed batch when emit_batches=true");
    }
}
