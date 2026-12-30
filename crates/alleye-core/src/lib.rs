//! Alleye core: compact in-memory file index, SIMD search engine, and atomic snapshot persistence.

mod index;
mod search;
mod snapshot;

pub use index::{
    fnv1a_lower_ext, EntryRecord, FileIndex, IndexBuilder, SourceId, SourceInfo, SourceKind,
    FLAG_DELETED, FLAG_IS_DIR, NO_PARENT,
};
pub use search::{SearchHit, SearchQuery, SearchResult};
pub use snapshot::{SnapshotError, SNAPSHOT_MAGIC, SNAPSHOT_VERSION};
