fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    pkg_config::Config::new()
        .statik(false)
        .probe("sbc")
        .expect("System libsbc is required. On Debian, install pkg-config and libsbc-dev.");
}
