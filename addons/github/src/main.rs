mod provider;

include!(concat!(env!("OUT_DIR"), "/addon_info.rs"));

fn main() {
    if print_addon_info() {
        return;
    }
    if std::env::args().any(|argument| argument == "--version") {
        println!("focus-addon-github {}", ADDON_BUILD_VERSION);
        return;
    }
    if let Err(error) = focus_ci_cd_addon::run(provider::GitHub::default()) {
        eprintln!("GitHub addon stopped: {error}");
        std::process::exit(1);
    }
}
