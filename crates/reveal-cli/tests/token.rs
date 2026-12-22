//! `reveal token create|list|revoke`.

use std::path::Path;
use std::process::{Command, Output};

fn token(db: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_reveal"))
        .arg("token")
        .args(args)
        .arg("--database")
        .arg(db)
        .output()
        .unwrap()
}

#[test]
fn create_prints_the_token_once_then_list_and_revoke() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let made = token(&db, &["create", "--name", "ci pipeline", "--scope", "ingest"]);
    assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
    let value = String::from_utf8(made.stdout).unwrap().trim().to_string();
    assert!(value.starts_with("rvl_") && !value.contains('\n'), "stdout is the token only: {value}");
    let secret = value.rsplit('_').next().unwrap();
    let id = value.split('_').nth(1).unwrap();

    let list = String::from_utf8(token(&db, &["list"]).stdout).unwrap();
    assert!(list.contains(id) && list.contains("ci pipeline") && list.contains("ingest"), "{list}");
    assert!(!list.contains(secret), "the secret is never shown again");

    assert!(token(&db, &["revoke", id]).status.success());
    assert!(String::from_utf8(token(&db, &["list"]).stdout).unwrap().contains("revoked"));
    let again = token(&db, &["revoke", id]);
    assert_eq!(again.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&again.stderr).contains(id));
    let bad = token(&db, &["create", "--name", "x", "--scope", "root"]);
    assert!(!bad.status.success());
}
