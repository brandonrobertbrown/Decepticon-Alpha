# Rust role-purpose API follow-up: local verification

This change extends the read-only operator surface restored in #1268 on the
experimental Rust Quantum runtime, closing three of the four parity gaps that
PR left open: plugin-declared purposes, Rules-of-Engagement input validation,
and plugin bundle listing. Runtime bundle enable/disable is deliberately not
ported (see Limits).

The parity targets are the Python server contracts:
`decepticon.server.operator_contracts` (role purpose + RoE validate),
`decepticon.authorization.validate_operator_roe`,
`decepticon_core.registry.roles` (role purpose defaults and registry), and
`decepticon.server.plugins_api` / `decepticon.graph_registry` (bundles).

## What changed

- **Plugin-declared purposes.** A new process-wide `role_registry` module
  mirrors the purpose dimension of the Python `RoleRegistry`:
  `register`/`unregister`/`declared_purpose`, idempotent on an identical
  purpose and refusing a silent change. `GET /_decepticon/roles/{role}/purpose`
  now reports a declared role's purpose and falls back to
  `default_role_purpose` (`soundwave` → planning, `blue_cell` → observation,
  all other names → execution). The name validation (1–128 ASCII letters,
  digits, `_`, `.`, `-`; otherwise 422) is unchanged.

- **RoE input validation.** `POST /_decepticon/roe/validate` ports
  `validate_operator_roe`: the body is bounded at 1 MiB (`413` over the limit);
  the canonical required fields and the `engagement_type` enum are checked by
  deserialization (`422`); `engagement_name` and `authorization_reference` must
  be non-empty after trim and `in_scope` must hold at least one non-empty
  target (`422`). A valid document returns `{ "sha256", "engagement_name" }`
  computed over the original bytes. The route writes no file, provisions no
  session, and never echoes an invalid field value (the serde message carries
  the field path and reason only, with the trailing byte offset stripped).

- **Bundle listing.** `GET /_decepticon/bundles` reports the declared
  `standard` (21 graph ids) and `plugins` (6 graph ids) bundles with enabled
  state, derived from the built-in roster so the list cannot drift from the
  graphs the runtime knows. `standard` is reported enabled; `plugins` is
  reported disabled because the Rust runtime does not yet build those graphs.

- **Bundle toggle refusals.** `POST /_decepticon/bundles/{name}/enable` and
  `/disable` keep the Python refusals: unknown bundle → `404`, disabling
  `standard` → `400`, a name outside 1–64 characters → `422`. A valid toggle
  returns `501` (see Limits).

## Verification status

Run in a Linux cloud container on 2026-12-07 against local `origin/main`
`a7c18310caa5347fd0df6d7e66bf1fe64dd6fb4b`, Rust 1.100.1, with
`quantum-agent-*` and the other dependencies fetched from the repository
lockfile (`cargo fetch --locked`, exit 0).

- `cargo fmt --all -- --check` passed.
- `cargo clippy --locked --all-targets -- -D warnings` finished with no
  warnings. All targets includes the `server` binary, so the launch binary
  compiles clean with the new module.
- `cargo test --locked --lib` passed 296/296 (1 ignored, pre-existing). This
  includes the new `role_registry` unit tests (default purpose, idempotent
  declaration, lowercase wire form) and the new `operator_api` unit tests
  (role-name pattern, bundle graph-id counts of 21 and 6, only `standard`
  reported enabled, serde message strips the byte offset).
- `cargo test --locked --test operator_api` passed 5/5: the restored
  role-purpose contract, a plugin-declared purpose reported over the default,
  RoE byte-identity on a valid document, RoE rejection of missing canonical
  fields / blank operator declarations / empty scope / unknown engagement type
  / a non-echoed sensitive value / an over-1 MiB body, and the bundle
  list + unknown(404) / standard-disable(400) / valid-toggle(501) contract.

## Limits

- **No full image or provider run.** This container has no Docker, no model
  API keys, and no LiteLLM proxy, so the repository's usual bar — a release
  `containers/quantum-agent.Dockerfile` build and a provider-backed
  `/runs/wait` turn — was **not** run here. Only the Rust source checks above
  were executed. A maintainer with the build host should run the image build
  and a live CLI/TUI turn before release.

- **Runtime bundle enable/disable is not ported (deliberate divergence).** The
  published `quantum-agent-api` 0.0.1 consumes its `GraphRegistry` by value at
  launch into the served `App` and exposes no runtime graph registration or
  removal to a custom `Setup.routes` router (confirmed by source inspection of
  `registry.rs` and `state.rs`: `App.graphs` is not behind a lock and no handle
  is passed to custom routes). The Rust runtime also does not yet build the
  `plugins` bundle graphs (`server.rs` registers only the `standard` bundle;
  no `vulnresearch` orchestrator or plugin specialist graph is constructed).
  So a valid toggle returns `501` with a message directing the operator to set
  `DECEPTICON_PLUGINS` and restart — which is how the Python runtime persists a
  selection across `decepticon restart` anyway. The Python behavior (immediate
  runtime `register_graph`) remains available only on the Python Compose
  service. Porting live toggling would require upstream Quantum API support for
  a mutable live registry plus Rust plugin graph builders.

- **CLI/TUI parity is server-contract only.** The TypeScript CLI tests use
  their own mock servers, so this change proves the Rust server honors the wire
  contract those clients depend on (role-purpose fail-closed, RoE sha256 +
  engagement_name, bundle list/toggle). An end-to-end CLI/TUI run against a
  live Rust container was not performed here.

- The default Python Compose service, OpenShell admission, and checkpoint data
  are unchanged. No OSS release or deployment.
