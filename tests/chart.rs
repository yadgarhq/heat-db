//! What the chart renders for heat-db (stage HD, criteria 4 and 5).
//!
//! - The ingress policy admits heat's pods only (`app: heat`), on 50051, and
//!   has no egress rule. The verbs admit heat's leaf only (`heat-caller`,
//!   `service::admit`); this is the network half of the same rule.
//! - With `database.create`, the chart renders the MariaDB custom resource for
//!   the store, as the other `-db` charts do.
//! - A value out of range fails the render, naming the key.
//!
//! These tests run the real `helm template` and read the RENDERED objects. A
//! missing `helm` fails them, naming helm (ADR-0650): they never skip.

use std::path::PathBuf;
use std::process::Command;

fn chart_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("chart")
}

/// The CRD-backed group `database.create` needs. helm fills
/// `.Capabilities.APIVersions` with CRD groups only from a live cluster, so an
/// offline render states it (the chart's render check says the same).
const MARIADB_API: &str = "k8s.mariadb.com/v1alpha1";

/// `helm template` with the chart's own CI override and `sets`: `Ok(stdout)`
/// or `Err(stderr)`.
fn render(sets: &[&str]) -> Result<String, String> {
    let chart = chart_dir();
    let mut cmd = Command::new("helm");
    cmd.arg("template").arg("heat-db").arg(&chart);
    cmd.arg("-f").arg(chart.join("ci/values.yaml"));
    cmd.arg("--api-versions").arg(MARIADB_API);
    for s in sets {
        cmd.arg("--set").arg(s);
    }
    let out = cmd
        .output()
        .unwrap_or_else(|e| panic!("helm must be on PATH for the chart tests (ADR-0650): {e}"));
    if out.status.success() {
        Ok(String::from_utf8(out.stdout).expect("utf-8 render"))
    } else {
        Err(String::from_utf8_lossy(&out.stderr).into_owned())
    }
}

/// The rendered documents whose `kind:` line is `kind`.
fn docs<'a>(render: &'a str, kind: &str) -> Vec<&'a str> {
    let line = format!("\nkind: {kind}\n");
    render
        .split("\n---")
        .filter(|d| format!("\n{d}\n").contains(&line))
        .collect()
}

/// The non-comment lines of a document, trimmed.
fn lines(doc: &str) -> Vec<&str> {
    doc.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect()
}

#[test]
fn the_ingress_policy_admits_heat_only_and_has_no_egress_rule() {
    let out = render(&["networkPolicy.enabled=true"]).expect("render");
    let policies = docs(&out, "NetworkPolicy");
    assert_eq!(policies.len(), 1, "one policy: {policies:?}");
    let body = lines(policies[0]);

    let types_at = body
        .iter()
        .position(|l| *l == "policyTypes:")
        .expect("policyTypes");
    assert_eq!(body[types_at + 1], "- Ingress");
    assert_ne!(body.get(types_at + 2), Some(&"- Egress"));
    assert!(!body.iter().any(|l| l.starts_with("egress")), "{body:?}");

    // Every pod selector after `from:` names heat, and there is one.
    let from_at = body.iter().position(|l| *l == "from:").expect("from");
    let callers: Vec<&&str> = body[from_at..]
        .iter()
        .filter(|l| l.starts_with("app:"))
        .collect();
    assert_eq!(callers, [&"app: heat"], "{body:?}");
    assert!(body.contains(&"port: 50051"), "{body:?}");
}

#[test]
fn the_policy_ships_heat_as_its_only_client() {
    let values = std::fs::read_to_string(chart_dir().join("values.yaml")).expect("values");
    let clients: Vec<&str> = values
        .lines()
        .filter(|l| l.trim_start().starts_with("clients:"))
        .collect();
    assert_eq!(clients, ["  clients: [heat]"]);
}

#[test]
fn the_chart_renders_the_mariadb_resource_for_the_store() {
    let out = render(&["database.create=true"]).expect("render");
    let engines = docs(&out, "MariaDB");
    assert_eq!(engines.len(), 1, "one MariaDB CR");
    let body = lines(engines[0]);
    assert!(body.contains(&"name: \"heat-db-mariadb\""), "{body:?}");
    assert!(body.contains(&"database: \"heat\""), "{body:?}");

    let default = render(&[]).expect("render");
    assert!(
        docs(&default, "MariaDB").is_empty(),
        "off by default (CRD-backed)"
    );
    assert!(
        default.contains("\nkind: Deployment\n"),
        "the default render is real, not empty"
    );
}

#[test]
fn a_value_out_of_range_fails_the_render_naming_it() {
    for (set, key) in [
        ("database.acquireTimeoutSeconds=14", "acquireTimeoutSeconds"),
        (
            "database.migrationLockTimeoutSeconds=591",
            "migrationLockTimeoutSeconds",
        ),
        (
            "server.limits.maxConcurrentStreams=0",
            "maxConcurrentStreams",
        ),
    ] {
        let err = render(&[set]).expect_err(set);
        assert!(err.contains(key), "{set}: {err}");
    }
}

#[test]
fn a_client_list_with_no_workload_is_refused() {
    let err = render(&["networkPolicy.enabled=true", "networkPolicy.clients={}"])
        .expect_err("an empty `from` admits every pod");
    assert!(err.contains("networkPolicy.clients"), "{err}");
}
