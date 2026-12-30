use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};

use windows_sys::Win32::Storage::FileSystem::{
    GetDriveTypeW, GetLogicalDriveStringsW, GetVolumeInformationW,
};

const DRIVE_FIXED: u32 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalDrive {
    pub letter: char,
    pub root_path: String,
    pub label: String,
    pub filesystem: String,
}

impl LocalDrive {
    pub fn display_name(&self) -> String {
        if self.label.is_empty() {
            format!("PC {}:", self.letter)
        } else {
            format!("PC {}: ({})", self.letter, self.label)
        }
    }
}

pub fn discover_local_drives() -> Vec<LocalDrive> {
    let mut buf = vec![0u16; 512];
    let len = unsafe { GetLogicalDriveStringsW(buf.len() as u32, buf.as_mut_ptr()) } as usize;
    if len == 0 || len >= buf.len() {
        return Vec::new();
    }

    let mut drives = Vec::new();
    for chunk in buf[..len].split(|&c| c == 0) {
        if chunk.is_empty() {
            continue;
        }
        let root = OsString::from_wide(chunk).to_string_lossy().into_owned();
        let root_w: Vec<u16> = root.encode_utf16().chain(Some(0)).collect();
        let dtype = unsafe { GetDriveTypeW(root_w.as_ptr()) };
        if dtype != DRIVE_FIXED {
            continue;
        }
        let Some(letter) = root.chars().next() else {
            continue;
        };

        let mut vol_name = [0u16; 261];
        let mut fs_name = [0u16; 64];
        let ok = unsafe {
            GetVolumeInformationW(
                root_w.as_ptr(),
                vol_name.as_mut_ptr(),
                vol_name.len() as u32,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                fs_name.as_mut_ptr(),
                fs_name.len() as u32,
            )
        };
        let (label, filesystem) = if ok != 0 {
            (utf16_nul_to_string(&vol_name), utf16_nul_to_string(&fs_name))
        } else {
            (String::new(), String::new())
        };

        drives.push(LocalDrive {
            letter: letter.to_ascii_uppercase(),
            root_path: root,
            label,
            filesystem,
        });
    }
    drives
}

fn utf16_nul_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    OsString::from_wide(&buf[..end]).to_string_lossy().into_owned()
}

#[allow(dead_code)]
pub(crate) fn to_wide_nul(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s).encode_wide().chain(Some(0)).collect()
}
