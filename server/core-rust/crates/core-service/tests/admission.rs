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
    let expected = if cfg!(any(feature = "local-compose", feature = "account-canary")) {
        "invalid workspace startup configuration"
    } else {
        "controller admission is not configured"
    };
    assert!(String::from_utf8_lossy(&output.stderr).contains(expected));
}

#[cfg(feature = "account-canary")]
#[test]
fn multi_mode_rejects_account_canary_build() {
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_core-service"));
    cmd.env_clear();
    if let Some(root) = std::env::var_os("SystemRoot") {
        cmd.env("SystemRoot", root);
    }
    cmd.env(
        "CORE_SERVICE_MULTI_CONFIG",
        "/nonexistent/service-multi.json",
    );
    let output = cmd.output().unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(
            "multi-workspace service requires Plain mode (build with --features local-compose, without account-canary)"
        ),
        "unexpected stderr: {stderr}"
    );
}

#[cfg(all(feature = "local-compose", not(feature = "account-canary")))]
#[test]
fn multi_mode_accepts_plain_build_past_feature_guard() {
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_core-service"));
    cmd.env_clear();
    if let Some(root) = std::env::var_os("SystemRoot") {
        cmd.env("SystemRoot", root);
    }
    cmd.env(
        "CORE_SERVICE_MULTI_CONFIG",
        "/nonexistent/service-multi.json",
    );
    let output = cmd.output().unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("requires Plain mode"),
        "Plain local-compose build should pass the Plain-mode guard: {stderr}"
    );
}
