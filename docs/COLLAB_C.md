# Alleye — Collaboration Contract (A & C)

## 1. Goal
**Alleye** is a native Windows file search engine (Rust, pure Win32 GDI, 0% GPU) matching Voidtools **Everything** speed on local PC drives while adding first-class high-speed indexing, offline caching, real-time live sync, and incremental refresh for **SMB / Synology NAS** shares.

Example mapped drives & UNC shares:
- `Z:\` → `\\192.168.1.10\DesignShare`
- `Y:\` → `\\192.168.1.10\EditorData`
- Shares with spaces such as `\\192.168.1.10\Team_ Folder` must never be trimmed.

## 2. Core Data Contract (`crates/alleye-core`)
Both `alleye-local` (NTFS MFT/USN) and `alleye-nas` (SMB crawler/watcher) ingest into `alleye_core::FileIndex` (or `IndexBuilder`):

- `SourceKind`: `LocalNtfs`, `NasSmb`, `LocalFolder`
- `SourceInfo`: `{ id: u16, label: String, root_path: String, kind: SourceKind, online: bool, last_sync_unix: u64, alias_drive: Option<u8> }`
- `EntryRecord` (40 bytes packed, flat arena, parent-ID tree, zero per-entry heap allocations):
  - `source_id: u16`, `flags: u16` (`FLAG_IS_DIR = 1`, `FLAG_DELETED = 2`), `parent_idx: u32`, `name_off: u32`, `lower_off: u32`, `ext_hash: u32`, `name_len: u16`, `lower_len: u16`, `size: u64`, `mtime_unix: i64`
- Primary methods:
  - `IndexBuilder::add_source`, `IndexBuilder::add_entry`, `IndexBuilder::into_parts`, `IndexBuilder::clone_parts`
  - `FileIndex::replace_source_entries(source_id, new_entries, new_names, new_names_lower, last_sync_unix)`
  - `FileIndex::upsert_by_rel_path(source_id, rel_path, is_dir, size, mtime_unix)`
  - `FileIndex::remove_by_rel_path(source_id, rel_path)`
  - `FileIndex::full_path(idx) -> String`
  - `FileIndex::search(&SearchQuery, limit) -> SearchResult`
  - `FileIndex::save_atomic(path)` / `FileIndex::load(path)` — binary format `ALLEYE01` v2 using Win32 `ReplaceFileW`.
