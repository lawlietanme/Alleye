use std::collections::VecDeque;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Instant;

use alleye_core::{IndexBuilder, SourceKind, NO_PARENT};
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::Storage::FileSystem::{
    FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FIND_FIRST_EX_LARGE_FETCH,
    WIN32_FIND_DATAW,
};

use crate::drives::to_wide_nul;
use crate::{filetime_to_unix_secs, LocalError, LocalScanBatch, ScanMethod};

struct RawItem {
    parent_key: u32,
    self_key: u32,
    name: String,
    is_dir: bool,
    size: u64,
    mtime_unix: i64,
}

struct WorkQueue {
    dirs: VecDeque<(String, u32)>,
    active: usize,
    done: bool,
}

/// Multi-threaded Win32 directory crawler using `FindFirstFileExW(FindExInfoBasic,
/// FIND_FIRST_EX_LARGE_FETCH)`. Safe non-admin fallback for NTFS and any local folder.
pub fn scan_folder_parallel(
    root: &str,
    cancel: &AtomicBool,
    max_entries: Option<usize>,
) -> Result<LocalScanBatch, LocalError> {
    let t0 = Instant::now();
    let root_norm = normalize_dir_root(root);
    let threads = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 8))
        .unwrap_or(4);

    let queue = Mutex::new(WorkQueue {
        dirs: VecDeque::from([(root_norm.clone(), NO_PARENT)]),
        active: 0,
        done: false,
    });
    let cv = Condvar::new();
    let items: Mutex<Vec<RawItem>> = Mutex::new(Vec::with_capacity(max_entries.unwrap_or(16_384)));
    let next_key = AtomicUsize::new(0);
    let skipped_dirs = AtomicUsize::new(0);
    let count = AtomicUsize::new(0);

    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                let mut local_buf = Vec::with_capacity(256);
                loop {
                    if cancel.load(Ordering::Relaxed) {
                        let mut q = queue.lock().unwrap();
                        q.done = true;
                        cv.notify_all();
                        return;
                    }
                    if let Some(limit) = max_entries {
                        if count.load(Ordering::Relaxed) >= limit {
                            let mut q = queue.lock().unwrap();
                            q.done = true;
                            cv.notify_all();
                            return;
                        }
                    }

                    let task = {
                        let mut q = queue.lock().unwrap();
                        loop {
                            if q.done {
                                return;
                            }
                            if let Some(dir) = q.dirs.pop_front() {
                                q.active += 1;
                                break dir;
                            }
                            if q.active == 0 {
                                q.done = true;
                                cv.notify_all();
                                return;
                            }
                            q = cv.wait(q).unwrap();
                        }
                    };

                    let (dir_path, parent_key) = task;
                    let mut child_dirs = Vec::new();
                    local_buf.clear();

                    let ok = enumerate_dir(&dir_path, |name, attrs, size, mtime_unix| {
                        let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0;
                        let is_reparse = (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
                        let cur = count.fetch_add(1, Ordering::Relaxed);
                        if let Some(limit) = max_entries {
                            if cur >= limit {
                                return false;
                            }
                        }
                        let self_key = next_key.fetch_add(1, Ordering::Relaxed) as u32;
                        local_buf.push(RawItem {
                            parent_key,
                            self_key,
                            name,
                            is_dir,
                            size,
                            mtime_unix,
                        });
                        if is_dir && !is_reparse {
                            let last = local_buf.last().unwrap();
                            let child_path = join_win(&dir_path, &last.name);
                            child_dirs.push((child_path, self_key));
                        }
                        true
                    });

                    if !ok {
                        skipped_dirs.fetch_add(1, Ordering::Relaxed);
                    }

                    if !local_buf.is_empty() {
                        items.lock().unwrap().append(&mut local_buf);
                    }

                    {
                        let mut q = queue.lock().unwrap();
                        q.active -= 1;
                        if !q.done {
                            for d in child_dirs {
                                q.dirs.push_back(d);
                            }
                        }
                        if q.dirs.is_empty() && q.active == 0 {
                            q.done = true;
                        }
                        cv.notify_all();
                    }
                }
            });
        }
    });

    if cancel.load(Ordering::Relaxed) {
        return Err(LocalError::Cancelled);
    }

    let raw = items.into_inner().unwrap();
    let mut key_to_idx = std::collections::HashMap::with_capacity(raw.len());
    let mut builder = IndexBuilder::with_capacity(raw.len(), 28);
    let src_id = builder.add_source(&root_norm, &root_norm, SourceKind::LocalFolder);

    for item in &raw {
        let idx = builder.add_entry(
            src_id,
            NO_PARENT,
            &item.name,
            item.is_dir,
            item.size,
            item.mtime_unix,
        );
        key_to_idx.insert(item.self_key, idx);
    }

    let (mut entries, names, names_lower) = builder.into_parts();
    for (i, item) in raw.iter().enumerate() {
        if item.parent_key != NO_PARENT {
            if let Some(&parent_idx) = key_to_idx.get(&item.parent_key) {
                entries[i].parent_idx = parent_idx;
            }
        }
    }

    Ok(LocalScanBatch {
        root_path: root_norm,
        method: ScanMethod::ParallelWin32,
        entries,
        names,
        names_lower,
        usn_journal_id: None,
        next_usn: None,
        elapsed_ms: t0.elapsed().as_millis() as u64,
        skipped_dirs: skipped_dirs.load(Ordering::Relaxed),
    })
}

fn enumerate_dir(dir: &str, mut on_entry: impl FnMut(String, u32, u64, i64) -> bool) -> bool {
    let pattern = if dir.len() > 240 && !dir.starts_with(r"\\?\") {
        format!(r"\\?\{}\*", dir.trim_end_matches('\\'))
    } else if dir.ends_with('\\') {
        format!("{dir}*")
    } else {
        format!(r"{dir}\*")
    };
    let pat_w = to_wide_nul(&pattern);
    let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
    let handle = unsafe {
        FindFirstFileExW(
            pat_w.as_ptr(),
            FindExInfoBasic,
            &mut data as *mut _ as *mut core::ffi::c_void,
            FindExSearchNameMatch,
            std::ptr::null(),
            FIND_FIRST_EX_LARGE_FETCH,
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return false;
    }

    loop {
        let len = data
            .cFileName
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(data.cFileName.len());
        let slice = &data.cFileName[..len];
        let is_dot = len == 1 && slice[0] == b'.' as u16;
        let is_dotdot = len == 2 && slice[0] == b'.' as u16 && slice[1] == b'.' as u16;
        if !is_dot && !is_dotdot {
            let name = OsString::from_wide(slice).to_string_lossy().into_owned();
            let size = ((data.nFileSizeHigh as u64) << 32) | (data.nFileSizeLow as u64);
            let mtime_unix = filetime_to_unix_secs(
                data.ftLastWriteTime.dwHighDateTime,
                data.ftLastWriteTime.dwLowDateTime,
            );
            if !on_entry(name, data.dwFileAttributes, size, mtime_unix) {
                break;
            }
        }
        let next_ok = unsafe { FindNextFileW(handle, &mut data) };
        if next_ok == 0 {
            break;
        }
    }

    unsafe {
        FindClose(handle);
    }
    true
}

fn normalize_dir_root(root: &str) -> String {
    let t = root.trim_end_matches(['\\', '/']);
    if t.len() == 2 && t.as_bytes()[1] == b':' {
        format!(r"{t}\")
    } else {
        t.to_string()
    }
}

fn join_win(parent: &str, name: &str) -> String {
    if parent.ends_with('\\') {
        format!("{parent}{name}")
    } else {
        format!(r"{parent}\{name}")
    }
}
