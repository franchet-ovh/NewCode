use super::*;
use crate::editor::tests::test_app;

fn document() -> (tempfile::TempDir, PathBuf, EditorApp) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file.txt");
    std::fs::write(&path, "original").unwrap();
    let mut app = test_app();
    app.open_files.clear();
    app.active_file = None;
    app.dirty = false;
    assert!(app.open_file(path.clone()));
    app.buffer = "my edits".into();
    app.mark_modified();
    (dir, path, app)
}
#[test]
fn saving_after_external_change_and_cancel_requires_explicit_overwrite() {
    let (_dir, path, mut app) = document();
    std::fs::write(&path, "external changes").unwrap();
    assert!(!app.save_document(&path));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "external changes");
    let observed = DiskVersion::read(&path);
    app.resolve_disk_change(&path, &observed, "Cancel").unwrap();
    app.disk_changes.conflict = None;
    assert_eq!(app.buffer, "my edits");
    assert!(app.dirty);
    assert!(!app.save_document(&path));
    assert!(app.disk_changes.conflict.is_some());
    app.resolve_disk_change(&path, &observed, "Overwrite")
        .unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "my edits");
    assert!(!app.dirty);
    assert!(!app.disk_save_conflict(&path));
}
#[test]
fn restored_original_can_be_saved_after_a_failed_save() {
    let (_dir, path, mut app) = document();
    let backup = path.with_file_name("backup.txt");
    std::fs::rename(&path, &backup).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(!app.save_document(&path));
    assert!(app.dirty);
    assert!(app.disk_changes.has_conflict());
    std::fs::remove_dir(&path).unwrap();
    std::fs::rename(&backup, &path).unwrap();
    assert!(app.save_document(&path));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "my edits");
    assert!(!app.dirty);
    assert!(!app.disk_changes.has_conflict());
}
#[test]
fn restored_modified_file_still_requires_conflict_resolution() {
    let (_dir, path, mut app) = document();
    let backup = path.with_file_name("backup.txt");
    std::fs::rename(&path, &backup).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(!app.save_document(&path));
    std::fs::write(&backup, "externally modified").unwrap();
    std::fs::remove_dir(&path).unwrap();
    std::fs::rename(&backup, &path).unwrap();
    assert!(!app.save_document(&path));
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "externally modified"
    );
    assert_eq!(app.buffer, "my edits");
    assert!(app.dirty);
}
#[test]
fn failed_reload_keeps_edits_and_successful_reload_resets_history() {
    let (_dir, path, mut app) = document();
    let id = app.editor_id();
    std::fs::remove_file(&path).unwrap();
    assert!(
        app.resolve_disk_change(&path, &DiskVersion::Missing, "Reload")
            .is_err()
    );
    assert_eq!(app.buffer, "my edits");
    assert!(app.dirty);
    std::fs::write(&path, "new disk contents").unwrap();
    app.resolve_disk_change(&path, &DiskVersion::read(&path), "Reload")
        .unwrap();
    assert_eq!(app.buffer, "new disk contents");
    assert!(!app.dirty);
    assert_ne!(app.editor_id(), id);
}
#[test]
fn inactive_dirty_document_reload_does_not_replace_active_buffer() {
    let (_dir, path, mut app) = document();
    let other = path.with_file_name("other.txt");
    std::fs::write(&other, "other").unwrap();
    assert!(app.open_file(other.clone()));
    std::fs::write(&path, "external").unwrap();
    app.resolve_disk_change(&path, &DiskVersion::read(&path), "Reload")
        .unwrap();
    assert_eq!(app.buffer, "other");
    assert!(!app.unsaved_files.contains_key(&path));
    assert!(app.activate_file(path));
    assert_eq!(app.buffer, "external");
}
#[test]
fn poll_notifies_once_per_disk_version_and_empty_editor_does_not_poll() {
    let (_dir, path, mut app) = document();
    let ctx = egui::Context::default();
    std::fs::write(&path, "external").unwrap();
    fn check(app: &mut EditorApp, ctx: &egui::Context) {
        app.disk_changes.next_check = None;
        app.poll_disk_changes(ctx);
        app.disk_changes.next_check = Some(Instant::now() + std::time::Duration::from_secs(30));
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        while app.disk_changes.worker.is_some() {
            app.poll_disk_changes(ctx);
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
    }
    check(&mut app, &ctx);
    let conflict = app.disk_changes.conflict.take().unwrap();
    app.resolve_disk_change(&path, &conflict.version, "Cancel")
        .unwrap();
    check(&mut app, &ctx);
    assert!(app.disk_changes.conflict.is_none());
    std::fs::write(&path, "another external version").unwrap();
    check(&mut app, &ctx);
    assert!(app.disk_changes.conflict.is_some());
    app.open_files.clear();
    app.poll_disk_changes(&ctx);
    assert!(app.disk_changes.documents.is_empty());
    assert!(app.disk_changes.worker.is_none());
}
#[test]
fn late_poll_cannot_override_a_successful_save() {
    let (_dir, path, mut app) = document();
    let doc = app.disk_changes.documents.get(&path).unwrap();
    let stale = (
        path.clone(),
        doc.id,
        doc.version.clone(),
        DiskVersion::Missing,
    );
    assert!(app.save_document(&path));
    let (tx, rx) = mpsc::channel();
    tx.send(vec![stale]).unwrap();
    app.disk_changes.worker = Some(rx);
    app.disk_changes.next_check = Some(Instant::now() + std::time::Duration::from_secs(30));
    app.poll_disk_changes(&egui::Context::default());
    assert!(app.disk_changes.conflict.is_none());
}
