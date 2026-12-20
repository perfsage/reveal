//! The `VERSION` file (Docker tags) must match the crate version (`reveal --version`).

#[test]
fn version_file_matches_the_crate_version() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../VERSION");
    let file = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()));
    assert_eq!(
        file.trim(),
        env!("CARGO_PKG_VERSION"),
        "VERSION and the workspace version must be bumped together"
    );
}
