//! `HeatDbService`: the RPC surface, the caller gate and the instrumentation.
//!
//! What a handler does HERE is read the caller's deadline and leaf, start a
//! `Call`, admit the caller, hand off to `crate::lease`, and record what came
//! back (D67).

use sqlx::MySqlPool;
use tonic::{Request, Response, Status};
use yadgar_dial::Deadline;
use yadgar_lifecycle::serve_tls::caller_common_name;
use yadgar_telemetry::estimator::Class;
use yadgar_telemetry::grpc::status_name;
use yadgar_telemetry::observe::{Call, Outcome};
use yadgar_telemetry::pb::yadgar::telemetry::v1::Kind;

use crate::pb::yadgar::heatdb::v1::heat_db_service_server::HeatDbService;
use crate::pb::yadgar::heatdb::v1::*;

/// This service's name, on every telemetry record and on the rotation watcher's
/// gauges. ONE spelling, because a dashboard selects on it.
pub const SERVICE: &str = "heat-db";

/// The ONE caller every verb admits: heat's client leaf (the background plan,
/// "The caller"). `platform` issues every client leaf with
/// `commonName: <module>-caller`.
pub const HEAT_CALLER: &str = "heat-caller";

pub struct HeatDb {
    pub(crate) pool: MySqlPool,
}

impl HeatDb {
    pub fn new(pool: MySqlPool) -> Self {
        Self { pool }
    }

    /// The pool every RPC runs its one transaction on (D5).
    pub fn pool(&self) -> &MySqlPool {
        &self.pool
    }
}

/// Admit `heat-caller` only, EXACTLY, as project-db admits `project-caller`.
///
/// mTLS says "one of ours", not "which one": every module's leaf verifies
/// against the same authority, so verification alone admits nobody here. A
/// call with no verified leaf (`clientAuth: off`, or a direct call) is refused.
pub fn admit(caller: Option<&str>) -> Result<(), Status> {
    if caller == Some(HEAT_CALLER) {
        return Ok(());
    }
    Err(Status::permission_denied(format!(
        "HeatDbService is callable by heat only (ADR-0610): the client certificate must \
         name {HEAT_CALLER:?}, and this one names {}. Every module's leaf verifies against \
         the same authority, so verification alone admits nobody here",
        caller.map_or_else(|| "no caller".to_string(), |c| format!("{c:?}"))
    )))
}

/// What every handler records. The lease carries no Scope (heatdb/v1 header),
/// so the record carries an empty one: telemetry must never be the thing that
/// fails a request (D67).
fn envelope<T: prost::Message + std::fmt::Debug>(response: &T) -> Outcome {
    Outcome {
        status: "OK",
        payload: format!("{response:?}"),
        encoded_bytes: Some(prost::Message::encoded_len(response) as u64),
        class: Class::Envelope,
        rows: 1,
        ..Default::default()
    }
}

fn no_scope() -> yadgar_telemetry::observe::Scope {
    yadgar_telemetry::observe::Scope {
        request_id: String::new(),
        instance_id: String::new(),
        user_id: String::new(),
        project_id: String::new(),
    }
}

#[tonic::async_trait]
impl HeatDbService for HeatDb {
    async fn acquire_lease(
        &self,
        request: Request<AcquireLeaseRequest>,
    ) -> Result<Response<AcquireLeaseResponse>, Status> {
        let deadline = Deadline::of(&request);
        let caller = caller_common_name(&request);
        let req = request.into_inner();
        let call = Call::start(SERVICE, "AcquireLease", Kind::Write, no_scope());
        call.run(
            async move {
                admit(caller.as_deref())?;
                self.acquire(req, deadline).await
            },
            envelope,
            status_name,
        )
        .await
        .map(Response::new)
    }

    async fn renew_lease(
        &self,
        request: Request<RenewLeaseRequest>,
    ) -> Result<Response<RenewLeaseResponse>, Status> {
        let deadline = Deadline::of(&request);
        let caller = caller_common_name(&request);
        let req = request.into_inner();
        let call = Call::start(SERVICE, "RenewLease", Kind::Write, no_scope());
        call.run(
            async move {
                admit(caller.as_deref())?;
                self.renew(req, deadline).await
            },
            envelope,
            status_name,
        )
        .await
        .map(Response::new)
    }

    async fn release_lease(
        &self,
        request: Request<ReleaseLeaseRequest>,
    ) -> Result<Response<ReleaseLeaseResponse>, Status> {
        let deadline = Deadline::of(&request);
        let caller = caller_common_name(&request);
        let req = request.into_inner();
        let call = Call::start(SERVICE, "ReleaseLease", Kind::Write, no_scope());
        call.run(
            async move {
                admit(caller.as_deref())?;
                self.release(req, deadline).await
            },
            envelope,
            status_name,
        )
        .await
        .map(Response::new)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heat_caller_is_admitted() {
        admit(Some("heat-caller")).expect("heat's leaf");
    }

    #[test]
    fn any_other_leaf_or_none_is_refused_naming_heat_caller() {
        for caller in [
            None,
            Some("memory-caller"),
            Some("Heat-Caller"),
            Some("heat-caller "),
        ] {
            let err = admit(caller).expect_err("not heat's leaf");
            assert_eq!(err.code(), tonic::Code::PermissionDenied, "{caller:?}");
            assert!(
                err.message().contains("\"heat-caller\""),
                "{}",
                err.message()
            );
        }
    }
}
