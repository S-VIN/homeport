//! Run the real update script against a Docker stub that rejects stack-wide changes.
#![cfg(unix)]
use std::{fs, os::unix::fs::PermissionsExt, process::Command};

fn run_update(failure: &str) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let bin = root.join("bin");
    let dest = root.join("installation with spaces");
    fs::create_dir(&bin).unwrap();
    fs::create_dir(&dest).unwrap();
    fs::create_dir(root.join(".homeport-install")).unwrap();
    let manifest = root.join(".homeport-install/added");
    fs::write(&manifest, "image example/homeport:latest\n").unwrap();
    let preserved = [
        "compose.yaml",
        ".env",
        "Caddyfile",
        "certificate.crt",
        "profile.sqlite3",
    ];
    for file in preserved {
        fs::write(dest.join(file), format!("original {file}\n")).unwrap();
    }
    let docker = bin.join("docker");
    fs::write(
        &docker,
        r#"#!/bin/sh
set -eu
printf '%s\n' "$*" >> "$CALLS"
case "$*" in
  'compose config --images homeport') echo example/homeport:latest ;;
  'image inspect -f {{.Id}} example/homeport:latest')
    if [ -f "$PULLED" ]; then echo sha256:new; else echo sha256:old; fi ;;
  'compose pull homeport')
    [ "$FAILURE" != pull ] || exit 1
    touch "$PULLED" ;;
  'compose up -d --no-deps --pull never --wait --wait-timeout 180 homeport')
    [ -f "$PULLED" ]
    [ "$FAILURE" != health ] || exit 1 ;;
  *) echo "Unexpected Docker operation: $*" >&2; exit 99 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o700)).unwrap();
    let output = Command::new("sh")
        .args(["-c", include_str!("../src/update.sh")])
        .env("DEST", &dest)
        .env("HOME_DIR", root)
        .env(
            "PATH",
            format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
        )
        .env("CALLS", root.join("calls"))
        .env("PULLED", root.join("pulled"))
        .env("FAILURE", failure)
        .output()
        .unwrap();
    assert_eq!(output.status.success(), failure.is_empty(), "{output:?}");
    for file in preserved {
        assert_eq!(
            fs::read_to_string(dest.join(file)).unwrap(),
            format!("original {file}\n")
        );
    }
    let calls = fs::read_to_string(root.join("calls")).unwrap();
    assert_eq!(calls.contains("compose up"), failure != "pull");
    let images = fs::read_to_string(manifest).unwrap();
    assert!(images.contains("image sha256:old\n"));
    assert_eq!(images.contains("image sha256:new\n"), failure != "pull");
}

#[test]
fn update_preserves_configuration_certificates_and_data() {
    run_update("");
}

#[test]
fn failed_pull_leaves_running_services_untouched() {
    run_update("pull");
}

#[test]
fn unhealthy_homeport_reports_a_failed_update() {
    run_update("health");
}
