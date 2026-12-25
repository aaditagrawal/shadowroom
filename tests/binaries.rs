//! The built executables start and name their version. Cargo builds the ordinary
//! binaries for this test, so CI gets the ones it ships and the unit tests from
//! a single build.
use std::process::Command;

fn output(program: &str, argument: &str) -> String {
    let output = Command::new(program).arg(argument).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn remote_agent_reports_its_version() {
    let text = output(env!("CARGO_BIN_EXE_shadowroom-remote"), "--version");
    assert!(text.contains(env!("CARGO_PKG_VERSION")), "{text}");
}

#[cfg(feature = "desktop")]
#[test]
fn desktop_prints_help_without_a_display() {
    let text = output(env!("CARGO_BIN_EXE_shadowroom"), "--help");
    assert!(text.contains("shadowroom"), "{text}");
}
