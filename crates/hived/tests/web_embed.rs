//! The web app from disk or embedded in the binary (feature `embed-web`): order, serving,
//! content types, cache headers, and the build script's checks on dist. No npm needed.

#[allow(dead_code)]
#[path = "../build.rs"]
mod build_script;

use axum::body::to_bytes;
use axum::http::{StatusCode, header};
use axum::response::Response;
use hived::web::{Source, pick_source, respond_asset, respond_index};
use std::path::Path;

static FAKE: &[(&str, &[u8])] = &[
    ("index.html", b"<html>embedded</html>"),
    ("assets/index-DvsmJS7m.js", b"js"),
    ("assets/index-Bsneqtzs.css", b"css"),
    ("assets/editor.worker-BkQ0m9Xz.js", b"worker"),
    ("assets/geist-latin-ext-wght-normal-DC-KSUi6.woff2", b"font"),
    ("assets/codicon-MIjLT6Vj.ttf", b"ttf"),
    ("assets/colony.png", b"png"),
    ("assets/colony.svg", b"svg"),
];

fn write_dist(dir: &Path) {
    for (name, bytes) in FAKE {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }
}

async fn parts(r: Response) -> (StatusCode, String, String, Vec<u8>) {
    let h = |k| {
        r.headers()
            .get(k)
            .map(|v: &axum::http::HeaderValue| v.to_str().unwrap().to_string())
            .unwrap_or_default()
    };
    let (ct, cc) = (h(header::CONTENT_TYPE), h(header::CACHE_CONTROL));
    let status = r.status();
    let body = to_bytes(r.into_body(), usize::MAX).await.unwrap().to_vec();
    (status, ct, cc, body)
}

#[test]
fn order_is_env_then_embedded_then_repo_dist_then_share() {
    let tmp = tempdir();
    let repo = tmp.join("dist");
    std::fs::create_dir_all(&repo).unwrap();
    let share = Path::new("/usr/local/share/hive-web");

    let dir = |s: Source| match s {
        Source::Dir(p) => p,
        Source::Embedded(_) => panic!("expected a folder"),
    };
    assert_eq!(dir(pick_source(Some("/x/web"), FAKE, &repo)), Path::new("/x/web"));
    assert!(matches!(pick_source(None, FAKE, &repo), Source::Embedded(_)));
    assert!(matches!(pick_source(Some(""), FAKE, &repo), Source::Embedded(_)));
    assert_eq!(dir(pick_source(None, &[], &repo)), repo);
    assert_eq!(dir(pick_source(None, &[], &tmp.join("missing"))), share);
}

#[tokio::test]
async fn disk_and_embedded_serve_the_same() {
    let tmp = tempdir();
    write_dist(&tmp);
    for source in [Source::Dir(tmp.clone()), Source::Embedded(FAKE)] {
        let (status, ct, cc, body) = parts(respond_index(&source)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(ct, "text/html; charset=utf-8");
        assert_eq!(cc, "no-cache");
        assert_eq!(body, b"<html>embedded</html>");

        let cases = [
            ("index-DvsmJS7m.js", "application/javascript; charset=utf-8", "immutable"),
            ("editor.worker-BkQ0m9Xz.js", "application/javascript; charset=utf-8", "immutable"),
            ("index-Bsneqtzs.css", "text/css; charset=utf-8", "immutable"),
            ("geist-latin-ext-wght-normal-DC-KSUi6.woff2", "font/woff2", "immutable"),
            ("codicon-MIjLT6Vj.ttf", "font/ttf", "immutable"),
            ("colony.png", "image/png", "no-cache"),
            ("colony.svg", "image/svg+xml", "no-cache"),
        ];
        for (file, want_ct, want_cc) in cases {
            let (status, ct, cc, body) = parts(respond_asset(&source, file)).await;
            assert_eq!(status, StatusCode::OK, "{file}");
            assert_eq!(ct, want_ct, "{file}");
            assert!(cc.contains(want_cc), "{file}: {cc}");
            assert!(!body.is_empty(), "{file}");
        }
        for (file, want) in [
            ("nope.js", StatusCode::NOT_FOUND),
            ("..", StatusCode::BAD_REQUEST),
            ("../index.html", StatusCode::BAD_REQUEST),
            ("a\\b.js", StatusCode::BAD_REQUEST),
        ] {
            assert_eq!(respond_asset(&source, file).status(), want, "{file}");
        }
    }
}

#[tokio::test]
async fn embedded_assets_are_served_without_copying() {
    let body = to_bytes(
        respond_asset(&Source::Embedded(FAKE), "index-DvsmJS7m.js").into_body(),
        usize::MAX,
    )
    .await
    .unwrap();
    assert_eq!(body.as_ptr(), FAKE[1].1.as_ptr());
    assert_eq!(body.len(), FAKE[1].1.len());
}

#[tokio::test]
async fn unhashed_hyphenated_names_are_not_cached_as_immutable() {
    let files: hived::web::Files = &[
        ("assets/hive-settings.svg", b"svg"),
        ("assets/my-app-logo.png", b"png"),
        ("assets/r-j7ic8hl3.js", b"js"),
        ("assets/abap-DLDM7-KI.js", b"js"),
    ];
    let source = Source::Embedded(files);
    for (file, want_cc) in [
        ("hive-settings.svg", "no-cache"),
        ("my-app-logo.png", "no-cache"),
        ("r-j7ic8hl3.js", "immutable"),
        ("abap-DLDM7-KI.js", "immutable"),
    ] {
        let (status, _, cc, _) = parts(respond_asset(&source, file)).await;
        assert_eq!(status, StatusCode::OK, "{file}");
        assert!(cc.contains(want_cc), "{file}: {cc}");
    }
}

#[tokio::test]
async fn a_missing_index_says_how_to_fix_it() {
    let tmp = tempdir();
    for source in [Source::Dir(tmp.join("none")), Source::Embedded(&[])] {
        let (status, _, _, body) = parts(respond_index(&source)).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(String::from_utf8(body).unwrap().contains("HIVED_WEB_DIR"));
    }
}

#[test]
fn build_script_lists_every_file_of_dist() {
    let tmp = tempdir();
    write_dist(&tmp);
    let files = build_script::embed_list(&tmp).unwrap();
    let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
    let mut want: Vec<&str> = FAKE.iter().map(|(n, _)| *n).collect();
    want.sort();
    assert_eq!(names, want);
    let code = build_script::render(&files);
    assert!(code.contains("\"assets/colony.png\", include_bytes!("), "{code}");
    assert_eq!(code.matches("include_bytes!").count(), FAKE.len());
}

#[test]
fn build_script_refuses_a_missing_dist_or_index() {
    let tmp = tempdir();
    let err = build_script::embed_list(&tmp.join("dist")).unwrap_err();
    assert!(err.contains("npm run build"), "{err}");
    std::fs::create_dir_all(tmp.join("assets")).unwrap();
    std::fs::write(tmp.join("assets/a.js"), "x").unwrap();
    let err = build_script::embed_list(&tmp).unwrap_err();
    assert!(err.contains("index.html"), "{err}");
}

#[cfg(unix)]
#[test]
fn build_script_refuses_symlinks() {
    use std::os::unix::fs::symlink;

    let tmp = tempdir();
    let dist = tmp.join("dist");
    write_dist(&dist);

    let secret = tmp.join("secret.txt");
    std::fs::write(&secret, "secret").unwrap();
    symlink(&secret, dist.join("assets/leak.txt")).unwrap();
    let err = build_script::embed_list(&dist).unwrap_err();
    assert!(err.contains("symlink"), "{err}");
    std::fs::remove_file(dist.join("assets/leak.txt")).unwrap();

    symlink(&dist, dist.join("assets/loop")).unwrap();
    let err = build_script::embed_list(&dist).unwrap_err();
    assert!(err.contains("symlink"), "{err}");
}

fn tempdir() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("hived-web-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
