//! A folder is stored in one way of writing its path (M6-R170).

use hived::store::Store;
use hived::workspaces::{CreateWorkspaceRequest, WorkspaceFolder};
use std::path::{Path, PathBuf};

fn add(store: &Store, path: &str) -> Result<WorkspaceFolder, String> {
    store.create_workspace(&CreateWorkspaceRequest {
        name: "p".into(),
        path: path.into(),
        create_dir: false,
    })
}

fn folder() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hived-folder-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    dir
}

#[test]
fn a_folder_is_stored_without_a_slash_at_the_end_or_dot_parts() {
    let dir = folder();
    let raw = dir.display();
    for path in [format!("{raw}/sub/"), format!("{raw}/./sub//."), format!("{raw}//sub")] {
        let store = Store::memory().unwrap();
        let made = add(&store, &path).unwrap();
        assert_eq!(made.path, format!("{raw}/sub"), "{path}");
        assert_eq!(store.list_workspaces().unwrap()[0].path, made.path);
    }
    // `/` stays, and a symlink stays the user's own name for the folder.
    let store = Store::memory().unwrap();
    assert_eq!(add(&store, "/").unwrap().path, "/");
    let link = dir.join("link");
    std::os::unix::fs::symlink(dir.join("sub"), &link).unwrap();
    let made = add(&store, &format!("{}/", link.display())).unwrap();
    assert_eq!(Path::new(&made.path), link);
}

#[test]
fn a_folder_with_and_without_the_slash_is_the_same_folder() {
    let dir = folder().display().to_string();
    let slash = format!("{dir}/");
    for (first, second) in [(&dir, &slash), (&slash, &dir)] {
        let store = Store::memory().unwrap();
        add(&store, first).unwrap();
        assert_eq!(add(&store, second).unwrap_err(), "this folder is already added");
        assert_eq!(store.list_workspaces().unwrap().len(), 1);
    }
    // An older hived stored it with the slash.
    let db = folder().join("test.db");
    let store = Store::open(&db).unwrap();
    add(&store, &dir).unwrap();
    let sql = "UPDATE workspace_folders SET path = path || '/'";
    let changed = rusqlite::Connection::open(&db).unwrap().execute(sql, []);
    assert_eq!(changed.unwrap(), 1);
    assert_eq!(add(&store, &dir).unwrap_err(), "this folder is already added");
    assert_eq!(store.list_workspaces().unwrap().len(), 1);
}

#[test]
fn a_folder_path_cannot_contain_parent_dir() {
    let dir = folder();
    let store = Store::memory().unwrap();
    let err = add(&store, &format!("{}/sub/..", dir.display())).unwrap_err();
    assert!(err.contains(".."), "{err}");
    let phantom = dir.join("phantom");
    let err = store
        .create_workspace(&CreateWorkspaceRequest {
            name: "p".into(),
            path: format!("{}/../sub", phantom.display()),
            create_dir: true,
        })
        .unwrap_err();
    assert!(err.contains(".."), "{err}");
    assert!(!phantom.exists());
    assert!(store.list_workspaces().unwrap().is_empty());
}
