//! The lease semantics against a real MariaDB 11.8 (stage HD, criterion 3;
//! heatdb/v1; yaadgaar #1192 and #1211 item 2).
//!
//! The handlers' caller gate is `service::admit`, tested in `src/service.rs`.
//! These tests call the verbs behind it, so they need no client certificate.
//! The minimum TTL is 30 seconds, so a test that needs an expired lease moves
//! `expires_at` into the past by hand.

mod support;

use std::sync::Arc;

use sqlx::MySqlPool;
use support::World;
use tonic::Code;
use yadgar_dial::Deadline;
use yadgar_heat_db::pb::yadgar::heatdb::v1::*;
use yadgar_heat_db::service::HeatDb;

const TTL: i32 = 60;

async fn acquire(db: &HeatDb, holder: &str) -> Result<AcquireLeaseResponse, tonic::Status> {
    let req = AcquireLeaseRequest {
        holder: holder.into(),
        ttl_seconds: TTL,
    };
    db.acquire(req, Deadline::none()).await
}

async fn renew(db: &HeatDb, holder: &str) -> Result<RenewLeaseResponse, tonic::Status> {
    let req = RenewLeaseRequest {
        holder: holder.into(),
        ttl_seconds: TTL,
    };
    db.renew(req, Deadline::none()).await
}

async fn release(db: &HeatDb, holder: &str, date: &str) -> Result<(), tonic::Status> {
    let req = ReleaseLeaseRequest {
        holder: holder.into(),
        completed_date: date.into(),
    };
    db.release(req, Deadline::none()).await.map(|_| ())
}

/// Move the recorded expiry `secs` seconds into the past.
async fn expire(pool: &MySqlPool, secs: i64) {
    sqlx::query(
        "UPDATE heat_lease SET expires_at = TIMESTAMPADD(SECOND, -?, UTC_TIMESTAMP(6)) WHERE id = 1",
    )
    .bind(secs)
    .execute(pool)
    .await
    .expect("expire");
}

/// The row as stored: holder, whether an expiry is set, the last date.
async fn row(pool: &MySqlPool) -> Option<(Option<String>, bool, Option<String>)> {
    sqlx::query_as::<_, (Option<String>, bool, Option<String>)>(
        "SELECT holder, expires_at IS NOT NULL, CAST(last_completed_date AS CHAR) \
         FROM heat_lease WHERE id = 1",
    )
    .fetch_optional(pool)
    .await
    .expect("row")
}

/// heat-db's clock, in microseconds since the epoch, as the verbs compute it.
async fn db_now_micros(pool: &MySqlPool) -> i64 {
    sqlx::query_scalar("SELECT TIMESTAMPDIFF(MICROSECOND, '1970-01-01 00:00:00', UTC_TIMESTAMP(6))")
        .fetch_one(pool)
        .await
        .expect("now")
}

fn micros(ts: &prost_types::Timestamp) -> i64 {
    ts.seconds * 1_000_000 + i64::from(ts.nanos) / 1_000
}

#[tokio::test]
async fn the_first_acquire_creates_the_row_and_the_expiry_is_heat_db_now_plus_ttl() {
    let w = World::fresh("heat_db_lease_first").await;
    assert_eq!(row(&w.pool).await, None, "migration 1 inserts no row");
    let before = db_now_micros(&w.pool).await;
    let got = acquire(&w.db, "a").await.expect("a free table");
    let after = db_now_micros(&w.pool).await;
    let expiry = micros(got.expires_at.as_ref().expect("an expiry"));
    let ttl = i64::from(TTL) * 1_000_000;
    assert!(
        (before + ttl..=after + ttl).contains(&expiry),
        "{before} + ttl <= {expiry} <= {after} + ttl"
    );
    assert_eq!(got.last_completed_date, "", "no pass reported yet");
    assert_eq!(row(&w.pool).await, Some((Some("a".into()), true, None)));
}

#[tokio::test]
async fn another_holder_is_refused_while_the_lease_is_unexpired() {
    let w = World::fresh("heat_db_lease_refused").await;
    let first = acquire(&w.db, "a").await.expect("a takes it");
    let err = acquire(&w.db, "b").await.expect_err("a holds it");
    assert_eq!(err.code(), Code::FailedPrecondition);
    assert!(!err.message().contains("\"a\""), "{}", err.message());
    // The refusal changed nothing: same holder, same expiry.
    let again = acquire(&w.db, "a").await.expect("a still holds it");
    assert!(
        micros(again.expires_at.as_ref().unwrap()) >= micros(first.expires_at.as_ref().unwrap())
    );
    let held: Option<String> = sqlx::query_scalar("SELECT holder FROM heat_lease")
        .fetch_one(&w.pool)
        .await
        .unwrap();
    assert_eq!(held.as_deref(), Some("a"));
}

#[tokio::test]
async fn a_refused_acquire_does_not_move_the_holders_expiry() {
    let w = World::fresh("heat_db_lease_no_move").await;
    acquire(&w.db, "a").await.expect("a takes it");
    let stored = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT TIMESTAMPDIFF(MICROSECOND, '1970-01-01 00:00:00', expires_at) FROM heat_lease",
        )
        .fetch_one(&w.pool)
        .await
        .unwrap()
    };
    let before = stored().await;
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    acquire(&w.db, "b").await.expect_err("a holds it");
    assert_eq!(stored().await, before);
}

#[tokio::test]
async fn an_expired_lease_is_taken_by_another_holder() {
    let w = World::fresh("heat_db_lease_takeover").await;
    acquire(&w.db, "a").await.expect("a takes it");
    expire(&w.pool, 1).await;
    acquire(&w.db, "b").await.expect("a's lease expired");
    assert_eq!(row(&w.pool).await.unwrap().0.as_deref(), Some("b"));
    let err = renew(&w.db, "a").await.expect_err("a lost it");
    assert_eq!(err.code(), Code::FailedPrecondition);
}

#[tokio::test]
async fn the_same_holder_acquires_again_and_extends() {
    let w = World::fresh("heat_db_lease_repeat").await;
    let first = acquire(&w.db, "a").await.expect("a takes it");
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let second = acquire(&w.db, "a").await.expect("a repeat extends");
    assert!(
        micros(second.expires_at.as_ref().unwrap()) > micros(first.expires_at.as_ref().unwrap())
    );
}

#[tokio::test]
async fn a_holder_differing_only_by_a_trailing_space_is_another_holder() {
    let w = World::fresh("heat_db_lease_pad").await;
    acquire(&w.db, "a").await.expect("a takes it");
    let err = acquire(&w.db, "a ")
        .await
        .expect_err("PAD SPACE would admit this");
    assert_eq!(err.code(), Code::FailedPrecondition);
    let err = renew(&w.db, "a ").await.expect_err("not the holder");
    assert_eq!(err.code(), Code::FailedPrecondition);
}

#[tokio::test]
async fn only_the_holder_renews_and_only_before_expiry() {
    let w = World::fresh("heat_db_lease_renew").await;
    let err = renew(&w.db, "a").await.expect_err("no row yet");
    assert_eq!(err.code(), Code::FailedPrecondition);

    let first = acquire(&w.db, "a").await.expect("a takes it");
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let renewed = renew(&w.db, "a").await.expect("a holds it");
    assert!(
        micros(renewed.expires_at.as_ref().unwrap()) > micros(first.expires_at.as_ref().unwrap())
    );

    let err = renew(&w.db, "b").await.expect_err("b does not hold it");
    assert_eq!(err.code(), Code::FailedPrecondition);

    expire(&w.pool, 1).await;
    let err = renew(&w.db, "a")
        .await
        .expect_err("an expired lease is lost");
    assert_eq!(err.code(), Code::FailedPrecondition);
    assert!(err.message().contains("expired"), "{}", err.message());
    acquire(&w.db, "a").await.expect("a may acquire again");
}

#[tokio::test]
async fn a_renew_once_the_expiry_is_reached_is_refused() {
    // The expiry set to heat-db's now: the renew's own now is later, so the
    // lease has expired. (The strict `>` at the exact instant is not
    // observable from a test without a controlled engine clock.)
    let w = World::fresh("heat_db_lease_boundary").await;
    acquire(&w.db, "a").await.expect("a takes it");
    expire(&w.pool, 0).await;
    let err = renew(&w.db, "a")
        .await
        .expect_err("an expired lease is lost");
    assert_eq!(err.code(), Code::FailedPrecondition);
}

#[tokio::test]
async fn only_the_holder_releases_expired_or_not() {
    let w = World::fresh("heat_db_lease_release").await;
    acquire(&w.db, "a").await.expect("a takes it");
    let err = release(&w.db, "b", "")
        .await
        .expect_err("b does not hold it");
    assert_eq!(err.code(), Code::FailedPrecondition);
    assert_eq!(row(&w.pool).await.unwrap().0.as_deref(), Some("a"));

    expire(&w.pool, 5).await;
    release(&w.db, "a", "")
        .await
        .expect("the holder releases an expired lease");
    assert_eq!(row(&w.pool).await, Some((None, false, None)));
    acquire(&w.db, "b").await.expect("free again");
}

#[tokio::test]
async fn another_holders_release_records_no_date() {
    let w = World::fresh("heat_db_lease_release_other").await;
    acquire(&w.db, "a").await.expect("a takes it");
    release(&w.db, "b", "2026-12-26")
        .await
        .expect_err("b does not hold it");
    assert_eq!(row(&w.pool).await.unwrap().2, None);
}

#[tokio::test]
async fn a_release_records_the_date_and_acquire_and_renew_return_it() {
    let w = World::fresh("heat_db_lease_date").await;
    acquire(&w.db, "a").await.expect("a takes it");
    release(&w.db, "a", "2026-12-26").await.expect("a releases");
    assert_eq!(row(&w.pool).await.unwrap().2.as_deref(), Some("2026-12-26"));
    let got = acquire(&w.db, "b").await.expect("free");
    assert_eq!(got.last_completed_date, "2026-12-26");
    let renewed = renew(&w.db, "b").await.expect("b holds it");
    assert_eq!(renewed.last_completed_date, "2026-12-26");
}

#[tokio::test]
async fn the_recorded_date_never_moves_back_and_an_empty_date_keeps_it() {
    let w = World::fresh("heat_db_lease_monotonic").await;
    acquire(&w.db, "a").await.unwrap();
    release(&w.db, "a", "2026-12-26").await.unwrap();
    acquire(&w.db, "a").await.unwrap();
    release(&w.db, "a", "2026-12-25")
        .await
        .expect("an earlier date is accepted");
    assert_eq!(row(&w.pool).await.unwrap().2.as_deref(), Some("2026-12-26"));
    acquire(&w.db, "a").await.unwrap();
    release(&w.db, "a", "").await.unwrap();
    assert_eq!(row(&w.pool).await.unwrap().2.as_deref(), Some("2026-12-26"));
    acquire(&w.db, "a").await.unwrap();
    release(&w.db, "a", "2026-12-27").await.unwrap();
    assert_eq!(row(&w.pool).await.unwrap().2.as_deref(), Some("2026-12-27"));
}

#[tokio::test]
async fn a_release_on_a_free_row_writes_nothing_not_even_the_date() {
    // yaadgaar #1211 item 2: a free row means no write at all.
    let w = World::fresh("heat_db_lease_free_release").await;
    release(&w.db, "a", "2026-12-26")
        .await
        .expect("no row: a harmless retry");
    assert_eq!(row(&w.pool).await, None, "no row is created");

    acquire(&w.db, "a").await.unwrap();
    release(&w.db, "a", "2026-12-20").await.unwrap();
    release(&w.db, "a", "2026-12-26")
        .await
        .expect("a retry after a lost answer");
    assert_eq!(
        row(&w.pool).await,
        Some((None, false, Some("2026-12-20".into())))
    );
}

#[tokio::test]
async fn invalid_arguments_are_refused_before_any_write() {
    let w = World::fresh("heat_db_lease_invalid").await;
    let long = "h".repeat(129);
    for holder in ["", long.as_str()] {
        let err = acquire(&w.db, holder).await.expect_err("bad holder");
        assert_eq!(err.code(), Code::InvalidArgument);
        assert_eq!(
            renew(&w.db, holder).await.unwrap_err().code(),
            Code::InvalidArgument
        );
        assert_eq!(
            release(&w.db, holder, "").await.unwrap_err().code(),
            Code::InvalidArgument
        );
    }
    for ttl_seconds in [29, 3601] {
        let req = AcquireLeaseRequest {
            holder: "a".into(),
            ttl_seconds,
        };
        let err =
            w.db.acquire(req, Deadline::none())
                .await
                .expect_err("bad ttl");
        assert_eq!(err.code(), Code::InvalidArgument);
    }
    let err = release(&w.db, "a", "2026-02-30")
        .await
        .expect_err("bad date");
    assert_eq!(err.code(), Code::InvalidArgument);
    assert_eq!(row(&w.pool).await, None);
}

#[tokio::test]
async fn of_many_concurrent_acquirers_exactly_one_holds_the_lease() {
    let w = World::with_pool_size("heat_db_lease_race", 8).await;
    let db = Arc::new(w.db);
    for round in 0..5 {
        sqlx::query("DELETE FROM heat_lease")
            .execute(&w.pool)
            .await
            .unwrap();
        let tasks: Vec<_> = (0..8)
            .map(|i| {
                let db = Arc::clone(&db);
                tokio::spawn(async move { acquire(&db, &format!("r{round}-{i}")).await })
            })
            .collect();
        let mut winners = Vec::new();
        for (i, t) in tasks.into_iter().enumerate() {
            match t.await.expect("task") {
                Ok(_) => winners.push(format!("r{round}-{i}")),
                Err(e) => assert_eq!(e.code(), Code::FailedPrecondition, "{e:?}"),
            }
        }
        assert_eq!(winners.len(), 1, "round {round}: {winners:?}");
        let held: Option<String> = sqlx::query_scalar("SELECT holder FROM heat_lease")
            .fetch_one(&w.pool)
            .await
            .unwrap();
        assert_eq!(held.as_ref(), winners.first(), "round {round}");
    }
}

#[tokio::test]
async fn of_concurrent_takeovers_of_an_expired_lease_exactly_one_wins() {
    let w = World::with_pool_size("heat_db_lease_race_expired", 8).await;
    let db = Arc::new(w.db);
    acquire(&db, "old").await.unwrap();
    expire(&w.pool, 1).await;
    let tasks: Vec<_> = (0..8)
        .map(|i| {
            let db = Arc::clone(&db);
            tokio::spawn(async move { acquire(&db, &format!("n{i}")).await.is_ok() })
        })
        .collect();
    let mut won = 0;
    for t in tasks {
        won += usize::from(t.await.expect("task"));
    }
    assert_eq!(won, 1);
}

/// yaadgaar 1444: a MariaDB 1020 (`ER_CHECKREAD`, a snapshot conflict) is a
/// deadlock for the ADR-1616 budget, through `yadgar-store`'s `classify`
/// (v0.9.3). A trigger raises it with `SIGNAL`, the way the engine's own 1020
/// reaches `classify`. The local map answered `INTERNAL`.
#[tokio::test]
async fn a_1020_from_the_engine_is_unavailable_after_the_retries() {
    let w = World::fresh("heat_db_lease_1020").await;
    sqlx::query(
        "CREATE TRIGGER heat_lease_1020 BEFORE INSERT ON heat_lease FOR EACH ROW \
         SIGNAL SQLSTATE 'HY000' SET MYSQL_ERRNO = 1020, MESSAGE_TEXT = 'Record has changed'",
    )
    .execute(&w.pool)
    .await
    .expect("trigger");
    let status = acquire(&w.db, "a")
        .await
        .expect_err("every attempt conflicts");
    assert_eq!(status.code(), Code::Unavailable, "{status:?}");
    assert!(row(&w.pool).await.is_none(), "nothing is written");
}
