use std::time::Instant;

use alleye_core::{FileIndex, IndexBuilder, SearchQuery, SourceKind, NO_PARENT};

fn main() {
    const TOTAL: usize = 1_000_000;
    let t0 = Instant::now();
    let mut b = IndexBuilder::with_capacity(TOTAL, 32);

    let c_id = b.add_source("PC C:", r"C:\", SourceKind::LocalNtfs);
    let d_id = b.add_source("PC D:", r"D:\", SourceKind::LocalNtfs);
    let z_id = b.add_source("NAS DesignShare", r"Z:\", SourceKind::NasSmb);
    let y_id = b.add_source("NAS EditorData", r"Y:\", SourceKind::NasSmb);
    let unc_id = b.add_source(
        "NAS CreativeTeam",
        r"\\192.168.1.10\CreativeTeam",
        SourceKind::NasSmb,
    );

    let sources = [c_id, d_id, z_id, y_id, unc_id];
    let roots = [
        b.add_entry(c_id, NO_PARENT, "Users", true, 0, 1_767_000_000),
        b.add_entry(d_id, NO_PARENT, "Projects", true, 0, 1_767_000_000),
        b.add_entry(z_id, NO_PARENT, "SanPham2026", true, 0, 1_767_000_000),
        b.add_entry(y_id, NO_PARENT, "VideoExport", true, 0, 1_767_000_000),
        b.add_entry(unc_id, NO_PARENT, "Logo", true, 0, 1_767_000_000),
    ];

    let templates = [
        ("Thiết kế banner Tết 2026", "psd"),
        ("Design_Catalog_Final", "ai"),
        ("Review_MayGiat_4K", "mp4"),
        ("Backup_Project_Old", "prproj"),
        ("BangGia_DaiLy", "xlsx"),
        ("Logo_ChinhThuc", "png"),
        ("Asset_Render_Shot", "blend"),
        ("Invoice_KhachHang", "pdf"),
        ("readme_notes", "txt"),
        ("installer_helper", "exe"),
    ];

    for i in 5..TOTAL {
        let s = i % sources.len();
        let (stem, ext) = templates[(i / sources.len()) % templates.len()];
        let name = format!("{stem}_{i:06}.{ext}");
        b.add_entry(
            sources[s],
            roots[s],
            &name,
            false,
            ((i % 5000) as u64) * 1024,
            1_760_000_000 + (i as i64 % 5_000_000),
        );
    }

    let index = b.build();
    let build_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let ram_mb = index.memory_bytes() as f64 / (1024.0 * 1024.0);
    println!(
        "Built {} entries in {:.1} ms | RAM footprint: {:.1} MB",
        index.len(),
        build_ms,
        ram_mb
    );

    let tmp_path = std::env::temp_dir().join("alleye_bench_1m.db");
    let t_save = Instant::now();
    index.save_atomic(&tmp_path).expect("save_atomic failed");
    let save_ms = t_save.elapsed().as_secs_f64() * 1000.0;
    let file_mb = std::fs::metadata(&tmp_path).unwrap().len() as f64 / (1024.0 * 1024.0);

    let t_load = Instant::now();
    let loaded = FileIndex::load(&tmp_path).expect("load failed");
    let load_ms = t_load.elapsed().as_secs_f64() * 1000.0;
    let _ = std::fs::remove_file(&tmp_path);
    println!(
        "Snapshot: {:.1} MB | save_atomic: {:.1} ms | load: {:.1} ms (entries: {})",
        file_mb,
        save_ms,
        load_ms,
        loaded.len()
    );

    let queries = [
        "banner",
        "z: ext:psd",
        "nas: tết !backup",
        "ext:mp4;prproj",
        "path:creativeteam logo",
    ];
    for raw in queries {
        let q = SearchQuery::parse(raw);
        let res = loaded.search(&q, 20);
        println!(
            "Query {:26} => {:7} matches | {:6} us ({:.2} ms) | sample: {}",
            format!("{raw:?}"),
            res.total_matches,
            res.elapsed_us,
            res.elapsed_us as f64 / 1000.0,
            res.hits
                .first()
                .map(|h| h.full_path.as_str())
                .unwrap_or("(none)")
        );
    }
}
