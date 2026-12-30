//! Step 2: Local PC drive discovery, NTFS MFT/USN Journal scanner, and parallel Win32 fallback.

mod drives;
mod fallback;
mod mft;

use std::fmt;
use std::sync::atomic::AtomicBool;

use alleye_core::EntryRecord;

pub use drives::{discover_local_drives, LocalDrive};
pub use fallback::scan_folder_parallel;
pub use mft::scan_ntfs_mft;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanMethod {
    NtfsMft,
    ParallelWin32,
}

#[derive(Debug, Clone)]
pub struct LocalScanBatch {
    pub root_path: String,
    pub method: ScanMethod,
    pub entries: Vec<EntryRecord>,
    pub names: Vec<u8>,
    pub names_lower: Vec<u8>,
    pub usn_journal_id: Option<u64>,
    pub next_usn: Option<i64>,
    pub elapsed_ms: u64,
    pub skipped_dirs: usize,
}

#[derive(Debug)]
pub enum LocalError {
    AccessDenied(String),
    Cancelled,
    Io(String),
}

impl fmt::Display for LocalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AccessDenied(msg) => write!(f, "access denied: {msg}"),
            Self::Cancelled => write!(f, "scan cancelled"),
            Self::Io(msg) => write!(f, "local scan error: {msg}"),
        }
    }
}

impl std::error::Error for LocalError {}

/// Scans a local drive: attempts raw NTFS MFT/USN enumeration first (when `max_entries` is `None`
/// and the volume is NTFS), and automatically falls back to multi-threaded Win32 traversal when
/// running without Administrator privileges.
pub fn scan_local_drive(
    drive: &LocalDrive,
    cancel: &AtomicBool,
    max_entries: Option<usize>,
) -> Result<LocalScanBatch, LocalError> {
    if max_entries.is_none() && drive.filesystem.eq_ignore_ascii_case("NTFS") {
        match scan_ntfs_mft(drive.letter, cancel) {
            Ok(batch) => return Ok(batch),
            Err(LocalError::Cancelled) => return Err(LocalError::Cancelled),
            Err(LocalError::AccessDenied(_)) | Err(LocalError::Io(_)) => {
                // Fall back to parallel Win32 traversal when non-admin or USN journal unavailable.
            }
        }
    }
    scan_folder_parallel(&drive.root_path, cancel, max_entries)
}

#[inline]
pub(crate) fn filetime_to_unix_secs(high: u32, low: u32) -> i64 {
    let ticks = ((high as u64) << 32) | (low as u64);
    const EPOCH_DIFF_SECS: i64 = 11_644_473_600;
    ((ticks / 10_000_000) as i64).saturating_sub(EPOCH_DIFF_SECS)
}
