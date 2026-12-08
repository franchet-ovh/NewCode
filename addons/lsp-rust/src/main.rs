include!(concat!(env!("OUT_DIR"), "/addon_info.rs"));

fn main() {
    if print_addon_info() {
        return;
    }
    focus_language_addon::run("rust", env!("CARGO_PKG_VERSION"));
}
