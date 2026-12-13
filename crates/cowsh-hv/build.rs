use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=src/shim.c");
    println!("cargo:rustc-link-lib=framework=Hypervisor");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
    let obj_path = out_dir.join("shim.o");
    let lib_path = out_dir.join("libcowsh_hv_shim.a");

    let cc_status = Command::new("/usr/bin/cc")
        .args([
            "-c",
            "-O2",
            "-arch",
            "arm64",
            "-Wall",
            "-Wextra",
            "src/shim.c",
            "-o",
        ])
        .arg(&obj_path)
        .status()
        .expect("failed to invoke /usr/bin/cc");
    assert!(cc_status.success(), "cc failed compiling src/shim.c");

    let ar_status = Command::new("/usr/bin/ar")
        .args(["rcs"])
        .arg(&lib_path)
        .arg(&obj_path)
        .status()
        .expect("failed to invoke /usr/bin/ar");
    assert!(ar_status.success(), "ar failed creating libcowsh_hv_shim.a");

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=cowsh_hv_shim");
}
