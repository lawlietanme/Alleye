use std::mem::size_of;

use unicode_normalization::UnicodeNormalization;

pub type SourceId = u16;

pub const FLAG_IS_DIR: u16 = 1 << 0;
pub const FLAG_DELETED: u16 = 1 << 1;
pub const NO_PARENT: u32 = u32::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SourceKind {
    LocalNtfs = 0,
    NasSmb = 1,
    LocalFolder = 2,
}

impl SourceKind {
    pub(crate) fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::LocalNtfs),
            1 => Some(Self::NasSmb),
            2 => Some(Self::LocalFolder),
            _ => None,
        }
    }

    pub fn is_nas(self) -> bool {
        matches!(self, Self::NasSmb)
    }

    pub fn is_pc(self) -> bool {
        matches!(self, Self::LocalNtfs | Self::LocalFolder)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceInfo {
    pub id: SourceId,
    pub label: String,
    pub root_path: String,
    pub kind: SourceKind,
    pub online: bool,
    pub last_sync_unix: u64,
    pub alias_drive: Option<u8>,
}

/// Fixed 40-byte entry record with zero padding on 64-bit targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct EntryRecord {
    pub source_id: SourceId,
    pub flags: u16,
    pub parent_idx: u32,
    pub name_off: u32,
    pub lower_off: u32,
    pub ext_hash: u32,
    pub name_len: u16,
    pub lower_len: u16,
    pub size: u64,
    pub mtime_unix: i64,
}

impl EntryRecord {
    #[inline]
    pub fn is_dir(&self) -> bool {
        (self.flags & FLAG_IS_DIR) != 0
    }

    #[inline]
    pub fn is_deleted(&self) -> bool {
        (self.flags & FLAG_DELETED) != 0
    }
}

/// FNV-1a 32-bit hash of the lowercase extension (without leading dot).
/// Returns 0 for directories or filenames without an extension.
#[inline]
pub fn fnv1a_lower_ext(lower_name: &str, is_dir: bool) -> u32 {
    if is_dir {
        return 0;
    }
    let Some(dot) = lower_name.rfind('.') else {
        return 0;
    };
    let ext = &lower_name[dot + 1..];
    if ext.is_empty() || dot == 0 {
        return 0;
    }
    fnv1a_bytes(ext.as_bytes())
}

#[inline]
pub(crate) fn fnv1a_bytes(bytes: &[u8]) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for &b in bytes {
        hash ^= b as u32;
        hash = hash.wrapping_mul(0x0100_0193);
    }
    if hash == 0 {
        1
    } else {
        hash
    }
}

/// Normalizes a string to NFC + lowercase so decomposed Vietnamese (NFD) and precomposed
/// Vietnamese (NFC) match consistently while preserving original filenames in `names`.
#[inline]
pub(crate) fn normalize_search_key(s: &str) -> String {
    s.nfc().collect::<String>().to_lowercase().nfc().collect()
}

#[inline]
pub(crate) fn normalize_root(root_path: &str) -> String {
    let trimmed = root_path.trim_end_matches(['\\', '/']);
    // Preserve drive root backslash ("C:" -> "C:\"), keep UNC share root without trailing backslash.
    if trimmed.len() == 2 && trimmed.as_bytes()[1] == b':' {
        format!("{trimmed}\\")
    } else {
        trimmed.to_string()
    }
}

/// Compact flat arena holding all PC and NAS entries in RAM.
#[derive(Debug, Default, Clone)]
pub struct FileIndex {
    pub(crate) sources: Vec<SourceInfo>,
    pub(crate) entries: Vec<EntryRecord>,
    pub(crate) names: Vec<u8>,
    pub(crate) names_lower: Vec<u8>,
}

impl FileIndex {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capacity(entries: usize, avg_name_bytes: usize) -> Self {
        Self {
            sources: Vec::new(),
            entries: Vec::with_capacity(entries),
            names: Vec::with_capacity(entries.saturating_mul(avg_name_bytes)),
            names_lower: Vec::with_capacity(entries.saturating_mul(avg_name_bytes)),
        }
    }

    pub fn sources(&self) -> &[SourceInfo] {
        &self.sources
    }

    pub fn source(&self, id: SourceId) -> Option<&SourceInfo> {
        self.sources.get(id as usize)
    }

    pub fn set_source_online(&mut self, id: SourceId, online: bool) {
        if let Some(src) = self.sources.get_mut(id as usize) {
            src.online = online;
        }
    }

    pub fn set_source_last_sync(&mut self, id: SourceId, last_sync_unix: u64) {
        if let Some(src) = self.sources.get_mut(id as usize) {
            src.last_sync_unix = last_sync_unix;
        }
    }

    pub fn set_source_alias(&mut self, id: SourceId, alias_drive: Option<u8>) {
        if let Some(src) = self.sources.get_mut(id as usize) {
            src.alias_drive = alias_drive.map(|b| b.to_ascii_uppercase());
        }
    }

    pub fn entries(&self) -> &[EntryRecord] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn add_source(
        &mut self,
        label: impl Into<String>,
        root_path: impl AsRef<str>,
        kind: SourceKind,
    ) -> SourceId {
        assert!(self.sources.len() < u16::MAX as usize, "too many sources");
        let id = self.sources.len() as SourceId;
        self.sources.push(SourceInfo {
            id,
            label: label.into(),
            root_path: normalize_root(root_path.as_ref()),
            kind,
            online: true,
            last_sync_unix: 0,
            alias_drive: None,
        });
        id
    }

    /// Adds an entry and returns its index. Panics if `source_id` is invalid or arena exceeds `u32::MAX`.
    pub fn add_entry(
        &mut self,
        source_id: SourceId,
        parent_idx: u32,
        name: &str,
        is_dir: bool,
        size: u64,
        mtime_unix: i64,
    ) -> u32 {
        assert!((source_id as usize) < self.sources.len(), "invalid source_id");
        let idx = u32::try_from(self.entries.len()).expect("entry count exceeds u32::MAX");
        let name_off = u32::try_from(self.names.len()).expect("names arena exceeds 4 GiB");
        let name_len = u16::try_from(name.len()).expect("filename exceeds u16::MAX bytes");
        self.names.extend_from_slice(name.as_bytes());

        let lower = normalize_search_key(name);
        let lower_off =
            u32::try_from(self.names_lower.len()).expect("names_lower arena exceeds 4 GiB");
        let lower_len =
            u16::try_from(lower.len()).expect("lowercased filename exceeds u16::MAX bytes");
        self.names_lower.extend_from_slice(lower.as_bytes());

        let ext_hash = fnv1a_lower_ext(&lower, is_dir);
        let flags = if is_dir { FLAG_IS_DIR } else { 0 };

        self.entries.push(EntryRecord {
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
        idx
    }

    /// Replaces all entries belonging to `source_id` with newly crawled entries while keeping
    /// all other sources intact. `new_entries` parent indices must be relative to `new_entries`
    /// (or `NO_PARENT`).
    pub fn replace_source_entries(
        &mut self,
        source_id: SourceId,
        new_entries: &[EntryRecord],
        new_names: &[u8],
        new_names_lower: &[u8],
        last_sync_unix: u64,
    ) {
        assert!((source_id as usize) < self.sources.len(), "invalid source_id");

        let mut old_to_new = vec![NO_PARENT; self.entries.len()];
        let mut rebuilt_entries =
            Vec::with_capacity(self.entries.len().saturating_add(new_entries.len()));
        let mut rebuilt_names = Vec::with_capacity(self.names.len().saturating_add(new_names.len()));
        let mut rebuilt_lower =
            Vec::with_capacity(self.names_lower.len().saturating_add(new_names_lower.len()));

        // Pass 1: copy live entries from other sources and record old_idx -> new_idx mapping.
        for (old_idx, rec) in self.entries.iter().enumerate() {
            if rec.source_id == source_id || rec.is_deleted() {
                continue;
            }
            let new_idx = rebuilt_entries.len() as u32;
            old_to_new[old_idx] = new_idx;
            let n_start = rec.name_off as usize;
            let n_end = n_start + rec.name_len as usize;
            let l_start = rec.lower_off as usize;
            let l_end = l_start + rec.lower_len as usize;

            let name_off = rebuilt_names.len() as u32;
            rebuilt_names.extend_from_slice(&self.names[n_start..n_end]);
            let lower_off = rebuilt_lower.len() as u32;
            rebuilt_lower.extend_from_slice(&self.names_lower[l_start..l_end]);

            rebuilt_entries.push(EntryRecord {
                name_off,
                lower_off,
                ..*rec
            });
        }

        // Pass 2: remap parent_idx so parallel crawlers can emit children before parents.
        for rec in &mut rebuilt_entries {
            if rec.parent_idx != NO_PARENT {
                rec.parent_idx = old_to_new[rec.parent_idx as usize];
            }
        }

        let base_idx = rebuilt_entries.len() as u32;
        let base_name_off = u32::try_from(rebuilt_names.len()).expect("names arena exceeds 4 GiB");
        let base_lower_off =
            u32::try_from(rebuilt_lower.len()).expect("names_lower arena exceeds 4 GiB");

        rebuilt_names.extend_from_slice(new_names);
        rebuilt_lower.extend_from_slice(new_names_lower);

        for rec in new_entries {
            let parent_idx = if rec.parent_idx == NO_PARENT {
                NO_PARENT
            } else {
                base_idx
                    .checked_add(rec.parent_idx)
                    .expect("entry index overflow")
            };
            rebuilt_entries.push(EntryRecord {
                source_id,
                parent_idx,
                name_off: base_name_off
                    .checked_add(rec.name_off)
                    .expect("names offset overflow"),
                lower_off: base_lower_off
                    .checked_add(rec.lower_off)
                    .expect("names_lower offset overflow"),
                ..*rec
            });
        }

        self.entries = rebuilt_entries;
        self.names = rebuilt_names;
        self.names_lower = rebuilt_lower;
        self.sources[source_id as usize].online = true;
        self.sources[source_id as usize].last_sync_unix = last_sync_unix;
    }

    fn find_child(&self, source_id: SourceId, parent_idx: u32, name_lower: &str) -> Option<u32> {
        let target = name_lower.as_bytes();
        for (i, rec) in self.entries.iter().enumerate() {
            if rec.source_id == source_id
                && rec.parent_idx == parent_idx
                && !rec.is_deleted()
                && self.name_lower_bytes(rec) == target
            {
                return Some(i as u32);
            }
        }
        None
    }

    /// Inserts or updates a single entry by relative path (creating missing ancestor directories).
    /// Used for real-time O(1)-style live patching from `ReadDirectoryChangesW`.
    pub fn upsert_by_rel_path(
        &mut self,
        source_id: SourceId,
        rel_path: &str,
        is_dir: bool,
        size: u64,
        mtime_unix: i64,
    ) -> Option<u32> {
        if (source_id as usize) >= self.sources.len() {
            return None;
        }
        let parts: Vec<&str> = rel_path
            .split(['\\', '/'])
            .filter(|s| !s.is_empty() && *s != ".")
            .collect();
        if parts.is_empty() {
            return None;
        }

        let mut parent = NO_PARENT;
        for dir_name in &parts[..parts.len() - 1] {
            let key = normalize_search_key(dir_name);
            parent = match self.find_child(source_id, parent, &key) {
                Some(idx) => {
                    self.entries[idx as usize].flags |= FLAG_IS_DIR;
                    idx
                }
                None => self.add_entry(source_id, parent, dir_name, true, 0, mtime_unix),
            };
        }

        let leaf_name = parts[parts.len() - 1];
        let leaf_key = normalize_search_key(leaf_name);
        if let Some(existing) = self.find_child(source_id, parent, &leaf_key) {
            let rec = &mut self.entries[existing as usize];
            rec.flags = if is_dir { FLAG_IS_DIR } else { 0 };
            rec.size = size;
            rec.mtime_unix = mtime_unix;
            rec.ext_hash = fnv1a_lower_ext(&leaf_key, is_dir);
            Some(existing)
        } else {
            Some(self.add_entry(source_id, parent, leaf_name, is_dir, size, mtime_unix))
        }
    }

    /// Marks an entry (and all of its descendants if it is a directory) as deleted via tombstone.
    /// Returns the number of entries newly marked deleted.
    pub fn remove_by_rel_path(&mut self, source_id: SourceId, rel_path: &str) -> usize {
        if (source_id as usize) >= self.sources.len() {
            return 0;
        }
        let parts: Vec<&str> = rel_path
            .split(['\\', '/'])
            .filter(|s| !s.is_empty() && *s != ".")
            .collect();
        if parts.is_empty() {
            return 0;
        }

        let mut cur = NO_PARENT;
        for part in &parts {
            let key = normalize_search_key(part);
            let Some(next) = self.find_child(source_id, cur, &key) else {
                return 0;
            };
            cur = next;
        }

        let root_idx = cur;
        let is_dir = self.entries[root_idx as usize].is_dir();
        self.entries[root_idx as usize].flags |= FLAG_DELETED;
        let mut removed = 1usize;

        if is_dir {
            let n = self.entries.len();
            for i in 0..n {
                let rec = &self.entries[i];
                if rec.source_id != source_id || rec.is_deleted() {
                    continue;
                }
                let mut p = rec.parent_idx;
                let mut steps = 0usize;
                while p != NO_PARENT && steps < 4096 {
                    if p == root_idx {
                        self.entries[i].flags |= FLAG_DELETED;
                        removed += 1;
                        break;
                    }
                    let Some(pr) = self.entries.get(p as usize) else {
                        break;
                    };
                    if pr.source_id != source_id || pr.parent_idx == p {
                        break;
                    }
                    p = pr.parent_idx;
                    steps += 1;
                }
            }
        }
        removed
    }

    #[inline]
    pub fn name_of(&self, idx: u32) -> &str {
        let rec = &self.entries[idx as usize];
        let start = rec.name_off as usize;
        let end = start + rec.name_len as usize;
        // Safety invariant: add_entry and snapshot::load validate UTF-8 for all ranges.
        std::str::from_utf8(&self.names[start..end]).expect("invalid UTF-8 in names arena")
    }

    #[inline]
    pub fn name_lower_bytes(&self, rec: &EntryRecord) -> &[u8] {
        let start = rec.lower_off as usize;
        let end = start + rec.lower_len as usize;
        &self.names_lower[start..end]
    }

    #[inline]
    pub fn name_lower_of(&self, idx: u32) -> &str {
        let rec = &self.entries[idx as usize];
        std::str::from_utf8(self.name_lower_bytes(rec)).expect("invalid UTF-8 in names_lower arena")
    }

    /// Reconstructs the full Windows path for `idx`, handling both drive roots (`Z:\`)
    /// and UNC share roots (`\\192.168.1.10\DesignShare`) without double backslashes.
    pub fn full_path(&self, idx: u32) -> String {
        let Some(first) = self.entries.get(idx as usize) else {
            return String::new();
        };
        let Some(src) = self.sources.get(first.source_id as usize) else {
            return String::new();
        };

        let mut parts: Vec<&str> = Vec::with_capacity(8);
        let mut cur = idx;
        let max_depth = self.entries.len().min(4096);
        for _ in 0..max_depth {
            let rec = &self.entries[cur as usize];
            let start = rec.name_off as usize;
            let end = start + rec.name_len as usize;
            let name =
                std::str::from_utf8(&self.names[start..end]).expect("invalid UTF-8 in names arena");
            parts.push(name);
            if rec.parent_idx == NO_PARENT || rec.parent_idx == cur {
                break;
            }
            let Some(parent) = self.entries.get(rec.parent_idx as usize) else {
                break;
            };
            if parent.source_id != rec.source_id {
                break;
            }
            cur = rec.parent_idx;
        }

        let root = &src.root_path;
        let extra_len: usize = parts.iter().map(|p| p.len() + 1).sum();
        let mut out = String::with_capacity(root.len() + extra_len);
        out.push_str(root);
        let needs_sep = !root.ends_with('\\');
        for (i, part) in parts.iter().rev().enumerate() {
            if i == 0 {
                if needs_sep {
                    out.push('\\');
                }
            } else {
                out.push('\\');
            }
            out.push_str(part);
        }
        out
    }

    pub fn memory_bytes(&self) -> usize {
        self.entries.len() * size_of::<EntryRecord>()
            + self.names.len()
            + self.names_lower.len()
            + self
                .sources
                .iter()
                .map(|s| size_of::<SourceInfo>() + s.label.len() + s.root_path.len())
                .sum::<usize>()
    }
}

/// Thin ergonomic builder alias wrapping `FileIndex`.
#[derive(Debug, Default)]
pub struct IndexBuilder {
    index: FileIndex,
}

impl IndexBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capacity(entries: usize, avg_name_bytes: usize) -> Self {
        Self {
            index: FileIndex::with_capacity(entries, avg_name_bytes),
        }
    }

    pub fn add_source(
        &mut self,
        label: impl Into<String>,
        root_path: impl AsRef<str>,
        kind: SourceKind,
    ) -> SourceId {
        self.index.add_source(label, root_path, kind)
    }

    pub fn add_entry(
        &mut self,
        source_id: SourceId,
        parent_idx: u32,
        name: &str,
        is_dir: bool,
        size: u64,
        mtime_unix: i64,
    ) -> u32 {
        self.index
            .add_entry(source_id, parent_idx, name, is_dir, size, mtime_unix)
    }

    pub fn set_source_alias(&mut self, id: SourceId, alias_drive: Option<u8>) {
        self.index.set_source_alias(id, alias_drive);
    }

    pub fn build(self) -> FileIndex {
        self.index
    }

    /// Consumes the builder and returns raw arena parts suitable for `FileIndex::replace_source_entries`.
    pub fn into_parts(self) -> (Vec<EntryRecord>, Vec<u8>, Vec<u8>) {
        (self.index.entries, self.index.names, self.index.names_lower)
    }

    /// Clones raw arena parts for progressive UI streaming without consuming the builder.
    pub fn clone_parts(&self) -> (Vec<EntryRecord>, Vec<u8>, Vec<u8>) {
        (
            self.index.entries.clone(),
            self.index.names.clone(),
            self.index.names_lower.clone(),
        )
    }
}
