//! Building this test also ensures the two-process suite gets a current
//! standalone binary when running cargo test --tests for both packages.
#[test]
fn refuses_startup_without_admission() {
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_core-service"));
    cmd.env_clear();
    if let Some(root) = std::env::var_os("SystemRoot") {
        cmd.env("SystemRoot", root);
    }
    let output = cmd.output().unwrap();
    assert!(!output.status.success());
    let expected = if cfg!(feature = "local-compose") {
        "invalid workspace startup configuration"
    } else {
        "controller admission is not configured"
    };
    assert!(String::from_utf8_lossy(&output.stderr).contains(expected));
}
