//! How an engine error becomes a status (ADR-1616).
//!
//! The rule for every `-db`: a deadlock (MariaDB 1213) runs the whole
//! transaction again, at most three times (`crate::retry`), then answers
//! `UNAVAILABLE`. A lock wait timeout (1205) answers `UNAVAILABLE` with no
//! retry. A pool with no free connection answers `UNAVAILABLE` too. heat
//! treats `UNAVAILABLE` as "the lease is not held" and tries again on its next
//! tick (the heatdb/v1 header).

use tonic::Status;

/// An engine error is never returned to the caller verbatim: it carries table
/// names, column names and sometimes values. Logged here, generic on the wire.
pub fn internal(e: sqlx::Error) -> Status {
    if matches!(e, sqlx::Error::PoolTimedOut) {
        tracing::warn!(error = %e, "heat-db pool exhausted; the caller may retry");
        return Status::unavailable("no connection was free in time — retry");
    }
    if deadlocked(&e) || lock_wait_timeout(&e) {
        tracing::warn!(error = %e, "heat-db lock contention; the caller may retry");
        return Status::unavailable("the lease row was contended — retry");
    }
    tracing::error!(error = %e, "heat-db engine error");
    Status::internal("storage error")
}

/// MariaDB's error number for `e`, when `e` is an engine error.
fn number(e: &sqlx::Error) -> Option<u16> {
    e.as_database_error()?
        .try_downcast_ref::<sqlx::mysql::MySqlDatabaseError>()
        .map(|e| e.number())
}

/// Whether `e` is a deadlock the engine broke by rolling this transaction
/// back (MariaDB 1213, SQLSTATE 40001), so the whole transaction may run again.
pub fn deadlocked(e: &sqlx::Error) -> bool {
    let sqlstate = e
        .as_database_error()
        .and_then(|db| db.code().map(|c| c.into_owned()));
    sqlstate.as_deref() == Some("40001") || number(e) == Some(1213)
}

/// 1205, ER_LOCK_WAIT_TIMEOUT (SQLSTATE HY000). Not retried (ADR-1616).
fn lock_wait_timeout(e: &sqlx::Error) -> bool {
    number(e) == Some(1205)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A database error with a chosen SQLSTATE, for the classifier. MariaDB
    /// reports 1213 with SQLSTATE 40001.
    #[derive(Debug)]
    struct Engine(&'static str);
    impl std::fmt::Display for Engine {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(self.0)
        }
    }
    impl std::error::Error for Engine {}
    impl sqlx::error::DatabaseError for Engine {
        fn message(&self) -> &str {
            self.0
        }
        fn code(&self) -> Option<std::borrow::Cow<'_, str>> {
            Some(self.0.into())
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

    #[test]
    fn a_deadlock_is_retryable_and_answers_unavailable_when_mapped() {
        let e = sqlx::Error::Database(Box::new(Engine("40001")));
        assert!(deadlocked(&e));
        assert_eq!(internal(e).code(), tonic::Code::Unavailable);
    }

    #[test]
    fn another_sqlstate_is_no_deadlock() {
        let e = sqlx::Error::Database(Box::new(Engine("23000")));
        assert!(!deadlocked(&e));
        assert_eq!(internal(e).code(), tonic::Code::Internal);
    }

    #[test]
    fn a_pool_timeout_is_unavailable() {
        assert_eq!(
            internal(sqlx::Error::PoolTimedOut).code(),
            tonic::Code::Unavailable
        );
    }

    #[test]
    fn any_other_error_is_an_opaque_internal_and_no_deadlock() {
        let e = sqlx::Error::RowNotFound;
        assert!(!deadlocked(&e));
        let status = internal(e);
        assert_eq!(status.code(), tonic::Code::Internal);
        assert_eq!(status.message(), "storage error");
    }
}
