use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=src/shim.c");
    println!("cargo:rerun-if-env-changed=CC");
    println!("cargo:rustc-link-lib=framework=Hypervisor");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
    let obj_path = out_dir.join("shim.o");
    let lib_path = out_dir.join("libcowsh_hv_shim.a");

    let cc = env::var("CC").unwrap_or_else(|_| "/usr/bin/cc".to_owned());
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let mut cc_cmd = Command::new(&cc);
    cc_cmd.args(["-c", "-O2", "-arch", "arm64", "-Wall", "-Wextra"]);
    if target_os == "macos" {
        cc_cmd.arg("-mmacosx-version-min=15.0");
    }
    let cc_status = cc_cmd
        .args(["src/shim.c", "-o"])
        .arg(&obj_path)
        .status()
        .unwrap_or_else(|err| panic!("failed to invoke {cc}: {err}"));
    assert!(cc_status.success(), "{cc} failed compiling src/shim.c");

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
