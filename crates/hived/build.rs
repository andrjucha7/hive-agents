//! With the feature `embed-web`, puts every file of apps/desktop/dist into hived, so a
//! release binary serves the web app of its own version. Without it, embeds nothing.
use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("web_files.rs");
    let files = if std::env::var_os("CARGO_FEATURE_EMBED_WEB").is_some() {
        let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
        let dist = manifest.join("../../apps/desktop/dist");
        println!("cargo:rerun-if-changed={}", dist.display());
        match embed_list(&dist) {
            Ok(files) => files,
            Err(e) => panic!("embed-web: {e}"),
        }
    } else {
        Vec::new()
    };
    std::fs::write(out, render(&files)).unwrap();
}

/// Every file under `dist` as (path with '/', absolute path), sorted.
pub fn embed_list(dist: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    if !dist.is_dir() {
        return Err(format!(
            "{} is missing: run `npm ci && npm run build` in apps/desktop first",
            dist.display()
        ));
    }
    if !dist.join("index.html").is_file() {
        return Err(format!(
            "{} has no index.html: run `npm run build` in apps/desktop first",
            dist.display()
        ));
    }
    let mut files = Vec::new();
    let mut dirs = vec![dist.canonicalize().map_err(|e| e.to_string())?];
    let root = dirs[0].clone();
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let path = entry.path();
            let ft = entry.file_type().map_err(|e| e.to_string())?;
            if ft.is_symlink() {
                return Err(format!("refusing symlink in dist: {}", path.display()));
            }
            if ft.is_dir() {
                dirs.push(path);
            } else if ft.is_file() {
                let rel = path
                    .strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                files.push((rel, path));
            } else {
                return Err(format!(
                    "refusing non-regular file in dist: {}",
                    path.display()
                ));
            }
        }
    }
    files.sort();
    Ok(files)
}

/// Rust source for `FILES: &[(&str, &[u8])]`.
pub fn render(files: &[(String, PathBuf)]) -> String {
    let mut code = String::from("pub static FILES: &[(&str, &[u8])] = &[\n");
    for (name, path) in files {
        code.push_str(&format!("    ({name:?}, include_bytes!({:?})),\n", path.to_string_lossy()));
    }
    code.push_str("];\n");
    code
}
