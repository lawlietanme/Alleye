use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn find_windres() -> Option<PathBuf> {
    if let Ok(output) = Command::new("windres").arg("--version").output() {
        if output.status.success() {
            return Some(PathBuf::from("windres"));
        }
    }
    if let Ok(local) = env::var("LOCALAPPDATA") {
        let pkg_root = Path::new(&local).join("Microsoft").join("WinGet").join("Packages");
        if let Ok(entries) = std::fs::read_dir(pkg_root) {
            for ent in entries.flatten() {
                let name = ent.file_name();
                if name.to_string_lossy().starts_with("BrechtSanders.WinLibs") {
                    let candidate = ent.path().join("mingw64").join("bin").join("windres.exe");
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                }
            }
        }
    }
    None
}

fn main() {
    println!("cargo:rerun-if-changed=alleye.rc");
    println!("cargo:rerun-if-changed=../../assets/alleye.ico");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let Some(windres) = find_windres() else {
        panic!("windres.exe not found; install WinLibs or add mingw64\\bin to PATH");
    };

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR missing"));
    let obj_path = out_dir.join("alleye_res.o");

    let status = Command::new(&windres)
        .args(["alleye.rc", "-O", "coff", "-o"])
        .arg(&obj_path)
        .status()
        .expect("failed to execute windres");
    assert!(status.success(), "windres failed compiling alleye.rc");

    println!("cargo:rustc-link-arg={}", obj_path.display());
}
