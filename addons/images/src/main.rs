include!(concat!(env!("OUT_DIR"), "/addon_info.rs"));

fn main() {
    if !print_addon_info() {
        println!("Images {ADDON_BUILD_VERSION} runs inside Focus Editor.");
    }
}
