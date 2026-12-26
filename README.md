# heat-db

The `-db` twin of `heat`. heat-db is the only writer of heat's store. The store
holds one `heat_lease` row: the holder, the expiry and the last completed date.
`heat` takes a lease from it, so that one replica acts (ADR-1720).

## Status: repository skeleton only

This repository holds the scaffolding copied from `yadgarhq/task-db`: the CI
caller workflows, the pre-commit hooks, Dependabot, the licence, the build
configuration and the test-database descriptor. It holds none of task-db's
code, chart, migrations, `build.rs` or proto files.

The binary returns at once. The schema (the `heat_lease` row) and the
`heatdb/v1` proto arrive in a later stage, gated on yaadgaar #1043.

Hooks that need a chart or a boot read are not in `.pre-commit-config.yaml`
yet. Its header comment names them and the stage that brings each one back.
