//! When a deadlocked transaction runs again, and when it gives up (ADR-1616).
//!
//! The engine broke the deadlock by rolling this transaction back, so the
//! whole transaction may run again. It does so at most [`DEADLOCK_RETRIES`]
//! times, and never once the caller's remaining time is at or below
//! [`DEADLINE_MARGIN`]: a retry that cannot finish before the caller gives up
//! only holds the row lock another caller is waiting for (ADR-1019). Either
//! way the answer is `UNAVAILABLE`.
//!
//! One row and one lock per verb make a deadlock unlikely here. The rule
//! applies anyway, so a client meets the same codes from every `-db`.

use tonic::Status;
use yadgar_dial::{Deadline, DEADLINE_MARGIN};

use crate::status::{deadlocked, internal};

/// How many times a deadlocked transaction runs again before the call answers
/// `UNAVAILABLE`.
pub const DEADLOCK_RETRIES: u32 = 3; // ADR-0569-EXCEPTION(CB): a ruled contract bound (ADR-1616), not a deployment knob.

/// Why one attempt of a verb's transaction ended without an answer.
#[derive(Debug)]
pub enum Fail {
    /// A final answer: a refusal, or a status the connection step produced.
    Status(Status),
    /// An engine error, classified by [`Retry::settle`].
    Db(sqlx::Error),
}

impl From<Status> for Fail {
    fn from(s: Status) -> Self {
        Fail::Status(s)
    }
}

impl From<sqlx::Error> for Fail {
    fn from(e: sqlx::Error) -> Self {
        Fail::Db(e)
    }
}

/// The retry budget of one call.
#[derive(Debug)]
pub struct Retry {
    deadline: Deadline,
    retries: u32,
}

impl Retry {
    pub fn new(deadline: Deadline) -> Self {
        Self {
            deadline,
            retries: 0,
        }
    }

    /// The retries taken so far.
    pub fn taken(&self) -> u32 {
        self.retries
    }

    /// The attempt just failed with `fail`. `Ok` means run the transaction
    /// again; `Err` is the call's answer.
    pub fn settle(&mut self, fail: Fail) -> Result<(), Status> {
        match fail {
            Fail::Status(s) => Err(s),
            Fail::Db(e) if deadlocked(&e) => self.again(&e),
            Fail::Db(e) => Err(internal(e)),
        }
    }

    /// The attempt just failed with the deadlock `e`.
    fn again(&mut self, e: &sqlx::Error) -> Result<(), Status> {
        let short = self
            .deadline
            .remaining()
            .is_some_and(|left| left <= DEADLINE_MARGIN);
        if self.retries >= DEADLOCK_RETRIES || short {
            tracing::warn!(error = %e, retries = self.retries, short, "heat-db lease transaction deadlocked; giving up");
            return Err(Status::unavailable(
                "the lease row was contended and the transaction deadlocked — retry",
            ));
        }
        self.retries += 1;
        tracing::info!(
            retries = self.retries,
            "heat-db lease transaction deadlocked; running it again"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// MariaDB reports 1213 with SQLSTATE 40001; `deadlocked` reads either.
    #[derive(Debug)]
    struct Deadlock;
    impl std::fmt::Display for Deadlock {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("Deadlock found when trying to get lock")
        }
    }
    impl std::error::Error for Deadlock {}
    impl sqlx::error::DatabaseError for Deadlock {
        fn message(&self) -> &str {
            "Deadlock found when trying to get lock"
        }
        fn code(&self) -> Option<std::borrow::Cow<'_, str>> {
            Some("40001".into())
        }
        fn as_error(&self) -> &(dyn std::error::Error + Send + Sync + 'static) {
            self
        }
        fn as_error_mut(&mut self) -> &mut (dyn std::error::Error + Send + Sync + 'static) {
            self
        }
        fn into_error(self: Box<Self>) -> Box<dyn std::error::Error + Send + Sync + 'static> {
            self
        }
        fn kind(&self) -> sqlx::error::ErrorKind {
            sqlx::error::ErrorKind::Other
        }
    }

    fn deadlock() -> Fail {
        Fail::Db(sqlx::Error::Database(Box::new(Deadlock)))
    }

    #[test]
    fn three_retries_then_unavailable() {
        let mut retry = Retry::new(Deadline::none());
        for n in 1..=DEADLOCK_RETRIES {
            retry.settle(deadlock()).expect("a retry is left");
            assert_eq!(retry.taken(), n);
        }
        let err = retry.settle(deadlock()).expect_err("the budget is spent");
        assert_eq!(err.code(), tonic::Code::Unavailable);
        assert_eq!(retry.taken(), DEADLOCK_RETRIES);
    }

    #[test]
    fn a_caller_with_time_to_spare_is_retried() {
        let mut retry = Retry::new(Deadline::after(Duration::from_secs(10)));
        retry.settle(deadlock()).expect("ten seconds left");
    }

    #[test]
    fn under_the_margin_it_gives_up_at_once() {
        let mut retry = Retry::new(Deadline::after(DEADLINE_MARGIN / 2));
        let err = retry
            .settle(deadlock())
            .expect_err("no time for another attempt");
        assert_eq!(err.code(), tonic::Code::Unavailable);
        assert_eq!(retry.taken(), 0);
    }

    #[test]
    fn a_refusal_is_final_and_not_retried() {
        let mut retry = Retry::new(Deadline::none());
        let err = retry
            .settle(Fail::Status(Status::failed_precondition("held")))
            .expect_err("a refusal is the answer");
        assert_eq!(err.code(), tonic::Code::FailedPrecondition);
        assert_eq!(retry.taken(), 0);
    }

    #[test]
    fn another_engine_error_is_final() {
        let mut retry = Retry::new(Deadline::none());
        let err = retry
            .settle(Fail::Db(sqlx::Error::RowNotFound))
            .expect_err("not a deadlock");
        assert_eq!(err.code(), tonic::Code::Internal);
    }
}
