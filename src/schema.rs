//! This module's migrations. `yadgar-store` runs them; it never holds them (D7).
//!
//! Migrations are APPENDED, never edited. Every one of them runs against a live
//! database, and a store that has applied version 1 never applies it again. So
//! a correction to an old migration reaches only new installations.
//!
//! One function each rather than one list of literals: a migration is an
//! independent, immutable unit, and a name puts its reasoning next to its SQL.
//!
//! `tests/migrations_frozen.rs` holds each shipped migration's name and the
//! literal digest of its SQL. `tests/migration.rs` checks the shape the
//! migrations leave.
//!
//! **ONE STATEMENT PER MIGRATION, EACH IN A CLASS THE PIN GATE ADMITS**
//! (ADR-1099): a `CREATE TABLE` with no `SELECT` or `LIKE`, written as one
//! string literal. So migration 1 creates the table and inserts no row. The
//! single row is created by the first `AcquireLease` (`src/lease.rs`).

use yadgar_store::migrate::{Migration, MigrationError, MigrationSet};

pub fn migrations() -> Result<MigrationSet, MigrationError> {
    MigrationSet::new(all())
}

fn all() -> Vec<Migration> {
    vec![create_heat_lease()]
}

/// heat's single-runner lease (ADR-1722 BGQ9, ADR-1842): at most one row.
///
/// - `id` is always 1. The CHECK keeps the table to one row.
/// - `holder` is the replica that holds the lease, NULL when free. heat-db
///   refuses a holder over 128 BYTES before it reaches the column, which
///   counts characters. `utf8mb4_nopad_bin`, because `utf8mb4_bin` is PAD
///   SPACE on MariaDB 11.8: under it `a` and `a ` compare equal, and two
///   replicas could share one lease (yaadgaar #1107).
/// - `expires_at` is UTC on heat-db's clock (`UTC_TIMESTAMP(6)`, never
///   `NOW(6)`, which follows the session time zone). NULL exactly when
///   `holder` is NULL.
/// - `last_completed_date` is the UTC date of the last pass a holder reported
///   with `ReleaseLease`. It never moves back.
fn create_heat_lease() -> Migration {
    Migration {
        version: 1,
        name: "create_heat_lease".into(),
        sql: r#"CREATE TABLE heat_lease (
    id TINYINT UNSIGNED NOT NULL,
    holder VARCHAR(128) CHARACTER SET utf8mb4 COLLATE utf8mb4_nopad_bin NULL,
    expires_at DATETIME(6) NULL,
    last_completed_date DATE NULL,
    PRIMARY KEY (id),
    CONSTRAINT heat_lease_one_row CHECK (id = 1),
    CONSTRAINT heat_lease_holder_expiry CHECK ((holder IS NULL) = (expires_at IS NULL))
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_nopad_bin"#
            .into(),
    }
}
