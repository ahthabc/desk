#[cfg(not(feature = "vp9"))]
fn main() {}

#[cfg(feature = "vp9")]
fn main() {
    use std::{env, path::PathBuf};

    println!("cargo:rerun-if-changed=src/vpx.c");
    println!("cargo:rerun-if-env-changed=VPX_DIR");
    println!("cargo:rerun-if-env-changed=VPX_LIB_NAME");

    let mut build = cc::Build::new();
    build.file("src/vpx.c").opt_level(2);
    if let Some(root) = env::var_os("VPX_DIR") {
        let root = PathBuf::from(root);
        build.include(root.join("include")).compile("desk_vpx");
        let lib = env::var("VPX_LIB_NAME").unwrap_or_else(|_| "vpx".into());
        println!(
            "cargo:rustc-link-search=native={}",
            root.join("lib").display()
        );
        println!("cargo:rustc-link-lib={lib}");
    } else {
        let mut config = pkg_config::Config::new();
        let vpx = config.cargo_metadata(false).probe("vpx")
            .expect("install libvpx development files or set VPX_DIR to the prefix containing include/vpx and lib");
        build.includes(vpx.include_paths).compile("desk_vpx");
        // Emit link flags after the shim so static libvpx also links on Linux.
        config.cargo_metadata(true).probe("vpx").unwrap();
    }
}
