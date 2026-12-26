//! heat-db holds no client of any other module (ADR-0610; stage HD,
//! criterion 6).
//!
//! `cargo tree` is the question; `Cargo.lock` is its answer for every target
//! and feature at once, and reading it needs neither cargo nor the network
//! inside a test. Three facts together close the question:
//!
//! 1. the only in-org crates in the lock are the shared libraries, never a
//!    module;
//! 2. the only vendored proto package is heat-db's own;
//! 3. `build.rs` generates a server and no client.
//!
//! `yadgar-dial` is the shared CLIENT library, and it is here for
//! `yadgar_dial::Deadline` only, which reads the caller's `grpc-timeout`. It
//! carries no module's generated stub.

use std::path::PathBuf;

fn read(file: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(file);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

#[test]
fn the_only_in_org_crates_are_the_shared_libraries() {
    let lock = read("Cargo.lock");
    let mut in_org: Vec<&str> = lock
        .lines()
        .filter_map(|l| l.strip_prefix("name = \"yadgar-")?.strip_suffix('"'))
        .collect();
    in_org.sort_unstable();
    assert_eq!(
        in_org,
        ["dial", "heat-db", "lifecycle", "store", "telemetry"],
        "a new in-org crate in Cargo.lock: if it is a module's client, heat-db may not \
         hold it (ADR-0610)"
    );
}

#[test]
fn the_only_vendored_proto_package_is_heatdb() {
    let paths: Vec<String> = read("PROTO_PATHS")
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(String::from)
        .collect();
    assert_eq!(paths, ["yadgar/heatdb/v1"]);
}

#[test]
fn the_build_generates_a_server_and_no_client() {
    let build = read("build.rs");
    assert!(build.contains(".build_server(true)"), "build.rs");
    assert!(build.contains(".build_client(false)"), "build.rs");
}
