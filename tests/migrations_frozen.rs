//! Every migration heat-db has shipped stays byte for byte as it shipped (the
//! rule task-db learned in yaadgaar #488 and #249).
//!
//! `yadgar-store` records a SHA-256 of each applied migration's exact bytes and
//! refuses to boot when a recorded digest differs from the binary's. So a
//! cosmetic edit to an applied migration reaches no deployed store as new SQL
//! and instead stops every one of them booting.
//!
//! The digests are literals, never derived at run time. The comparison uses
//! `Migration::checksum`, the function the boot check calls, so this test and
//! the boot refusal cannot disagree about what a digest is. The argocd pin
//! gate (ADR-1099) computes the same SHA-256 over the same literal.

use yadgar_heat_db::schema;

// Migration 1 is class A (one CREATE TABLE) by the E4 classifier: argocd
// `scripts/migration_classifier.classify()`, run with `python3 -I` at argocd
// commit 31e48a4e3469ab2ba116a35643a510b6e3ee8ec8 (2026-12-27), module
// `heat-db`, empty seed allowlist. It admitted the migration and its checksum
// equals the digest below (yaadgaar #1270).
const FROZEN: [(u64, &str, &str); 1] = [(
    1,
    "create_heat_lease",
    "f817ba0ec473c9a89ca66d3482c3f62b5e33480d9d53ddb1fcba976523911335",
)];

#[test]
fn every_shipped_migration_is_unchanged() {
    let set = schema::migrations().expect("set");
    let all: Vec<_> = set.pending_after(0).collect();
    for (version, name, digest) in FROZEN {
        let m = all
            .iter()
            .find(|m| m.version == version)
            .unwrap_or_else(|| panic!("migration {version} is gone"));
        assert_eq!(m.name, name, "migration {version} was renamed");
        assert_eq!(
            m.checksum(),
            digest,
            "migration {version} ({name}) was edited"
        );
    }
}

#[test]
fn the_set_holds_exactly_the_frozen_migrations() {
    // A new migration is added here deliberately, with its digest, in the PR
    // that adds it. Forgetting to is the failure this assertion names.
    let set = schema::migrations().expect("set");
    let expected: Vec<u64> = FROZEN.iter().map(|(v, _, _)| *v).collect();
    assert_eq!(set.versions(), expected);
}

#[test]
fn no_migration_carries_a_nul_byte_or_a_second_statement() {
    // The pin gate refuses both (ADR-1099): a NUL is not text the lexer
    // reads, and a `;` splits a second statement.
    let set = schema::migrations().expect("set");
    for m in set.pending_after(0) {
        assert!(
            !m.sql.contains('\0'),
            "migration {} has a NUL byte",
            m.version
        );
        assert!(!m.sql.contains(';'), "migration {} has a `;`", m.version);
    }
}
