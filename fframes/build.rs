use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();

    if (target_os == "macos" || target_os == "ios")
        && std::env::var_os("CARGO_FEATURE_VIDEOTOOLBOX").is_none()
        && std::env::var_os("CARGO_FEATURE_PREVIEW_VIDEOTOOLBOX").is_none()
    {
        println!(
            "cargo:warning=\x1B[1m⚠️  WARNING: Apple target arch without videotoolbox enabled ⚠️\x1B[0m"
        );
        println!(
            "cargo:warning=To leverage hardware acceleration of encoding/decoding it is strongly recommended to enable the \"videotoolbox\" feature. To enable videotoolbox, add \"videotoolbox\" to the `fframes` dependency features list in your Cargo.toml"
        );
    }

    source_fingerprint();
}

/// `FFRAMES_SOURCE_FINGERPRINT`: a hash of the sources that turn a frame into pixels and
/// encoded video, part of the keys of the render cache (`segment_cache`). Besides this crate
/// it covers the crates of the workspace next to it, when they are there (a git or path
/// dependency on a checkout): the Skia renderer, the media crate and the svgr macro.
fn source_fingerprint() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let mut watched = vec![
        manifest.join("src"),
        manifest.join("Cargo.toml"),
        manifest.join("build.rs"),
    ];
    if let Some(workspace) = manifest.parent() {
        for krate in [
            "fframes-skia-renderer",
            "fframes-media",
            "svgr-macro",
            "media-dir-macro",
        ] {
            let krate = workspace.join(krate);
            if krate.is_dir() {
                watched.push(krate.join("src"));
                watched.push(krate.join("Cargo.toml"));
            }
        }
    }

    let mut files = Vec::new();
    for path in &watched {
        println!("cargo:rerun-if-changed={}", path.display());
        collect_files(path, &mut files);
    }
    files.sort();

    // std's SipHash: the value only has to be the same for the same sources and compiler.
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    std::env::var("CARGO_PKG_VERSION")
        .unwrap_or_default()
        .hash(&mut hasher);
    rustc_version().hash(&mut hasher);
    for file in &files {
        file.strip_prefix(manifest.parent().unwrap_or(&manifest))
            .unwrap_or(file)
            .hash(&mut hasher);
        std::fs::read(file).unwrap_or_default().hash(&mut hasher);
    }
    println!(
        "cargo:rustc-env=FFRAMES_SOURCE_FINGERPRINT={:016x}",
        hasher.finish()
    );
}

fn collect_files(path: &Path, files: &mut Vec<PathBuf>) {
    if path.is_file() {
        files.push(path.to_owned());
    } else if let Ok(entries) = std::fs::read_dir(path) {
        for entry in entries.flatten() {
            collect_files(&entry.path(), files);
        }
    }
}

fn rustc_version() -> String {
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_owned());
    std::process::Command::new(rustc)
        .arg("-vV")
        .output()
        .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
        .unwrap_or_default()
}
