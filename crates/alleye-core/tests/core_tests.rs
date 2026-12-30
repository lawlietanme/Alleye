use std::mem::size_of;

use alleye_core::{
    EntryRecord, FileIndex, IndexBuilder, SearchQuery, SnapshotError, SourceKind, NO_PARENT,
};

#[test]
fn entry_record_is_40_bytes_packed() {
    assert_eq!(size_of::<EntryRecord>(), 40);
}

#[test]
fn full_path_handles_drive_and_unc_roots_including_space() {
    let mut b = IndexBuilder::new();
    let z = b.add_source("Z", r"Z:\", SourceKind::NasSmb);
    let unc = b.add_source("TeamFolder", r"\\192.168.1.10\Team_ Folder\", SourceKind::NasSmb);

    let d1 = b.add_entry(z, NO_PARENT, "Assets", true, 0, 100);
    let f1 = b.add_entry(z, d1, "Logo.psd", false, 2048, 200);

    let d2 = b.add_entry(unc, NO_PARENT, "2026", true, 0, 100);
    let f2 = b.add_entry(unc, d2, "Thiết kế Tết.ai", false, 4096, 300);

    let idx = b.build();
    assert_eq!(idx.full_path(d1), r"Z:\Assets");
    assert_eq!(idx.full_path(f1), r"Z:\Assets\Logo.psd");
    assert_eq!(idx.full_path(d2), r"\\192.168.1.10\Team_ Folder\2026");
    assert_eq!(
        idx.full_path(f2),
        r"\\192.168.1.10\Team_ Folder\2026\Thiết kế Tết.ai"
    );
}

#[test]
fn search_supports_vietnamese_unicode_and_filters() {
    let mut b = IndexBuilder::new();
    let c = b.add_source("PC C", r"C:\", SourceKind::LocalNtfs);
    let z = b.add_source("NAS Z", r"Z:\", SourceKind::NasSmb);
    let unc = b.add_source("Creative", r"\\192.168.1.10\CreativeTeam", SourceKind::NasSmb);

    let cd = b.add_entry(c, NO_PARENT, "Work", true, 0, 1);
    b.add_entry(c, cd, "Banner_Local.psd", false, 10, 1);
    let zd = b.add_entry(z, NO_PARENT, "Campaign", true, 0, 1);
    b.add_entry(z, zd, "Thiết kế banner Tết 2026.psd", false, 20, 1);
    b.add_entry(z, zd, "Thiết kế banner backup.psd", false, 30, 1);
    b.add_entry(z, zd, "Video_Review.mp4", false, 40, 1);
    let ud = b.add_entry(unc, NO_PARENT, "Brand", true, 0, 1);
    b.add_entry(unc, ud, "Logo_ChinhThuc.png", false, 50, 1);

    let idx = b.build();

    let r = idx.search(&SearchQuery::parse("nas: \"banner tết\" !backup ext:psd"), 10);
    assert_eq!(r.total_matches, 1);
    assert_eq!(r.hits[0].name, "Thiết kế banner Tết 2026.psd");

    let r = idx.search(&SearchQuery::parse("z: ext:mp4;psd !backup"), 10);
    assert_eq!(r.total_matches, 2);

    let r = idx.search(&SearchQuery::parse("pc: banner"), 10);
    assert_eq!(r.total_matches, 1);
    assert_eq!(r.hits[0].full_path, r"C:\Work\Banner_Local.psd");

    let r = idx.search(&SearchQuery::parse("folder:"), 10);
    assert_eq!(r.total_matches, 3);

    let r = idx.search(&SearchQuery::parse("path:creativeteam logo"), 10);
    assert_eq!(r.total_matches, 1);
    assert_eq!(
        r.hits[0].full_path,
        r"\\192.168.1.10\CreativeTeam\Brand\Logo_ChinhThuc.png"
    );

    // Case-insensitive Vietnamese check with uppercase query
    let r = idx.search(&SearchQuery::parse("THIẾT"), 10);
    assert_eq!(r.total_matches, 2);
}

#[test]
fn replace_source_entries_preserves_other_sources() {
    let mut b = IndexBuilder::new();
    let c = b.add_source("PC C", r"C:\", SourceKind::LocalNtfs);
    let z = b.add_source("NAS Z", r"Z:\", SourceKind::NasSmb);

    let cd = b.add_entry(c, NO_PARENT, "Docs", true, 0, 1);
    b.add_entry(c, cd, "notes.txt", false, 100, 1);
    let zd = b.add_entry(z, NO_PARENT, "OldDir", true, 0, 1);
    b.add_entry(z, zd, "old.psd", false, 200, 1);

    let mut idx = b.build();

    let mut sub = IndexBuilder::new();
    let tmp_z = sub.add_source("NAS Z", r"Z:\", SourceKind::NasSmb);
    let nd = sub.add_entry(tmp_z, NO_PARENT, "NewDir", true, 0, 2);
    sub.add_entry(tmp_z, nd, "new_file.ai", false, 300, 2);
    let sub_idx = sub.build();

    let mut tmp_name = Vec::new();
    let mut tmp_lower = Vec::new();
    let mut recs = Vec::new();
    for r in sub_idx.entries() {
        let mut rec = *r;
        let n_off = tmp_name.len() as u32;
        let n_bytes = &sub_idx.name_of(recs.len() as u32);
        tmp_name.extend_from_slice(n_bytes.as_bytes());
        let l_off = tmp_lower.len() as u32;
        let l_bytes = sub_idx.name_lower_of(recs.len() as u32);
        tmp_lower.extend_from_slice(l_bytes.as_bytes());
        rec.name_off = n_off;
        rec.lower_off = l_off;
        recs.push(rec);
    }

    idx.replace_source_entries(z, &recs, &tmp_name, &tmp_lower, 1_767_000_999);
    assert_eq!(idx.len(), 4);
    assert_eq!(idx.source(z).unwrap().last_sync_unix, 1_767_000_999);
    assert_eq!(idx.search(&SearchQuery::parse("old.psd"), 10).total_matches, 0);
    assert_eq!(
        idx.search(&SearchQuery::parse("new_file.ai"), 10).hits[0].full_path,
        r"Z:\NewDir\new_file.ai"
    );
    assert_eq!(
        idx.search(&SearchQuery::parse("notes.txt"), 10).hits[0].full_path,
        r"C:\Docs\notes.txt"
    );
}

#[test]
fn snapshot_round_trip_and_corruption_checks() {
    let mut b = IndexBuilder::new();
    let z = b.add_source("NAS Z", r"Z:\", SourceKind::NasSmb);
    let d = b.add_entry(z, NO_PARENT, "Thiết kế", true, 0, 10);
    b.add_entry(z, d, "Banner Tết 2026.psd", false, 999_999, 20);
    let idx = b.build();

    let path = std::env::temp_dir().join("alleye_core_roundtrip_test.db");
    idx.save_atomic(&path).expect("save_atomic failed");
    let loaded = FileIndex::load(&path).expect("load failed");
    assert_eq!(loaded.len(), 2);
    assert_eq!(
        loaded.search(&SearchQuery::parse("tết"), 10).hits[0].full_path,
        r"Z:\Thiết kế\Banner Tết 2026.psd"
    );

    // Overwrite test (second save_atomic replaces existing file on Windows)
    idx.save_atomic(&path).expect("second save_atomic failed");

    // Bad magic check
    std::fs::write(&path, b"BADMAGIC\x01\x00\x00\x00").unwrap();
    assert!(matches!(FileIndex::load(&path), Err(SnapshotError::InvalidMagic)));

    // Truncated / absurd entry_count check (must reject without OOM)
    let mut bad = Vec::new();
    bad.extend_from_slice(b"ALLEYE01");
    bad.extend_from_slice(&2u32.to_le_bytes()); // version 2
    bad.extend_from_slice(&0u32.to_le_bytes()); // source_count
    bad.extend_from_slice(&u32::MAX.to_le_bytes()); // bogus entry_count
    std::fs::write(&path, &bad).unwrap();
    assert!(matches!(
        FileIndex::load(&path),
        Err(SnapshotError::CorruptData(_))
    ));

    let _ = std::fs::remove_file(&path);
}

#[test]
fn nfc_nfd_vietnamese_and_alias_drive_matching() {
    let mut b = IndexBuilder::new();
    let z_unc = b.add_source("DesignShare", r"\\192.168.1.10\DesignShare", SourceKind::NasSmb);
    b.set_source_alias(z_unc, Some(b'Z'));

    // NFD decomposed "Thiết" (e + U+0302 + U+0301)
    let nfd_name = "Thie\u{0302}\u{0301}t ke\u{0302}\u{0301} 2026.psd";
    b.add_entry(z_unc, NO_PARENT, nfd_name, false, 1234, 5678);

    let idx = b.build();

    // NFC query "z: thiết" should match NFD entry on UNC source aliased to Z:
    let r = idx.search(&SearchQuery::parse("z: thiết"), 10);
    assert_eq!(r.total_matches, 1);
    assert_eq!(r.hits[0].source_id, z_unc);

    // Round-trip alias_drive through snapshot v2
    let path = std::env::temp_dir().join("alleye_core_v2_alias_test.db");
    idx.save_atomic(&path).expect("save_atomic v2 failed");
    let loaded = FileIndex::load(&path).expect("load v2 failed");
    let _ = std::fs::remove_file(&path);
    assert_eq!(loaded.source(z_unc).unwrap().alias_drive, Some(b'Z'));
    assert_eq!(loaded.search(&SearchQuery::parse("z: thiết"), 10).total_matches, 1);
}

#[test]
fn live_upsert_and_tombstone_remove_work_recursively() {
    let mut idx = FileIndex::new();
    let z = idx.add_source("NAS Z", r"\\192.168.1.10\DesignShare", SourceKind::NasSmb);

    // Nested upsert creates missing ancestor directories
    let added = idx
        .upsert_by_rel_path(z, r"THIẾT KẾ\2026\Banner Tết.psd", false, 1024, 100)
        .unwrap();
    assert_eq!(
        idx.full_path(added),
        r"\\192.168.1.10\DesignShare\THIẾT KẾ\2026\Banner Tết.psd"
    );

    // Updating the same file with NFD spelling updates metadata in place
    let updated = idx
        .upsert_by_rel_path(z, "THIẾT KẾ/2026/Banner Te\u{0302}\u{0301}t.psd", false, 2048, 200)
        .unwrap();
    assert_eq!(updated, added);
    assert_eq!(idx.entries()[added as usize].size, 2048);
    assert_eq!(idx.entries()[added as usize].mtime_unix, 200);
    assert_eq!(idx.search(&SearchQuery::parse("banner tết"), 10).total_matches, 1);

    // Add sibling file and remove the whole folder subtree
    idx.upsert_by_rel_path(z, r"THIẾT KẾ\2026\Poster.ai", false, 512, 150);
    let removed = idx.remove_by_rel_path(z, r"THIẾT KẾ\2026");
    assert_eq!(removed, 3); // folder 2026 + Banner Tết.psd + Poster.ai
    assert_eq!(idx.search(&SearchQuery::parse("banner"), 10).total_matches, 0);
    assert_eq!(idx.search(&SearchQuery::parse("poster"), 10).total_matches, 0);
    assert_eq!(idx.search(&SearchQuery::parse("thiết kế"), 10).total_matches, 1);
}
