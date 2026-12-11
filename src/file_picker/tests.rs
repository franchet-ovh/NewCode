use super::*;
#[test]
fn delegated_native_dialogs_return_asynchronously_and_remote_pickers_stay_in_app() {
    let ctx = egui::Context::default();
    let (sender, incoming) = std::sync::mpsc::channel();
    delegate_native(
        &ctx,
        Arc::new(move |purpose, directory| {
            sender.send((purpose, directory)).unwrap();
        }),
    );
    request(&ctx, Purpose::Workspace, Some(Path::new("/tmp")));
    let (purpose, directory) = incoming.try_recv().unwrap();
    assert_eq!(directory, Path::new("/tmp"));
    assert!(take(&ctx).is_none());
    finish_native(&ctx, purpose, Some(directory.clone()));
    assert_eq!(take(&ctx).unwrap().1, directory);
    finish_native(&ctx, Purpose::Workspace, None);
    assert!(take(&ctx).is_none());
    ctx.data_mut(|data| data.insert_temp(egui::Id::new("remote_controller"), true));
    request(&ctx, Purpose::Workspace, Some(Path::new("/tmp")));
    assert!(incoming.try_recv().is_err());
    assert!(
        ctx.data(|data| data.get_temp::<Picker>(egui::Id::new(STATE)))
            .is_some()
    );
}
#[test]
fn destination_is_a_single_file_name() {
    for name in ["", "..", ".", "/tmp/x", "../x", "a/b"] {
        assert!(destination(Path::new("/tmp"), name).is_err());
    }
    assert_eq!(
        destination(Path::new("/tmp"), "hello.txt").unwrap(),
        Path::new("/tmp/hello.txt")
    );
}
