use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=windows/soundboard.rc");
    println!("cargo:rerun-if-changed=icons/icon.ico");
    println!("cargo:rerun-if-env-changed=FFMPEG_DIR");
    // Embeds the exe icon; does nothing when the target isn't Windows.
    embed_resource::compile("windows/soundboard.rc", embed_resource::NONE)
        .manifest_required()
        .unwrap();

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && let Some(ffmpeg) = std::env::var_os("FFMPEG_DIR")
    {
        copy_ffmpeg_dlls(&Path::new(&ffmpeg).join("bin"));
    }
}

/// Puts the shared FFmpeg DLLs next to the exe, so it runs from the target
/// dir and the NSIS installer bundles them (`resources` in Cargo.toml).
fn copy_ffmpeg_dlls(bin: &Path) {
    // OUT_DIR is <target>/<profile>/build/<pkg>-<hash>/out.
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let Some(profile_dir) = out.ancestors().nth(3) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(bin) else {
        println!("cargo:warning=FFMPEG_DIR has no bin/ with DLLs: {}", bin.display());
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dll")) {
            let dest = profile_dir.join(entry.file_name());
            let fresh = std::fs::metadata(&dest)
                .and_then(|d| Ok(d.len() == entry.metadata()?.len()))
                .unwrap_or(false);
            if !fresh && let Err(e) = std::fs::copy(&path, &dest) {
                println!("cargo:warning=copying {}: {e}", path.display());
            }
        }
    }
}
