//! The three verbs on the one `heat_lease` row (heatdb/v1, yaadgaar #1192).
//!
//! Each verb is one transaction (D5) with one compare-and-set statement on the
//! row. Time is heat-db's: every expiry is `UTC_TIMESTAMP(6)` plus the TTL, so
//! two replicas with different clocks cannot both hold the lease.
//!
//! - **AcquireLease** succeeds when no holder is recorded, the expiry has
//!   passed, or the holder is the caller (a repeat extends). The first acquire
//!   on an empty table creates the row in the same statement.
//! - **RenewLease** succeeds only for the holder, and only before the expiry.
//!   An expired lease is lost, even when nobody else has taken it.
//! - **ReleaseLease** succeeds for the holder, expired or not, and clears the
//!   holder and the expiry. A release on a FREE row writes NOTHING, the
//!   reported date included (yaadgaar #1211 item 2): it is a retry after a lost
//!   answer, and heat-db cannot tell whose pass that date was. The recorded
//!   date never moves back.

pub mod check;

use prost_types::Timestamp;
use sqlx::MySqlConnection;
use tonic::Status;
use yadgar_dial::Deadline;

use crate::pb::yadgar::heatdb::v1::*;
use crate::retry::{Fail, Retry};
use crate::service::HeatDb;
use crate::txn;

/// Take the row, or take it again, in ONE statement.
///
/// The `holder` assignment runs first and reads only the row's old values.
/// MariaDB evaluates `ON DUPLICATE KEY UPDATE` assignments left to right, and
/// a later one sees the earlier one's result, so `expires_at` then moves only
/// when `holder` is now the caller: when the caller acquired. Written the
/// other way round, an unexpired holder's expiry would move for a caller who
/// was refused.
const ACQUIRE: &str = "INSERT INTO heat_lease (id, holder, expires_at) \
     VALUES (1, ?, TIMESTAMPADD(SECOND, ?, UTC_TIMESTAMP(6))) \
     ON DUPLICATE KEY UPDATE \
     holder = IF(holder IS NULL OR expires_at <= UTC_TIMESTAMP(6) OR holder = VALUES(holder), \
                 VALUES(holder), holder), \
     expires_at = IF(holder = VALUES(holder), VALUES(expires_at), expires_at)";

/// Extend the caller's unexpired lease. Strictly `>`: at the expiry instant
/// the lease is already lost.
const RENEW: &str = "UPDATE heat_lease \
     SET expires_at = TIMESTAMPADD(SECOND, ?, UTC_TIMESTAMP(6)) \
     WHERE id = 1 AND holder = ? AND expires_at > UTC_TIMESTAMP(6)";

/// Clear the caller's lease and record a reported date, never an earlier one.
/// `GREATEST` with a NULL is NULL in MariaDB, so the old date is coalesced.
const RELEASE: &str = "UPDATE heat_lease \
     SET holder = NULL, expires_at = NULL, \
         last_completed_date = IF(? IS NULL, last_completed_date, \
             GREATEST(COALESCE(last_completed_date, CAST(? AS DATE)), CAST(? AS DATE))) \
     WHERE id = 1 AND holder = ?";

/// The row as a verb answers it: the holder, the expiry in microseconds since
/// the Unix epoch (arithmetic on the `DATETIME`, so the session time zone
/// plays no part), and the last completed date as `YYYY-MM-DD`.
const READ: &str = "SELECT holder, \
     TIMESTAMPDIFF(MICROSECOND, '1970-01-01 00:00:00', expires_at), \
     CAST(last_completed_date AS CHAR) \
     FROM heat_lease WHERE id = 1";

type Row = (Option<String>, Option<i64>, Option<String>);

impl HeatDb {
    pub async fn acquire(
        &self,
        req: AcquireLeaseRequest,
        deadline: Deadline,
    ) -> Result<AcquireLeaseResponse, Status> {
        check::holder(&req.holder)?;
        check::ttl(req.ttl_seconds)?;
        let mut held = txn::acquire(&self.pool, deadline).await?;
        let mut retry = Retry::new(deadline);
        let (expires_at, last_completed_date) = loop {
            match acquire_once(&mut held, &req).await {
                Ok(answer) => break answer,
                Err(fail) => retry.settle(fail)?,
            }
        };
        Ok(AcquireLeaseResponse {
            expires_at,
            last_completed_date,
        })
    }

    pub async fn renew(
        &self,
        req: RenewLeaseRequest,
        deadline: Deadline,
    ) -> Result<RenewLeaseResponse, Status> {
        check::holder(&req.holder)?;
        check::ttl(req.ttl_seconds)?;
        let mut held = txn::acquire(&self.pool, deadline).await?;
        let mut retry = Retry::new(deadline);
        let (expires_at, last_completed_date) = loop {
            match renew_once(&mut held, &req).await {
                Ok(answer) => break answer,
                Err(fail) => retry.settle(fail)?,
            }
        };
        Ok(RenewLeaseResponse {
            expires_at,
            last_completed_date,
        })
    }

    pub async fn release(
        &self,
        req: ReleaseLeaseRequest,
        deadline: Deadline,
    ) -> Result<ReleaseLeaseResponse, Status> {
        check::holder(&req.holder)?;
        let date = check::completed_date(&req.completed_date)?;
        let mut held = txn::acquire(&self.pool, deadline).await?;
        let mut retry = Retry::new(deadline);
        while let Err(fail) = release_once(&mut held, &req.holder, date).await {
            retry.settle(fail)?;
        }
        Ok(ReleaseLeaseResponse {})
    }
}

/// What Acquire and Renew answer: the expiry and the last completed date.
type Answer = (Option<Timestamp>, String);

async fn acquire_once(held: &mut txn::Held, req: &AcquireLeaseRequest) -> Result<Answer, Fail> {
    let mut tx = held.begin_read_committed().await?;
    sqlx::query(ACQUIRE)
        .bind(&req.holder)
        .bind(req.ttl_seconds)
        .execute(&mut *tx)
        .await?;
    let row = read(&mut tx).await?;
    if row.0.as_deref() != Some(req.holder.as_str()) {
        tx.rollback().await?;
        return Err(Status::failed_precondition(
            "another holder has an unexpired lease; try again later",
        )
        .into());
    }
    tx.commit().await?;
    Ok(answer(row))
}

async fn renew_once(held: &mut txn::Held, req: &RenewLeaseRequest) -> Result<Answer, Fail> {
    let mut tx = held.begin_read_committed().await?;
    let renewed = sqlx::query(RENEW)
        .bind(req.ttl_seconds)
        .bind(&req.holder)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    let row = read(&mut tx).await?;
    if renewed != 1 {
        tx.rollback().await?;
        let why = if row.0.as_deref() == Some(req.holder.as_str()) {
            "the lease expired, so it is lost; call AcquireLease again"
        } else {
            "the caller does not hold the lease; it has lost it and stops"
        };
        return Err(Status::failed_precondition(why).into());
    }
    tx.commit().await?;
    Ok(answer(row))
}

async fn release_once(held: &mut txn::Held, holder: &str, date: Option<&str>) -> Result<(), Fail> {
    let mut tx = held.begin_read_committed().await?;
    let recorded: Option<Option<String>> =
        sqlx::query_scalar("SELECT holder FROM heat_lease WHERE id = 1 FOR UPDATE")
            .fetch_optional(&mut *tx)
            .await?;
    match recorded.flatten() {
        // A free row, or no row yet: nothing to release and nothing recorded.
        None => {
            tx.rollback().await?;
            Ok(())
        }
        Some(current) if current == holder => {
            sqlx::query(RELEASE)
                .bind(date)
                .bind(date)
                .bind(date)
                .bind(holder)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            Ok(())
        }
        Some(_) => {
            tx.rollback().await?;
            Err(Status::failed_precondition(
                "another holder holds the lease; nothing changed and the date is not recorded",
            )
            .into())
        }
    }
}

async fn read(conn: &mut MySqlConnection) -> Result<Row, sqlx::Error> {
    Ok(sqlx::query_as::<_, Row>(READ)
        .fetch_optional(&mut *conn)
        .await?
        .unwrap_or((None, None, None)))
}

fn answer((_, micros, date): Row) -> Answer {
    let expires_at = micros.map(|us| Timestamp {
        seconds: us.div_euclid(1_000_000),
        nanos: (us.rem_euclid(1_000_000) * 1_000) as i32,
    });
    (expires_at, date.unwrap_or_default())
}
