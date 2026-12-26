//! What the migrations leave in a fresh database (stage HD, criterion 2).

mod support;

use support::World;

#[tokio::test]
async fn a_fresh_database_has_one_table_heat_lease_with_its_three_columns() {
    let w = World::fresh("heat_db_migration_shape").await;
    assert_eq!(w.applied, 1, "migration 1 is the head");

    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name FROM information_schema.tables \
         WHERE table_schema = DATABASE() AND table_name NOT LIKE '%migration%' \
         ORDER BY table_name",
    )
    .fetch_all(&w.pool)
    .await
    .expect("tables");
    assert_eq!(tables, ["heat_lease"]);

    let columns: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT column_name, column_type, is_nullable FROM information_schema.columns \
         WHERE table_schema = DATABASE() AND table_name = 'heat_lease' \
         ORDER BY ordinal_position",
    )
    .fetch_all(&w.pool)
    .await
    .expect("columns");
    let columns: Vec<(&str, &str, &str)> = columns
        .iter()
        .map(|(n, t, null)| (n.as_str(), t.as_str(), null.as_str()))
        .collect();
    assert_eq!(
        columns,
        [
            ("id", "tinyint(3) unsigned", "NO"),
            ("holder", "varchar(128)", "YES"),
            ("expires_at", "datetime(6)", "YES"),
            ("last_completed_date", "date", "YES"),
        ]
    );
}

#[tokio::test]
async fn the_holder_compares_without_pad_space() {
    // `utf8mb4_bin` is PAD SPACE on MariaDB 11.8, so `a` and `a ` would be one
    // holder (yaadgaar #1107). The column must be NO PAD.
    let w = World::fresh("heat_db_migration_nopad").await;
    let collation: String = sqlx::query_scalar(
        "SELECT collation_name FROM information_schema.columns \
         WHERE table_schema = DATABASE() AND table_name = 'heat_lease' \
         AND column_name = 'holder'",
    )
    .fetch_one(&w.pool)
    .await
    .expect("collation");
    assert_eq!(collation, "utf8mb4_nopad_bin");
}

#[tokio::test]
async fn the_table_refuses_a_second_row_and_a_holder_without_expiry() {
    let w = World::fresh("heat_db_migration_checks").await;
    for bad in [
        "INSERT INTO heat_lease (id) VALUES (2)",
        "INSERT INTO heat_lease (id, holder) VALUES (1, 'a')",
        "INSERT INTO heat_lease (id, expires_at) VALUES (1, UTC_TIMESTAMP(6))",
    ] {
        assert!(
            sqlx::query(bad).execute(&w.pool).await.is_err(),
            "accepted: {bad}"
        );
    }
}
