//! `heat-db` — the only writer of heat's store (D4, ADR-1720, ADR-1842).
//!
//! The store is one `heat_lease` row: the holder, the expiry and the last
//! completed date. heat runs two replicas, and the row says which one acts
//! (ADR-1722 BGQ9). Only heat reaches this module (ADR-0610): every verb admits
//! the client leaf `heat-caller` and no other (`service::HEAT_CALLER`).
//!
//! One call is one transaction (D5). The expiry comes from this module's own
//! clock, never from the caller.

#![forbid(unsafe_code)]

pub mod boot;
pub mod lease;
pub mod retry;
pub mod rotate;
pub mod schema;
pub mod service;
pub mod status;
pub mod txn;

/// Generated from the vendored contract (D16, D70).
///
/// The module tree MIRRORS the protobuf package path, as the generated code
/// expects.
pub mod pb {
    pub mod yadgar {
        pub mod heatdb {
            pub mod v1 {
                tonic::include_proto!("yadgar.heatdb.v1");
            }
        }
    }
}
