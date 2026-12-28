//! The program run as a user runs it.

use std::process::Command;

#[test]
fn the_version_is_told_without_a_display() {
    let output = Command::new(env!("CARGO_BIN_EXE_janus-gui"))
        .arg("--version")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        concat!("janus-gui ", env!("CARGO_PKG_VERSION"))
    );
}
