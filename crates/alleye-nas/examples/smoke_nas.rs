use std::sync::atomic::AtomicBool;
use std::time::Instant;

use alleye_nas::{crawl_nas_share, discover_nas_drives, CrawlOptions};

fn main() {
    let shares = discover_nas_drives();
    println!("Discovered {} mapped NAS share(s):", shares.len());
    for s in &shares {
        println!(
            "  drive={:?} unc={} label={}",
            s.drive_letter, s.unc_path, s.display_label
        );
    }

    let Some(target) = shares
        .iter()
        .find(|s| s.drive_letter == Some('Z'))
        .or_else(|| shares.first())
    else {
        println!("No mapped NAS drives found.");
        return;
    };

    let cancel = AtomicBool::new(false);
    let opts = CrawlOptions {
        threads: 8,
        max_entries: Some(2000),
        max_depth: Some(3),
    };
    let t0 = Instant::now();
    match crawl_nas_share(target, opts, &cancel) {
        Ok(batch) => {
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            println!(
                "Bounded crawl of {} ({} threads): {} entries in {:.1} ms ({:.0} entries/s, truncated={})",
                target.unc_path,
                opts.threads,
                batch.entries.len(),
                ms,
                if ms > 0.0 {
                    batch.entries.len() as f64 / (ms / 1000.0)
                } else {
                    0.0
                },
                batch.truncated
            );
        }
        Err(e) => {
            println!("Crawl error on {}: {e}", target.unc_path);
        }
    }
}
