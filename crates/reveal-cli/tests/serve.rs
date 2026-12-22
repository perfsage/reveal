//! `reveal serve` must not expose an unauthenticated server by accident.

use std::process::Command;

#[test]
fn serving_beyond_loopback_without_auth_exits_with_the_two_options() {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_reveal"))
        .current_dir(dir.path())
        .env("PERFSAGE_SECRET", "s")
        .env_remove("PERFSAGE_ADMIN_PASSWORD")
        .env_remove("REVEAL_TRUSTED_USER_HEADER")
        .env_remove("REVEAL_INSECURE_NO_AUTH")
        .env_remove("DATABASE_URL")
        .env_remove("DATA_DIR")
        .args(["serve", "--host", "0.0.0.0", "--port", "0"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("PERFSAGE_ADMIN_PASSWORD") && err.contains("--insecure-no-auth"), "{err}");
}
