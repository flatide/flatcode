#![cfg(unix)]

use std::process::Command;

#[test]
#[ignore = "requires Xvfb and an X11 clipboard reader"]
fn editor_selections_can_be_pasted_by_other_x11_clients() {
    let status = Command::new("python3")
        .args([
            "-B",
            "tests/terminal.py",
            env!("CARGO_BIN_EXE_flatcode"),
            "--private-x11",
        ])
        .status()
        .expect("start the terminal test");
    assert!(status.success());
}
