//! Windows SMB discovery, staged indexing and recursive change notifications.

use std::io;
use windows_sys::Win32::{
    Foundation::*,
    NetworkManagement::WNet::WNetGetConnectionW,
    Storage::FileSystem::{GetDriveTypeW, GetLogicalDriveStringsW},
};

mod crawl;
mod watcher;

pub use alleye_core::{FileIndex, SourceInfo, SourceKind};
pub use crawl::{
    crawl_nas_share, crawl_nas_share_with_progress, refresh_nas_share, CrawlOptions, CrawlProgress,
    NasCrawlBatch,
};
pub use watcher::{NasChangeKind, NasEvent, NasFileChange, NasWatcher};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NasShare {
    pub drive_letter: Option<char>,
    pub unc_path: String,
    pub display_label: String,
}

#[derive(Debug)]
pub enum NasError {
    Disconnected(io::Error),
    Io(io::Error),
    Cancelled,
}

impl From<io::Error> for NasError {
    fn from(err: io::Error) -> Self {
        match err.raw_os_error().map(|n| n as u32) {
            Some(ERROR_BAD_NETPATH | ERROR_NETNAME_DELETED | ERROR_NETWORK_UNREACHABLE
                | ERROR_UNEXP_NET_ERR | ERROR_BAD_NET_NAME | ERROR_SEM_TIMEOUT
                | ERROR_CONNECTION_UNAVAIL | ERROR_NOT_CONNECTED | ERROR_NETWORK_BUSY
                | ERROR_CONNECTION_ABORTED | ERROR_HOST_UNREACHABLE) => Self::Disconnected(err),
            _ => Self::Io(err),
        }
    }
}

impl std::fmt::Display for NasError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Disconnected(e) => write!(f, "NAS disconnected: {e}"),
            Self::Io(e) => e.fmt(f),
            Self::Cancelled => f.write_str("NAS crawl cancelled"),
        }
    }
}

impl std::error::Error for NasError {}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn long_unc(path: &str) -> Result<String, NasError> {
    let path = path.replace('/', "\\");
    let prefix = r"\\?\UNC\";
    let tail = if path.get(..prefix.len()).is_some_and(|s| s.eq_ignore_ascii_case(prefix)) {
        &path[prefix.len()..]
    } else {
        path.strip_prefix(r"\\").unwrap_or("")
    };
    let tail = tail.trim_end_matches('\\');
    if !tail.contains('\\') || tail.contains(['\0', '*', '?', ':'])
        || tail.split('\\').any(|s| matches!(s, "" | "." | ".."))
    {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "expected UNC server and share").into());
    }
    Ok(format!("{prefix}{tail}"))
}

/// Converts `\\?\UNC\server\share...` back to standard `\\server\share...` when the path fits
/// comfortably under MAX_PATH so Synology SMB shares do not reject/hang on extended prefixes.
pub(crate) fn win32_search_path(path: &str) -> String {
    const LONG_PREFIX: &str = r"\\?\UNC\";
    if let Some(tail) = path
        .get(..LONG_PREFIX.len())
        .filter(|s| s.eq_ignore_ascii_case(LONG_PREFIX))
        .map(|_| &path[LONG_PREFIX.len()..])
    {
        let normal = format!(r"\\{tail}");
        if normal.encode_utf16().count() <= 240 {
            return normal;
        }
    }
    path.to_string()
}

/// Best effort. Unavailable mappings are omitted, never used to evict cached sources.
pub fn discover_nas_drives() -> Vec<NasShare> {
    const DRIVE_REMOTE: u32 = 4;
    let mut drives = vec![0u16; 128];
    loop {
        let n = unsafe { GetLogicalDriveStringsW(drives.len() as u32, drives.as_mut_ptr()) } as usize;
        if n == 0 {
            return vec![];
        }
        if n < drives.len() {
            drives.truncate(n);
            break;
        }
        drives.resize(n + 1, 0);
    }

    let mut shares = Vec::new();
    for root in drives.split(|&c| c == 0).filter(|s| s.len() == 3) {
        let drive = [root[0], root[1], root[2], 0];
        if unsafe { GetDriveTypeW(drive.as_ptr()) } != DRIVE_REMOTE {
            continue;
        }
        let letter = char::from(root[0] as u8);
        let local = [root[0], root[1], 0];
        let mut remote = vec![0u16; 256];
        loop {
            let mut len = remote.len() as u32;
            let rc = unsafe { WNetGetConnectionW(local.as_ptr(), remote.as_mut_ptr(), &mut len) };
            if rc == ERROR_MORE_DATA && len as usize > remote.len() {
                remote.resize(len as usize, 0);
                continue;
            }
            if rc == NO_ERROR {
                let end = remote.iter().position(|&c| c == 0).unwrap_or(remote.len());
                if let Ok(path) = String::from_utf16(&remote[..end]) {
                    if let Ok(full) = long_unc(&path) {
                        let unc_path = full.replacen(r"\\?\UNC\", r"\\", 1);
                        shares.push(NasShare {
                            drive_letter: Some(letter),
                            display_label: format!("{letter}: {unc_path}"),
                            unc_path,
                        });
                    }
                }
            }
            break;
        }
    }
    shares
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_spaces_and_extended_paths() {
        let expected = r"\\?\UNC\nas\Team_ Folder\ Đồ án ";
        assert_eq!(long_unc("//nas/Team_ Folder/ Đồ án /").unwrap(), expected);
        assert_eq!(long_unc(expected).unwrap(), expected);
        assert_eq!(long_unc(r"\\nas\share\").unwrap(), r"\\?\UNC\nas\share");
        for bad in ["Z:\\", r"\\nas", r"\\nas\..\x", r"\\.\C$\x", "\\\\nas\\a\0b"] {
            assert!(long_unc(bad).is_err());
        }
    }

    #[test]
    fn classifies_smb_failures() {
        for code in [53, 64, 1231, 59, 67, 121] {
            let err = io::Error::from_raw_os_error(code);
            assert!(matches!(NasError::from(err), NasError::Disconnected(_)));
        }
        assert!(matches!(NasError::from(io::Error::from_raw_os_error(5)), NasError::Io(_)));
    }
}
