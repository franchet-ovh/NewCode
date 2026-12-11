include!(concat!(env!("OUT_DIR"), "/addon_info.rs"));

fn main() {
    if print_addon_info() {
        return;
    }
    if std::env::args().any(|argument| argument == "--version") {
        println!("focus-addon-gitlab {}", ADDON_BUILD_VERSION);
        return;
    }
    if let Err(error) = focus_addon_github::run(true) {
        eprintln!("GitLab addon stopped: {error}");
        std::process::exit(1);
    }
}
