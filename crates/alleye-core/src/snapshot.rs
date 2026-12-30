use std::fmt;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::Path;

use crate::index::{EntryRecord, FileIndex, SourceInfo, SourceKind, NO_PARENT};

pub const SNAPSHOT_MAGIC: &[u8; 8] = b"ALLEYE01";
pub const SNAPSHOT_VERSION: u32 = 2;

#[derive(Debug)]
pub enum SnapshotError {
    Io(io::Error),
    InvalidMagic,
    UnsupportedVersion(u32),
    CorruptData(&'static str),
}

impl fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "snapshot I/O error: {e}"),
            Self::InvalidMagic => write!(f, "invalid Alleye snapshot magic"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported snapshot version: {v}"),
            Self::CorruptData(msg) => write!(f, "corrupt snapshot data: {msg}"),
        }
    }
}

impl std::error::Error for SnapshotError {}

impl From<io::Error> for SnapshotError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

impl FileIndex {
    /// Atomically persists the index to `<path>.<pid>.tmp`, flushes/syncs to disk, then replaces
    /// `<path>`. Uses Win32 `ReplaceFileW` on Windows when the destination exists so a crash or
    /// failure never deletes the previous snapshot.
    pub fn save_atomic(&self, path: &Path) -> Result<(), SnapshotError> {
        let mut tmp_name = path.as_os_str().to_os_string();
        tmp_name.push(format!(".{}.tmp", std::process::id()));
        let tmp_path = std::path::PathBuf::from(tmp_name);

        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }

        {
            let file = File::create(&tmp_path)?;
            let mut w = BufWriter::with_capacity(256 * 1024, file);

            w.write_all(SNAPSHOT_MAGIC)?;
            w.write_all(&SNAPSHOT_VERSION.to_le_bytes())?;

            let source_count = u32::try_from(self.sources.len())
                .map_err(|_| SnapshotError::CorruptData("too many sources"))?;
            w.write_all(&source_count.to_le_bytes())?;
            for src in &self.sources {
                w.write_all(&src.id.to_le_bytes())?;
                w.write_all(&[
                    src.kind as u8,
                    u8::from(src.online),
                    src.alias_drive.unwrap_or(0),
                ])?;
                w.write_all(&src.last_sync_unix.to_le_bytes())?;
                write_str(&mut w, &src.label)?;
                write_str(&mut w, &src.root_path)?;
            }

            let entry_count = u32::try_from(self.entries.len())
                .map_err(|_| SnapshotError::CorruptData("too many entries"))?;
            w.write_all(&entry_count.to_le_bytes())?;
            for rec in &self.entries {
                w.write_all(&rec.source_id.to_le_bytes())?;
                w.write_all(&rec.flags.to_le_bytes())?;
                w.write_all(&rec.parent_idx.to_le_bytes())?;
                w.write_all(&rec.name_off.to_le_bytes())?;
                w.write_all(&rec.lower_off.to_le_bytes())?;
                w.write_all(&rec.ext_hash.to_le_bytes())?;
                w.write_all(&rec.name_len.to_le_bytes())?;
                w.write_all(&rec.lower_len.to_le_bytes())?;
                w.write_all(&rec.size.to_le_bytes())?;
                w.write_all(&rec.mtime_unix.to_le_bytes())?;
            }

            w.write_all(&(self.names.len() as u64).to_le_bytes())?;
            w.write_all(&self.names)?;
            w.write_all(&(self.names_lower.len() as u64).to_le_bytes())?;
            w.write_all(&self.names_lower)?;

            w.flush()?;
            let inner = w
                .into_inner()
                .map_err(|e| SnapshotError::Io(e.into_error()))?;
            inner.sync_all()?;
        }

        replace_file(&tmp_path, path)?;
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self, SnapshotError> {
        let file = File::open(path)?;
        let file_len = file.metadata()?.len();
        let mut r = BufReader::with_capacity(256 * 1024, file);
        let mut pos: u64 = 0;

        let mut magic = [0u8; 8];
        r.read_exact(&mut magic)?;
        pos += 8;
        if &magic != SNAPSHOT_MAGIC {
            return Err(SnapshotError::InvalidMagic);
        }

        let version = read_u32(&mut r)?;
        pos += 4;
        if version != SNAPSHOT_VERSION {
            return Err(SnapshotError::UnsupportedVersion(version));
        }

        let source_count = read_u32(&mut r)? as usize;
        pos += 4;
        let min_source_bytes = (source_count as u64)
            .checked_mul(21)
            .ok_or(SnapshotError::CorruptData("source count overflow"))?;
        if min_source_bytes > file_len.saturating_sub(pos) {
            return Err(SnapshotError::CorruptData("source count exceeds file size"));
        }
        let mut sources = Vec::with_capacity(source_count);
        for expected_id in 0..source_count {
            let id = read_u16(&mut r)?;
            pos += 2;
            if id as usize != expected_id {
                return Err(SnapshotError::CorruptData("non-sequential source id"));
            }
            let mut flags = [0u8; 3];
            r.read_exact(&mut flags)?;
            pos += 3;
            let kind = SourceKind::from_u8(flags[0])
                .ok_or(SnapshotError::CorruptData("invalid source kind"))?;
            let online = flags[1] != 0;
            let alias_drive = match flags[2] {
                0 => None,
                b if b.is_ascii_alphabetic() => Some(b.to_ascii_uppercase()),
                _ => return Err(SnapshotError::CorruptData("invalid alias drive")),
            };
            let last_sync_unix = read_u64(&mut r)?;
            pos += 8;
            let label = read_str(&mut r, file_len, &mut pos)?;
            let root_path = read_str(&mut r, file_len, &mut pos)?;
            sources.push(SourceInfo {
                id,
                label,
                root_path,
                kind,
                online,
                last_sync_unix,
                alias_drive,
            });
        }

        let entry_count = read_u32(&mut r)? as usize;
        pos += 4;
        let entries_bytes = (entry_count as u64)
            .checked_mul(40)
            .ok_or(SnapshotError::CorruptData("entry count overflow"))?;
        if entries_bytes > file_len.saturating_sub(pos) {
            return Err(SnapshotError::CorruptData("entry count exceeds file size"));
        }
        let mut entries = Vec::with_capacity(entry_count);
        let mut buf40 = [0u8; 40];
        for _ in 0..entry_count {
            r.read_exact(&mut buf40)?;
            pos += 40;
            let source_id = u16::from_le_bytes([buf40[0], buf40[1]]);
            let flags = u16::from_le_bytes([buf40[2], buf40[3]]);
            let parent_idx = u32::from_le_bytes(buf40[4..8].try_into().unwrap());
            let name_off = u32::from_le_bytes(buf40[8..12].try_into().unwrap());
            let lower_off = u32::from_le_bytes(buf40[12..16].try_into().unwrap());
            let ext_hash = u32::from_le_bytes(buf40[16..20].try_into().unwrap());
            let name_len = u16::from_le_bytes([buf40[20], buf40[21]]);
            let lower_len = u16::from_le_bytes([buf40[22], buf40[23]]);
            let size = u64::from_le_bytes(buf40[24..32].try_into().unwrap());
            let mtime_unix = i64::from_le_bytes(buf40[32..40].try_into().unwrap());

            if (source_id as usize) >= sources.len() {
                return Err(SnapshotError::CorruptData("entry source_id out of bounds"));
            }
            if parent_idx != NO_PARENT && (parent_idx as usize) >= entry_count {
                return Err(SnapshotError::CorruptData("entry parent_idx out of bounds"));
            }

            entries.push(EntryRecord {
                source_id,
                flags,
                parent_idx,
                name_off,
                lower_off,
                ext_hash,
                name_len,
                lower_len,
                size,
                mtime_unix,
            });
        }

        let names_len_u64 = read_u64(&mut r)?;
        pos += 8;
        if names_len_u64 > file_len.saturating_sub(pos) {
            return Err(SnapshotError::CorruptData("names arena exceeds file size"));
        }
        let names_len = usize::try_from(names_len_u64)
            .map_err(|_| SnapshotError::CorruptData("names arena size overflow"))?;
        let mut names = vec![0u8; names_len];
        r.read_exact(&mut names)?;
        pos += names_len_u64;

        let names_lower_len_u64 = read_u64(&mut r)?;
        pos += 8;
        if names_lower_len_u64 > file_len.saturating_sub(pos) {
            return Err(SnapshotError::CorruptData("names_lower arena exceeds file size"));
        }
        let names_lower_len = usize::try_from(names_lower_len_u64)
            .map_err(|_| SnapshotError::CorruptData("names_lower arena size overflow"))?;
        let mut names_lower = vec![0u8; names_lower_len];
        r.read_exact(&mut names_lower)?;

        // Validate arena bounds, UTF-8, and parent tree invariants once on load.
        std::str::from_utf8(&names)
            .map_err(|_| SnapshotError::CorruptData("names arena is not valid UTF-8"))?;
        std::str::from_utf8(&names_lower)
            .map_err(|_| SnapshotError::CorruptData("names_lower arena is not valid UTF-8"))?;

        for (i, rec) in entries.iter().enumerate() {
            if rec.parent_idx != NO_PARENT {
                if rec.parent_idx as usize == i {
                    return Err(SnapshotError::CorruptData("entry parent cycle"));
                }
                let parent = &entries[rec.parent_idx as usize];
                if parent.source_id != rec.source_id {
                    return Err(SnapshotError::CorruptData("cross-source parent link"));
                }
                if !parent.is_dir() {
                    return Err(SnapshotError::CorruptData("parent entry is not a directory"));
                }
            }
            let n_end = (rec.name_off as usize)
                .checked_add(rec.name_len as usize)
                .ok_or(SnapshotError::CorruptData("name range overflow"))?;
            if n_end > names.len() {
                return Err(SnapshotError::CorruptData("name range out of bounds"));
            }
            let l_end = (rec.lower_off as usize)
                .checked_add(rec.lower_len as usize)
                .ok_or(SnapshotError::CorruptData("lower name range overflow"))?;
            if l_end > names_lower.len() {
                return Err(SnapshotError::CorruptData("lower name range out of bounds"));
            }
            if std::str::from_utf8(&names[rec.name_off as usize..n_end]).is_err() {
                return Err(SnapshotError::CorruptData("name slice splits UTF-8 codepoint"));
            }
            if std::str::from_utf8(&names_lower[rec.lower_off as usize..l_end]).is_err() {
                return Err(SnapshotError::CorruptData("lower name slice splits UTF-8 codepoint"));
            }
        }

        Ok(Self {
            sources,
            entries,
            names,
            names_lower,
        })
    }
}

#[cfg(windows)]
fn replace_file(tmp: &Path, dst: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    extern "system" {
        fn ReplaceFileW(
            lp_replaced_file_name: *const u16,
            lp_replacement_file_name: *const u16,
            lp_backup_file_name: *const u16,
            dw_replace_flags: u32,
            lp_exclude: *mut core::ffi::c_void,
            lp_reserved: *mut core::ffi::c_void,
        ) -> i32;
    }

    if !dst.exists() {
        return fs::rename(tmp, dst);
    }
    let dst_w: Vec<u16> = dst.as_os_str().encode_wide().chain(Some(0)).collect();
    let tmp_w: Vec<u16> = tmp.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: both pointers are valid NUL-terminated UTF-16 buffers for the duration of the call.
    let ok = unsafe {
        ReplaceFileW(
            dst_w.as_ptr(),
            tmp_w.as_ptr(),
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if ok != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(windows))]
fn replace_file(tmp: &Path, dst: &Path) -> io::Result<()> {
    fs::rename(tmp, dst)
}

fn write_str(w: &mut impl Write, s: &str) -> Result<(), SnapshotError> {
    let len = u32::try_from(s.len()).map_err(|_| SnapshotError::CorruptData("string too long"))?;
    w.write_all(&len.to_le_bytes())?;
    w.write_all(s.as_bytes())?;
    Ok(())
}

fn read_u16(r: &mut impl Read) -> Result<u16, SnapshotError> {
    let mut b = [0u8; 2];
    r.read_exact(&mut b)?;
    Ok(u16::from_le_bytes(b))
}

fn read_u32(r: &mut impl Read) -> Result<u32, SnapshotError> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn read_u64(r: &mut impl Read) -> Result<u64, SnapshotError> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(u64::from_le_bytes(b))
}

fn read_str(r: &mut impl Read, file_len: u64, pos: &mut u64) -> Result<String, SnapshotError> {
    let len_u64 = read_u32(r)? as u64;
    *pos += 4;
    if len_u64 > file_len.saturating_sub(*pos) {
        return Err(SnapshotError::CorruptData("string length exceeds file size"));
    }
    let mut buf = vec![0u8; len_u64 as usize];
    r.read_exact(&mut buf)?;
    *pos += len_u64;
    String::from_utf8(buf).map_err(|_| SnapshotError::CorruptData("invalid UTF-8 string"))
}
