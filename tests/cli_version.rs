//! `version` subcommand: prints the same line as --version and touches no settings.
use std::process::Command;

fn run(arg: &str) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_DuneSaveManagerCLI")).arg(arg).output().unwrap();
    assert!(out.status.success(), "{arg} failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn version_matches_flag() {
    let expected = format!("DuneSaveManagerCLI {}\n", env!("CARGO_PKG_VERSION"));
    assert_eq!(run("version"), expected);
    assert_eq!(run("--version"), expected);
}
