use super::{long_unc, win32_search_path, NasError, NasShare};
use std::{
    fs::{File, OpenOptions},
    io,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    ptr,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{ERROR_IO_INCOMPLETE, ERROR_IO_PENDING, ERROR_NOTIFY_ENUM_DIR, WAIT_TIMEOUT},
    Storage::FileSystem::*,
    System::IO::{CancelIoEx, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NasChangeKind {
    Added,
    Removed,
    Modified,
    RenamedOld,
    RenamedNew,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NasFileChange {
    pub kind: NasChangeKind,
    pub rel_path: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum NasEvent {
    Changes(Vec<NasFileChange>),
    Overflow,
    Disconnected,
    Reconnected,
}

pub struct NasWatcher {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl NasWatcher {
    /// Keep the guard alive while receiving events. Reconnects/overflow require an incremental refresh.
    pub fn start(share: &NasShare) -> Result<(Self, mpsc::Receiver<NasEvent>), NasError> {
        Self::spawn(long_unc(&share.unc_path)?)
    }

    fn spawn(path: String) -> Result<(Self, mpsc::Receiver<NasEvent>), NasError> {
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let worker = thread::Builder::new()
            .name("nas-watch".into())
            .spawn(move || {
                let delays = [2, 5, 15, 30];
                let mut attempt = 0;
                let mut offline = false;
                while !flag.load(Ordering::Relaxed) {
                    let result = OpenOptions::new()
                        .access_mode(FILE_LIST_DIRECTORY)
                        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED)
                        .open(win32_search_path(&path))
                        .and_then(|file| watch(file, &flag, &tx, &mut offline, &mut attempt));
                    if result.is_ok() || flag.load(Ordering::Relaxed) {
                        break;
                    }
                    if !offline && tx.send(NasEvent::Disconnected).is_err() {
                        break;
                    }
                    offline = true;
                    thread::park_timeout(Duration::from_secs(delays[attempt]));
                    attempt = (attempt + 1).min(delays.len() - 1);
                }
            })?;
        Ok((
            Self {
                stop,
                worker: Some(worker),
            },
            rx,
        ))
    }
}

impl Drop for NasWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}

fn should_ignore_rel(rel_path: &str) -> bool {
    rel_path
        .split(['\\', '/'])
        .any(|seg| seg.eq_ignore_ascii_case("#recycle") || seg.eq_ignore_ascii_case("@eaDir"))
}

fn parse_notify_buffer(bytes: &[u8]) -> Vec<NasFileChange> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    while offset + 12 <= bytes.len() {
        let next_off = u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize;
        let action = u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().unwrap());
        let name_len =
            u32::from_le_bytes(bytes[offset + 8..offset + 12].try_into().unwrap()) as usize;
        let name_start = offset + 12;
        let Some(name_end) = name_start.checked_add(name_len) else {
            break;
        };
        if name_end > bytes.len() || name_len % 2 != 0 {
            break;
        }
        let kind = match action {
            1 => Some(NasChangeKind::Added),      // FILE_ACTION_ADDED
            2 => Some(NasChangeKind::Removed),    // FILE_ACTION_REMOVED
            3 => Some(NasChangeKind::Modified),   // FILE_ACTION_MODIFIED
            4 => Some(NasChangeKind::RenamedOld), // FILE_ACTION_RENAMED_OLD_NAME
            5 => Some(NasChangeKind::RenamedNew), // FILE_ACTION_RENAMED_NEW_NAME
            _ => None,
        };
        if let Some(kind) = kind {
            let utf16: Vec<u16> = bytes[name_start..name_end]
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            let rel_path = String::from_utf16_lossy(&utf16);
            if !rel_path.is_empty() && !should_ignore_rel(&rel_path) {
                out.push(NasFileChange { kind, rel_path });
            }
        }
        if next_off == 0 {
            break;
        }
        let Some(next) = offset.checked_add(next_off) else {
            break;
        };
        if next <= offset || next >= bytes.len() {
            break;
        }
        offset = next;
    }
    out
}

fn watch(
    file: File,
    stop: &AtomicBool,
    tx: &mpsc::Sender<NasEvent>,
    offline: &mut bool,
    attempt: &mut usize,
) -> io::Result<()> {
    let handle = file.as_raw_handle();
    let filter = FILE_NOTIFY_CHANGE_FILE_NAME
        | FILE_NOTIFY_CHANGE_DIR_NAME
        | FILE_NOTIFY_CHANGE_SIZE
        | FILE_NOTIFY_CHANGE_LAST_WRITE;
    // SMB allows at most 64 KiB. Only one operation uses the file handle as its event.
    let mut buffer = [0u32; 16384];
    while !stop.load(Ordering::Relaxed) {
        let mut op: OVERLAPPED = unsafe { std::mem::zeroed() };
        let queued = unsafe {
            ReadDirectoryChangesW(
                handle,
                buffer.as_mut_ptr().cast(),
                size_of_val(&buffer) as u32,
                1,
                filter,
                ptr::null_mut(),
                &mut op,
                None,
            )
        };
        if queued == 0 {
            let e = io::Error::last_os_error();
            if e.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
                return Err(e);
            }
        }
        if *offline {
            *offline = false;
            let _ = tx.send(NasEvent::Reconnected);
        }
        let mut bytes = 0u32;
        let mut overflow = false;
        loop {
            if stop.load(Ordering::Relaxed) {
                // Cancellation is asynchronous. Drain it before releasing op or buffer.
                unsafe {
                    CancelIoEx(handle, &op);
                    GetOverlappedResult(handle, &op, &mut bytes, 1);
                }
                return Ok(());
            }
            if unsafe { GetOverlappedResultEx(handle, &op, &mut bytes, 200, 0) } != 0 {
                break;
            }
            let e = io::Error::last_os_error();
            match e.raw_os_error().map(|n| n as u32) {
                Some(WAIT_TIMEOUT | ERROR_IO_INCOMPLETE) => continue,
                Some(ERROR_NOTIFY_ENUM_DIR) => {
                    overflow = true;
                    break;
                }
                _ => return Err(e),
            }
        }
        *attempt = 0;
        let event = if overflow || bytes == 0 {
            NasEvent::Overflow
        } else {
            let raw = unsafe {
                std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), bytes as usize)
            };
            let changes = parse_notify_buffer(raw);
            if changes.is_empty() {
                continue;
            }
            NasEvent::Changes(changes)
        };
        if tx.send(event).is_err() {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn retries_missing_directory_and_reports_nested_change() {
        let root = std::env::temp_dir().join(format!("alleye-watch-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (watch, rx) = NasWatcher::spawn(root.to_str().unwrap().into()).unwrap();
        let next = || rx.recv_timeout(Duration::from_secs(6)).unwrap();
        assert_eq!(next(), NasEvent::Disconnected);
        fs::create_dir(&root).unwrap();
        let child = root.join("nested");
        fs::create_dir(&child).unwrap();
        assert_eq!(next(), NasEvent::Reconnected);

        let file_a = child.join("file_a.txt");
        let file_b = child.join("file_b.txt");
        fs::write(&file_a, b"test").unwrap();
        let mut saw_added = false;
        while let Ok(ev) = rx.recv_timeout(Duration::from_millis(800)) {
            if let NasEvent::Changes(list) = ev {
                if list
                    .iter()
                    .any(|c| c.kind == NasChangeKind::Added && c.rel_path.ends_with("file_a.txt"))
                {
                    saw_added = true;
                    break;
                }
            }
        }
        assert!(saw_added, "expected Added event for nested\\file_a.txt");

        fs::rename(&file_a, &file_b).unwrap();
        let mut saw_old = false;
        let mut saw_new = false;
        while let Ok(ev) = rx.recv_timeout(Duration::from_millis(800)) {
            if let NasEvent::Changes(list) = ev {
                for c in list {
                    if c.kind == NasChangeKind::RenamedOld && c.rel_path.ends_with("file_a.txt") {
                        saw_old = true;
                    }
                    if c.kind == NasChangeKind::RenamedNew && c.rel_path.ends_with("file_b.txt") {
                        saw_new = true;
                    }
                }
                if saw_old && saw_new {
                    break;
                }
            }
        }
        assert!(saw_old && saw_new, "expected RenamedOld/RenamedNew events");

        fs::remove_file(&file_b).unwrap();
        let mut saw_removed = false;
        while let Ok(ev) = rx.recv_timeout(Duration::from_millis(800)) {
            if let NasEvent::Changes(list) = ev {
                if list
                    .iter()
                    .any(|c| c.kind == NasChangeKind::Removed && c.rel_path.ends_with("file_b.txt"))
                {
                    saw_removed = true;
                    break;
                }
            }
        }
        assert!(saw_removed, "expected Removed event for nested\\file_b.txt");

        drop(watch);
        fs::remove_dir_all(root).unwrap();
    }
}
