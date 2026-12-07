fn main() {
    // Reference the library so its C exports are retained by the linker.
    std::hint::black_box(peppy_plugin_browser::peppy_plugin_browser_prepare as *const ());
}
