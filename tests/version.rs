//! The release workflow's smoke test compares `--version` against this exact
//! string, and it only runs when a tag is pushed, so pin the format here.

use std::process::Command;

#[test]
fn version_flag_prints_product_name_and_v_prefixed_version() {
    let out = Command::new(env!("CARGO_BIN_EXE_lanshare"))
        .arg("--version")
        .output()
        .expect("run lanshare --version");
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        concat!("LanShare v", env!("CARGO_PKG_VERSION"))
    );
}
