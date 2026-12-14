// Embed the same multi-resolution artwork used by the window in Explorer.
use std::{env, path::PathBuf, process::Command};
fn main() {
    println!("cargo:rerun-if-changed=nova.ico");
    println!("cargo:rerun-if-changed=nova.rc");
    // Only the largest frame is needed by egui. Keep all nine in Explorer.
    let mut out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let ico = std::fs::read("nova.ico").expect("Nova icon");
    let size = u32::from_le_bytes(ico[14..18].try_into().unwrap()) as usize;
    let offset = u32::from_le_bytes(ico[18..22].try_into().unwrap()) as usize;
    let png = &ico[offset..offset + size];
    assert!(
        png.starts_with(b"\x89PNG\r\n\x1a\n"),
        "First icon must be PNG"
    );
    std::fs::write(out.join("window.png"), png).unwrap();
    if env::var_os("CARGO_CFG_WINDOWS").is_none()
        || env::var_os("CARGO_FEATURE_BROWSER_HOST").is_some()
    {
        return;
    }
    let status = if env::var("CARGO_CFG_TARGET_ENV").unwrap() == "msvc" {
        out.push("nova.res");
        Command::new("rc.exe")
            .arg("/nologo")
            .arg("/fo")
            .arg(&out)
            .arg("nova.rc")
            .status()
    } else {
        out.push("nova.o");
        let tool = env::var("WINDRES").unwrap_or_else(|_| {
            if cfg!(windows) {
                "windres".into()
            } else {
                "x86_64-w64-mingw32-windres".into()
            }
        });
        Command::new(tool)
            .args(["nova.rc", "-O", "coff", "-o"])
            .arg(&out)
            .status()
    };
    assert!(status
        .expect("Windows resource compiler required")
        .success());
    println!("cargo:rustc-link-arg={}", out.display());
}
