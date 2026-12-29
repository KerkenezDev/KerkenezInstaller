use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn find_windows_kit_rc() -> Option<PathBuf> {
    if Command::new("rc.exe").arg("/?").output().is_ok() {
        return Some(PathBuf::from("rc.exe"));
    }
    let kits_root = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let entries = std::fs::read_dir(kits_root).ok()?;
    let mut versions: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("x64").join("rc.exe"))
        .filter(|p| p.is_file())
        .collect();
    versions.sort();
    versions.pop()
}

fn main() {
    println!("cargo:rerun-if-changed=resources/KerkenezInstaller.rc");
    println!("cargo:rerun-if-changed=resources/KerkenezDev.ico");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR missing"));
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();

    if target_env == "msvc" {
        if let Some(rc_exe) = find_windows_kit_rc() {
            let out_res = out_dir.join("kerkenez_icon.res");
            let status = Command::new(&rc_exe)
                .args(["/nologo", "/fo"])
                .arg(&out_res)
                .arg("resources/KerkenezInstaller.rc")
                .status();
            if let Ok(s) = status {
                if s.success() {
                    println!(
                        "cargo:rustc-link-arg-bin=KerkenezInstaller={}",
                        out_res.display()
                    );
                    return;
                }
            }
        }
        println!("cargo:warning=rc.exe not found; skipping embedded icon resource.");
    } else if target_env == "gnu" {
        let out_obj = out_dir.join("kerkenez_icon.o");
        let status = Command::new("windres")
            .args([
                "--target=pe-x86-64",
                "-O",
                "coff",
                "-i",
                "resources/KerkenezInstaller.rc",
                "-o",
            ])
            .arg(&out_obj)
            .status();
        if let Ok(s) = status {
            if s.success() {
                println!(
                    "cargo:rustc-link-arg-bin=KerkenezInstaller={}",
                    out_obj.display()
                );
                return;
            }
        }
        println!("cargo:warning=windres not found; skipping embedded icon resource.");
    }
}
