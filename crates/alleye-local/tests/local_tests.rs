use std::sync::atomic::AtomicBool;

use alleye_core::{FileIndex, SearchQuery, SourceKind};
use alleye_local::{discover_local_drives, scan_folder_parallel};

#[test]
fn discovers_fixed_local_drives() {
    let drives = discover_local_drives();
    assert!(!drives.is_empty(), "expected at least one fixed local drive");
    assert!(
        drives.iter().any(|d| d.letter == 'C'),
        "expected C: drive in {drives:?}"
    );
}

#[test]
fn parallel_fallback_indexes_workspace() {
    let cancel = AtomicBool::new(false);
    let root = env!("CARGO_MANIFEST_DIR");
    let batch = scan_folder_parallel(root, &cancel, Some(500)).expect("scan workspace failed");
    assert!(!batch.entries.is_empty());

    let mut idx = FileIndex::new();
    let src = idx.add_source("TestLocal", &batch.root_path, SourceKind::LocalFolder);
    idx.replace_source_entries(src, &batch.entries, &batch.names, &batch.names_lower, 1);

    let r = idx.search(&SearchQuery::parse("Cargo.toml"), 10);
    assert!(r.total_matches >= 1, "expected Cargo.toml in {root}");
    assert!(r.hits[0].full_path.ends_with(r"\Cargo.toml"));
}
