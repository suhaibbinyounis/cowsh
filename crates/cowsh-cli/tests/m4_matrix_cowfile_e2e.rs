use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn find_guest_artifacts() -> Option<(PathBuf, PathBuf)> {
    let root = repo_root();
    let k = root.join("build/Image");
    let i = root.join("build/initramfs.cpio.gz");
    if k.is_file() && i.is_file() {
        Some((k, i))
    } else {
        None
    }
}

fn signed_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_cowsh"));
    let ent = repo_root().join("entitlements.plist");
    let status = Command::new("/usr/bin/codesign")
        .args(["--force", "--sign", "-", "--entitlements"])
        .arg(&ent)
        .arg(&bin)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    bin
}

#[test]
fn cowfile_build_caching_and_matrix_execution_end_to_end() {
    let require = std::env::var_os("COWSH_REQUIRE_E2E").is_some();
    let Some((kernel, initrd)) = find_guest_artifacts() else {
        if require {
            panic!("COWSH_REQUIRE_E2E set without build/Image and build/initramfs.cpio.gz");
        }
        return;
    };

    let bin = signed_bin();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("cowsh-m4-e2e-{}-{nanos}", std::process::id()));
    let home = root.join("home");
    let ctx = root.join("project");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(ctx.join("src")).unwrap();

    let run_in = |cwd: &PathBuf, args: &[&str]| {
        Command::new(&bin)
            .current_dir(cwd)
            .env("COWSH_HOME", &home)
            .env("COWSH_KERNEL", &kernel)
            .env("COWSH_INITRD", &initrd)
            .env("COWSH_NO_POOL", "1")
            .args(args)
            .output()
            .expect("spawn cowsh")
    };

    // 1. Create a base frozen snapshot to build from.
    let base_out = run_in(&ctx, &["freeze", "base-snap"]);
    assert!(
        base_out.status.success(),
        "freeze base-snap failed: stdout={} stderr={}",
        String::from_utf8_lossy(&base_out.stdout),
        String::from_utf8_lossy(&base_out.stderr)
    );

    // 2. Write a Cowfile + project files and run `cowsh build`.
    fs::write(ctx.join("src/hello.txt"), b"from-host-v1\n").unwrap();
    fs::write(
        ctx.join("Cowfile"),
        r#"
FROM base-snap
NAME app-snap
MATRIX base-snap app-snap
ARG GREETING=hello
ENV APP_MODE=prod
WORKDIR /tmp/app
COPY src /tmp/app/src
RUN printf '%s:%s:%s:%s\n' "$GREETING" "$APP_MODE" "$(pwd)" "$(cat /tmp/app/src/hello.txt)" > /tmp/app/built.txt
"#,
    )
    .unwrap();

    let build1 = run_in(&ctx, &["build", "--build-arg", "GREETING=bonjour"]);
    assert!(
        build1.status.success(),
        "cowsh build failed: stdout={} stderr={}",
        String::from_utf8_lossy(&build1.stdout),
        String::from_utf8_lossy(&build1.stderr)
    );
    assert!(
        run_in(&ctx, &["snapshot", "verify", "app-snap"])
            .status
            .success()
    );

    // 3. Thaw `app-snap` and verify COPY, ENV, WORKDIR, ARG, and RUN all took effect.
    let check_built = run_in(&ctx, &["-s", "app-snap", "-c", "cat /tmp/app/built.txt"]);
    assert!(
        check_built.status.success(),
        "thaw app-snap failed: stderr={}",
        String::from_utf8_lossy(&check_built.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&check_built.stdout).trim(),
        "bonjour:prod:/tmp/app:from-host-v1"
    );

    // 4. Re-running `cowsh build` with identical inputs must hit the cache.
    let build_cached = run_in(&ctx, &["build", "--build-arg", "GREETING=bonjour"]);
    assert!(
        build_cached.status.success(),
        "cached cowsh build failed: stderr={}",
        String::from_utf8_lossy(&build_cached.stderr)
    );
    let cached_stdout = String::from_utf8_lossy(&build_cached.stdout);
    assert!(
        cached_stdout.contains("up to date") || cached_stdout.contains("cached"),
        "expected cache hit message, got: {cached_stdout}"
    );

    // 5. Updating a COPY source file must invalidate cache and rebuild.
    fs::write(ctx.join("src/hello.txt"), b"from-host-v2\n").unwrap();
    let build2 = run_in(&ctx, &["build", "--build-arg", "GREETING=bonjour"]);
    assert!(
        build2.status.success(),
        "rebuild after COPY change failed: stderr={}",
        String::from_utf8_lossy(&build2.stderr)
    );
    let check_rebuilt = run_in(&ctx, &["-s", "app-snap", "-c", "cat /tmp/app/built.txt"]);
    assert!(check_rebuilt.status.success());
    assert_eq!(
        String::from_utf8_lossy(&check_rebuilt.stdout).trim(),
        "bonjour:prod:/tmp/app:from-host-v2"
    );

    // 6. `cowsh matrix` across `base-snap,app-snap` with `--copy`, `-w`, `-e`, and `--json`.
    let copy_arg = format!("{}:/tmp/work", ctx.join("src").display());
    let matrix_ok = run_in(
        &ctx,
        &[
            "matrix",
            "-s",
            "base-snap,app-snap",
            "--copy",
            &copy_arg,
            "-w",
            "/tmp/work",
            "-e",
            "RUN_ID=42",
            "--json",
            "--",
            "sh",
            "-c",
            "printf '%s:%s' \"$RUN_ID\" \"$(cat hello.txt)\"",
        ],
    );
    assert!(
        matrix_ok.status.success(),
        "cowsh matrix failed: stdout={} stderr={}",
        String::from_utf8_lossy(&matrix_ok.stdout),
        String::from_utf8_lossy(&matrix_ok.stderr)
    );
    let report: Value = serde_json::from_slice(&matrix_ok.stdout).expect("valid matrix json");
    assert_eq!(report["total"], 2);
    assert_eq!(report["passed"], 2);
    assert_eq!(report["failed"], 0);
    let results = report["results"].as_array().unwrap();
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["target"], "base-snap");
    assert_eq!(
        results[0]["stdout"].as_str().unwrap().trim(),
        "42:from-host-v2"
    );
    assert_eq!(results[1]["target"], "app-snap");
    assert_eq!(
        results[1]["stdout"].as_str().unwrap().trim(),
        "42:from-host-v2"
    );

    // 7. `cowsh matrix` without `-d`/`-s` falls back to `MATRIX` in `./Cowfile` and reports failure cleanly.
    let matrix_fail = run_in(
        &ctx,
        &["matrix", "--json", "-c", "test -f /tmp/app/built.txt"],
    );
    assert!(
        !matrix_fail.status.success(),
        "expected non-zero exit when base-snap lacks /tmp/app/built.txt"
    );
    let fail_report: Value =
        serde_json::from_slice(&matrix_fail.stdout).expect("valid failing matrix json");
    assert_eq!(fail_report["total"], 2);
    assert_eq!(fail_report["passed"], 1);
    assert_eq!(fail_report["failed"], 1);

    let _ = fs::remove_dir_all(&root);
}
