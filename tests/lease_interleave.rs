//! A forced worst-order race on the one `heat_lease` row (yaadgaar #1270).
//!
//! `lease.rs` starts 8 tasks and hopes the scheduler interleaves them badly.
//! This test does not hope. A test-owned transaction holds the row lock
//! (`SELECT ... FOR UPDATE`). Six verbs then start and block on that one lock:
//! three Acquire compare-and-set statements, one Renew compare-and-set, and two
//! Release `SELECT ... FOR UPDATE` statements. The test waits until the engine
//! reports all six in `LOCK WAIT`. Only then does it commit the blocker, so the
//! engine grants the queued lock requests to every verb at the same moment, on
//! every run.
//!
//! Two things must hold:
//!
//! 1. Exactly one Acquire wins, and the row names that winner.
//! 2. `Innodb_deadlocks` does not move. The ADR-1616 retry runs a transaction
//!    again after error 1213, so a deadlock would not fail any verb. The
//!    engine counter is the only place it shows.

mod support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use sqlx::MySqlPool;
use support::World;
use tonic::Code;
use yadgar_dial::Deadline;
use yadgar_heat_db::pb::yadgar::heatdb::v1::*;

const TTL: i32 = 60;
const ROUNDS: usize = 20;
/// Three Acquire, one Renew, two Release.
const VERBS: i64 = 6;

async fn deadlocks(pool: &MySqlPool) -> i64 {
    let (_, value): (String, String) = sqlx::query_as("SHOW GLOBAL STATUS LIKE 'Innodb_deadlocks'")
        .fetch_one(pool)
        .await
        .expect("status");
    value.parse().expect("a number")
}

/// How many transactions the engine reports as waiting for a lock.
///
/// Read from `SHOW ENGINE INNODB STATUS`. MariaDB 11.8's
/// `information_schema.INNODB_TRX` and `INNODB_LOCK_WAITS` showed none of the
/// waiting transactions here, while this report lists every one.
async fn waiters(pool: &MySqlPool) -> i64 {
    let (_, _, status): (String, String, String) = sqlx::query_as("SHOW ENGINE INNODB STATUS")
        .fetch_one(pool)
        .await
        .expect("innodb status");
    status.matches("TRX HAS BEEN WAITING").count() as i64
}

async fn wait_for_waiters(pool: &MySqlPool, want: i64) {
    let start = Instant::now();
    loop {
        let got = waiters(pool).await;
        if got >= want {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "only {got} of {want} verbs reached the row lock"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn verbs_queued_on_one_row_lock_give_one_winner_and_no_deadlock() {
    let w = World::with_pool_size("heat_db_lease_interleave", 8).await;
    let db = Arc::new(w.db);
    let before = deadlocks(&w.pool).await;
    for round in 0..ROUNDS {
        // Even rounds: "old" holds an expired lease. Odd rounds: the row is free.
        sqlx::query("DELETE FROM heat_lease")
            .execute(&w.pool)
            .await
            .unwrap();
        db.acquire(
            AcquireLeaseRequest {
                holder: "old".into(),
                ttl_seconds: TTL,
            },
            Deadline::none(),
        )
        .await
        .expect("old takes it");
        if round % 2 == 0 {
            sqlx::query(
                "UPDATE heat_lease SET expires_at = TIMESTAMPADD(SECOND, -1, UTC_TIMESTAMP(6)) WHERE id = 1",
            )
            .execute(&w.pool)
            .await
            .unwrap();
        } else {
            db.release(
                ReleaseLeaseRequest {
                    holder: "old".into(),
                    completed_date: String::new(),
                },
                Deadline::none(),
            )
            .await
            .expect("old releases");
        }

        // The barrier: this transaction holds the row lock.
        let mut blocker = w.pool.begin().await.expect("begin");
        sqlx::query("SELECT holder FROM heat_lease WHERE id = 1 FOR UPDATE")
            .fetch_one(&mut *blocker)
            .await
            .expect("lock the row");

        let mut acquirers = Vec::new();
        for i in 0..3 {
            let db = Arc::clone(&db);
            acquirers.push(tokio::spawn(async move {
                db.acquire(
                    AcquireLeaseRequest {
                        holder: format!("a{i}"),
                        ttl_seconds: TTL,
                    },
                    Deadline::none(),
                )
                .await
            }));
        }
        let renew = {
            let db = Arc::clone(&db);
            tokio::spawn(async move {
                db.renew(
                    RenewLeaseRequest {
                        holder: "ghost".into(),
                        ttl_seconds: TTL,
                    },
                    Deadline::none(),
                )
                .await
                .map(|_| ())
            })
        };
        let mut releases = Vec::new();
        for holder in ["old", "ghost"] {
            let db = Arc::clone(&db);
            releases.push(tokio::spawn(async move {
                db.release(
                    ReleaseLeaseRequest {
                        holder: holder.into(),
                        completed_date: String::new(),
                    },
                    Deadline::none(),
                )
                .await
                .map(|_| ())
            }));
        }

        wait_for_waiters(&w.pool, VERBS).await;
        blocker.commit().await.expect("let the queue go");

        let mut winners = Vec::new();
        for (i, t) in acquirers.into_iter().enumerate() {
            match t.await.expect("task") {
                Ok(_) => winners.push(format!("a{i}")),
                Err(e) => assert_eq!(e.code(), Code::FailedPrecondition, "round {round}: {e:?}"),
            }
        }
        assert_eq!(winners.len(), 1, "round {round}: {winners:?}");
        let e = renew.await.expect("task").expect_err("ghost holds nothing");
        assert_eq!(e.code(), Code::FailedPrecondition, "round {round}: {e:?}");
        // A release on a free row succeeds and writes nothing. A release by a
        // non-holder is refused. Either way the winner keeps the row.
        for t in releases {
            if let Err(e) = t.await.expect("task") {
                assert_eq!(e.code(), Code::FailedPrecondition, "round {round}: {e:?}");
            }
        }
        let held: Option<String> = sqlx::query_scalar("SELECT holder FROM heat_lease WHERE id = 1")
            .fetch_one(&w.pool)
            .await
            .unwrap();
        assert_eq!(held.as_ref(), winners.first(), "round {round}");
    }
    assert_eq!(
        deadlocks(&w.pool).await,
        before,
        "Innodb_deadlocks moved: a verb deadlocked and the ADR-1616 retry hid it"
    );
}
