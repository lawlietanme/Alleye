use std::collections::HashMap;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use alleye_core::{IndexBuilder, SourceKind, NO_PARENT};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_HANDLE_EOF, GENERIC_READ,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::Ioctl::{FSCTL_ENUM_USN_DATA, FSCTL_QUERY_USN_JOURNAL};
use windows_sys::Win32::System::IO::DeviceIoControl;

use crate::drives::to_wide_nul;
use crate::{LocalError, LocalScanBatch, ScanMethod};

#[repr(C)]
struct UsnJournalDataV0 {
    usn_journal_id: u64,
    first_usn: i64,
    next_usn: i64,
    lowest_valid_usn: i64,
    max_usn: i64,
    maximum_size: u64,
    allocation_delta: u64,
}

#[repr(C)]
struct MftEnumDataV0 {
    start_file_reference_number: u64,
    low_usn: i64,
    high_usn: i64,
}

#[repr(C)]
struct UsnRecordV2Header {
    record_length: u32,
    major_version: u16,
    minor_version: u16,
    file_reference_number: u64,
    parent_file_reference_number: u64,
    usn: i64,
    time_stamp: i64,
    reason: u32,
    source_info: u32,
    security_id: u32,
    file_attributes: u32,
    file_name_length: u16,
    file_name_offset: u16,
}

struct TempEntry {
    parent_frn: u64,
    name: String,
    is_dir: bool,
    mtime_unix: i64,
}

const FILE_REF_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;
const ROOT_FRN: u64 = 5;

/// Enumerates all files and directories on an NTFS volume using the USN Journal / MFT.
/// Requires Administrator privileges; returns `LocalError::AccessDenied` otherwise.
pub fn scan_ntfs_mft(drive_letter: char, cancel: &AtomicBool) -> Result<LocalScanBatch, LocalError> {
    let t0 = Instant::now();
    let letter = drive_letter.to_ascii_uppercase();
    let vol_path = format!(r"\\.\{letter}:");
    let vol_w = to_wide_nul(&vol_path);

    let handle = unsafe {
        CreateFileW(
            vol_w.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        let err = unsafe { GetLastError() };
        if err == ERROR_ACCESS_DENIED {
            return Err(LocalError::AccessDenied(vol_path));
        }
        return Err(LocalError::Io(format!("CreateFileW({vol_path}) failed: {err}")));
    }

    struct HandleGuard(windows_sys::Win32::Foundation::HANDLE);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
    let _guard = HandleGuard(handle);

    let mut journal = UsnJournalDataV0 {
        usn_journal_id: 0,
        first_usn: 0,
        next_usn: 0,
        lowest_valid_usn: 0,
        max_usn: 0,
        maximum_size: 0,
        allocation_delta: 0,
    };
    let mut bytes_returned: u32 = 0;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_QUERY_USN_JOURNAL,
            std::ptr::null(),
            0,
            &mut journal as *mut _ as *mut core::ffi::c_void,
            std::mem::size_of::<UsnJournalDataV0>() as u32,
            &mut bytes_returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        let err = unsafe { GetLastError() };
        if err == ERROR_ACCESS_DENIED {
            return Err(LocalError::AccessDenied(vol_path));
        }
        return Err(LocalError::Io(format!("FSCTL_QUERY_USN_JOURNAL({vol_path}) failed: {err}")));
    }

    let mut med = MftEnumDataV0 {
        start_file_reference_number: 0,
        low_usn: 0,
        high_usn: journal.next_usn,
    };
    let mut buf = vec![0u8; 64 * 1024];
    let mut temp: HashMap<u64, TempEntry> = HashMap::with_capacity(131_072);

    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(LocalError::Cancelled);
        }
        let ok = unsafe {
            DeviceIoControl(
                handle,
                FSCTL_ENUM_USN_DATA,
                &med as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<MftEnumDataV0>() as u32,
                buf.as_mut_ptr() as *mut core::ffi::c_void,
                buf.len() as u32,
                &mut bytes_returned,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            if err == ERROR_HANDLE_EOF {
                break;
            }
            return Err(LocalError::Io(format!("FSCTL_ENUM_USN_DATA({vol_path}) failed: {err}")));
        }

        if (bytes_returned as usize) < 8 {
            break;
        }
        let next_start = u64::from_le_bytes(buf[0..8].try_into().unwrap());
        let mut offset = 8usize;
        let limit = bytes_returned as usize;

        while offset + std::mem::size_of::<UsnRecordV2Header>() <= limit {
            let hdr_ptr = buf[offset..].as_ptr() as *const UsnRecordV2Header;
            // SAFETY: checked offset + size_of::<UsnRecordV2Header>() <= limit.
            let hdr = unsafe { hdr_ptr.read_unaligned() };
            if hdr.record_length == 0 || offset + hdr.record_length as usize > limit {
                break;
            }
            if hdr.major_version == 2 {
                let name_start = offset + hdr.file_name_offset as usize;
                let name_end = name_start + hdr.file_name_length as usize;
                if name_end <= offset + hdr.record_length as usize && hdr.file_name_length % 2 == 0 {
                    let utf16: Vec<u16> = buf[name_start..name_end]
                        .chunks_exact(2)
                        .map(|c| u16::from_le_bytes([c[0], c[1]]))
                        .collect();
                    let name = OsString::from_wide(&utf16).to_string_lossy().into_owned();
                    let frn = hdr.file_reference_number & FILE_REF_MASK;
                    let parent_frn = hdr.parent_file_reference_number & FILE_REF_MASK;
                    let is_dir = (hdr.file_attributes & FILE_ATTRIBUTE_DIRECTORY) != 0;
                    let mtime_unix = crate::filetime_to_unix_secs(
                        (hdr.time_stamp as u64 >> 32) as u32,
                        hdr.time_stamp as u32,
                    );
                    temp.insert(
                        frn,
                        TempEntry {
                            parent_frn,
                            name,
                            is_dir,
                            mtime_unix,
                        },
                    );
                }
            }
            offset += hdr.record_length as usize;
        }

        if next_start == med.start_file_reference_number {
            break;
        }
        med.start_file_reference_number = next_start;
    }

    // Two-pass build: emit directories first so parent_idx is guaranteed to exist and be a dir.
    let mut frn_to_idx: HashMap<u64, u32> = HashMap::with_capacity(temp.len());
    let mut builder = IndexBuilder::with_capacity(temp.len(), 28);
    let root_path = format!(r"{letter}:\");
    let src_id = builder.add_source(format!("PC {letter}:"), &root_path, SourceKind::LocalNtfs);

    for (&frn, ent) in &temp {
        if ent.is_dir {
            let idx = builder.add_entry(src_id, NO_PARENT, &ent.name, true, 0, ent.mtime_unix);
            frn_to_idx.insert(frn, idx);
        }
    }
    for (&frn, ent) in &temp {
        if !ent.is_dir {
            let idx = builder.add_entry(src_id, NO_PARENT, &ent.name, false, 0, ent.mtime_unix);
            frn_to_idx.insert(frn, idx);
        }
    }

    let (mut entries, names, names_lower) = builder.into_parts();
    for (&frn, ent) in &temp {
        if ent.parent_frn == ROOT_FRN {
            continue;
        }
        if let (Some(&child_idx), Some(&parent_idx)) =
            (frn_to_idx.get(&frn), frn_to_idx.get(&ent.parent_frn))
        {
            if child_idx != parent_idx && entries[parent_idx as usize].is_dir() {
                entries[child_idx as usize].parent_idx = parent_idx;
            }
        }
    }

    Ok(LocalScanBatch {
        root_path,
        method: ScanMethod::NtfsMft,
        entries,
        names,
        names_lower,
        usn_journal_id: Some(journal.usn_journal_id),
        next_usn: Some(journal.next_usn),
        elapsed_ms: t0.elapsed().as_millis() as u64,
        skipped_dirs: 0,
    })
}
