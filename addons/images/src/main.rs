include!(concat!(env!("OUT_DIR"), "/addon_info.rs"));

fn main() {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--version")
    {
        println!("focus-addon-images {ADDON_BUILD_VERSION}");
        return;
    }
    if !print_addon_info() {
        println!("Images {ADDON_BUILD_VERSION} runs inside Focus Editor.");
    }
}
