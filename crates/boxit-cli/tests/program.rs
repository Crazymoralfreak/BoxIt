//! The program itself: what `main` does before a command runs.

use std::env;
use std::path::PathBuf;
use std::process::Command;

fn program() -> PathBuf {
    if let Ok(path) = env::var("CARGO_BIN_EXE_boxit_cli") {
        return PathBuf::from(path);
    }
    let name = if cfg!(windows) {
        "boxit-cli.exe"
    } else {
        "boxit-cli"
    };
    let mut dir = env::current_exe().unwrap();
    dir.pop();
    loop {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return candidate;
        }
        assert!(dir.pop(), "boxit-cli was not found");
    }
}

#[test]
fn the_program_prints_help_and_its_version() {
    let program = program();
    let help = Command::new(&program).arg("--help").output().unwrap();
    assert!(help.status.success(), "{help:?}");
    assert!(!help.stdout.is_empty() || !help.stderr.is_empty());

    let version = Command::new(&program).arg("--version").output().unwrap();
    assert!(version.status.success(), "{version:?}");

    let missing = Command::new(&program)
        .args(["list", "no-such-archive.zip"])
        .output()
        .unwrap();
    assert!(!missing.status.success(), "{missing:?}");
}
