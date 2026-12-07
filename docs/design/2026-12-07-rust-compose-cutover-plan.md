# Python → Rust (Quantum) Compose cutover plan

Status: **proposal — read-only analysis, no behaviour change.** This document
defines what "verified" means for making the Rust Quantum runtime the default
agent service in `docker-compose.yml` in place of the Python LangGraph service,
and the acceptance checks that must pass before that swap lands. It changes
nothing in the stack. References PR
[#1264](https://github.com/BitterSecurity/Decepticon/pull/1264) (Rust role
model profiles) and its verification note,
`docs/verification/rust-role-model-profiles-20261207.md`.

---

## 1. Scope and non-goals

**In scope.** The single edit that flips the default agent plane from the
`langgraph` (Python) service to a `quantum-agent` (Rust) service in the default
`docker-compose.yml` — plus everything that must be true before that edit is
safe: provider route coverage, model-profile parity, checkpoint/engagement
state continuity, and client (CLI/TUI) parity against the Rust HTTP API.

**Out of scope / non-goals.**

- No change to the Compose default lands with this document. The default stays
  Python until the acceptance matrix in §7 is green.
- No OSS release or image publish. This is the local-verification gate, mirroring
  every prior Quantum PR ("default Python Compose unchanged; no OSS release").
- The desktop app (Win/Linux/macOS) is not part of this cutover.
- The SaaS Cloud Run LiteLLM proxy and tenant/BYOK/billing policy are untouched;
  this is the OSS local-proxy path only.

---

## 2. What "cutover" actually is

The stack has one agent-API plane today and several supporting planes
(LiteLLM gateway, Postgres, Neo4j, sandbox, Skillogy, on-demand C2/BHCE). The
cutover touches **only the agent-API plane**:

| Plane | Today (default) | After cutover | Changes in cutover? |
| --- | --- | --- | --- |
| Agent API (port 2024) | `langgraph` — `decepticon-langgraph` image, `langgraph dev` | `quantum-agent` — `decepticon-quantum-server` | **Yes — the swap** |
| Provider gateway | `litellm` on :4000 | unchanged | No |
| LiteLLM spend store | `postgres` | unchanged | No |
| Knowledge graph | `neo4j` | unchanged | No |
| Sandbox / tools | `sandbox` (:9999), OpenShell, REA MCP | unchanged (transport-compatible) | No |
| Skill retrieval | `skillogy` (:9100) | unchanged | No |
| Agent state | `langgraph_data` vol `/app/.langgraph_api` | **new Rust store** | **Yes — see §6** |

The LiteLLM proxy is the clean seam: both runtimes are LiteLLM clients, so the
entire provider-credential surface is unchanged by the cutover. The two things
that genuinely move are (a) the HTTP agent API implementation and (b) where
run/engagement state lives.

---

## 3. Current state, established and unverified

**Established (merged, locally verified per CHANGELOG + verification notes):**

- `runtime/quantum-agent` builds `decepticon-quantum-server` + `time_window_resume`
  (`containers/quantum-agent.Dockerfile`, dev image, port 2024, non-root UID
  10001, pinned public `quantum-agent-*` 0.0.x crates).
- Role model profiles ported from Python (#1264): bundled
  `role_model_catalog.json` (**46 methods, 27 roles**), `role_models.rs` +
  `model_override.rs`, profiles `eco` / `max` / `test`, per-run override
  suppression of profile fallbacks.
- Role-purpose API (#1268) exposes CLI/TUI preflight purpose for roles over an
  Axum route (`operator_api.rs`: `/_decepticon/roles/{role}/purpose`).
- Event-log middleware (#1258) writes the engagement `events.jsonl` format.
- A corrected release image **registered 21 graphs** and completed
  provider-backed `recon`, `decepticon`, and Soundwave-override `autohunt` runs
  against a local LiteLLM proxy.

**Explicitly NOT yet verified (the cutover gate):**

- Full provider route inventory (only a handful of OAuth/API routes exercised).
- CLI/TUI parity against the Rust API.
- Checkpoint migration — the image smoke used **in-memory persistence**;
  existing Python checkpoints are not migrated.
- Streaming, interrupts/HITL resume, OpenShell admission, and every provider
  route were not measured.
- Role-purpose API still lacks plugin-declared purposes, RoE input validation,
  and bundle operations.

---

## 4. Provider route inventory (what must be covered)

The provider surface is owned by LiteLLM and generated from
`model-catalog/overlay.json`:

- `config/litellm.yaml` — **92 routes** (baseline + admitted providers).
- `config/litellm_prod_catalog.json` — **136 optional routes**, enabled only
  when the required credentials exist (`current_model_routes`).
- `role_model_catalog.json` `default_priority` lists **46 credential methods**
  in fallback order: `anthropic_oauth`, `anthropic_api`, `openai_oauth`,
  `openai_api`, `copilot_oauth`, `google_oauth`, `google_api`, `minimax_api`,
  `deepseek_api`, `grok_oauth`, `xai_api`, `mistral_api`, `openrouter_api`,
  `nvidia_api`, `groq_api`, `together_api`, `fireworks_api`, `cohere_api`,
  `moonshot_api`, `kimi_api`, `zai_api`, `dashscope_api`, `github_models_api`,
  `bedrock_api`, `vertex_api`, `azure_api`, `perplexity_oauth`, `lmstudio_local`,
  `llamacpp_local`, `custom_openai_api`, `cerebras_api`, `xiaomi_mimo_api`,
  `opencode_api`, `opencode_go_api`, `vercel_gateway_api`, `zenmux_api`,
  `nanogpt_api`, `venice_api`, `synthetic_api`, `huggingface_api`, `qianfan_api`,
  `cloudflare_gateway_api`, `cheaper_inference_api`, `openai_compat_gateway_api`,
  `ollama_local`, `ollama_cloud`.

**Route modes.** The Rust runtime requires
`DECEPTICON_QUANTUM_MODEL_ROUTE_MODE=litellm` for role-profile aliases: it
resolves aliases but does **not** configure LiteLLM routes or translate provider
OAuth into direct calls — the operator-managed proxy does that. A single
explicit model (`DECEPTICON_LIVE_MODEL_*` / forced model) can target any
OpenAI-compatible endpoint directly.

**Known intentional divergence from Python (must stay documented, not "fixed"
back):** Python's generic 24-char API-key heuristic mis-admits normal 20-char
`AWS_ACCESS_KEY_ID` and treats `GOOGLE_APPLICATION_CREDENTIALS` as a key. Rust
detects Bedrock from access-id + secret and Vertex from a readable non-empty
JSON file. File presence is not proof of a valid credential — the LiteLLM proxy
remains the authority on whether a credential authenticates.

### Inventory coverage definition

"Full provider route inventory verified" means, for every method in
`default_priority` that has at least one route in `config/litellm.yaml`:

1. The Rust catalog resolver (`RoleModelCatalog::builtin().resolve`) admits the
   method when its credential/OAuth preconditions are present and excludes it
   when absent — asserted by fixtures recorded from the Python
   `LLMModelMapping.from_credentials_and_profile` oracle.
2. For each **method family** (direct API key, OAuth, local, gateway, cloud
   SA/Bedrock/Vertex), at least one route completes a real provider-backed
   chat-completion through the Rust server against the local LiteLLM proxy, or
   is explicitly recorded as "credential-unavailable in this environment, parity
   asserted at the resolver/fixture layer only." No method may be silently
   skipped.

---

## 5. Model-profile parity

Source of truth is the Python factory/router
(`packages/decepticon/decepticon/llm/factory.py`, `router.py`) exposing
`AGENT_TIERS`, `AGENT_TEMPERATURES`, `METHOD_MODELS`, credential priority and
profile selection. The Rust side mirrors this as `role_model_catalog.json` with
a typed `RoleModelAssignment { primary, fallbacks, temperature }` per role.

27 roles: `decepticon, exploit, exploiter, patcher, contract_auditor, analyst,
vulnresearch, detector, verifier, finding_reporter, blue_cell, postexploit,
ad_operator, cloud_hunter, reverser, phisher, mobile_operator, iot_operator,
ics_operator, forensicator, supply_chain_operator, soundwave, autohunt, recon,
scanner, wireless_operator, osint_operator`.

The 21 graphs registered by the server (per `langgraph.json`) are a subset;
several roles (`detector`, `verifier`, `scanner`, …) are internal specialists
reachable only as sub-agents, not top-level assistants — a direct `/runs`
request for `detector` correctly returns 422.

**Parity definition.** For profiles `eco`, `max`, `test`, for every role, the
Rust assignment (primary alias, ordered fallbacks, temperature) equals the
Python oracle for the same credential inventory — including roles with missing
model slots in a tier. The `autohunt` → Soundwave role/model/middleware mapping
(the startup `ValueError` fixed in #1264) is covered. Per-run model overrides
suppress unrelated profile fallbacks.

---

## 6. Checkpoint / state migration

This is the highest-risk item and the main reason the cutover is not a one-line
edit.

**Where state lives today.** The Python `langgraph` service persists to the
`langgraph_data` named volume at `/app/.langgraph_api`. LangGraph Platform
selects its checkpoint backend via `IS_POSTGRES_OR_GRPC_BACKEND`
(`plugins_api.py: lg_api_feature_postgres`); default dev is the file-backed
store in that volume. Engagement workspace + `events.jsonl` live under
`${DECEPTICON_ENGAGEMENT_WORKSPACE}` / `/workspace`. The HITL/time-window
resumer (`time-window-resumer` service) replays paused engagement runs by
thread.

**Where Rust state lives.** The verified image used **in-memory** persistence.
A default cutover with in-memory state would silently drop every in-flight
thread and all HITL/time-window resumability on container restart. That is not
acceptable for a default.

**Three migration postures (decision required before cutover):**

| Posture | Mechanics | Cost | Risk |
| --- | --- | --- | --- |
| **A. Clean break** | Rust durable store, new volume; existing Python threads are *not* carried over; drain/finish engagements on Python first | Low | In-flight runs at swap time are lost unless drained |
| **B. Parallel drain** | Run both planes on different ports during a window; Python finishes existing threads, Rust takes new ones; retire Python when drained | Medium | Operational complexity; two agent planes briefly |
| **C. State translation** | Convert `.langgraph_api` checkpoints + thread state into the Rust store format | High | Format coupling to LangGraph internals; brittle |

Recommendation: **B (parallel drain) as the rollout, A (clean break) as the
contract.** Do not attempt C unless a customer needs mid-engagement thread
continuity across the swap — the LangGraph checkpoint format is an internal
dependency the Rust runtime should not bind to.

**State-continuity definition.** Before cutover: (1) the Rust runtime has a
durable store surviving container restart (not in-memory); (2) a started run
survives a `restart: unless-stopped` bounce and resumes; (3) `events.jsonl`
engagement format is byte-compatible with existing readers (#1258 verified the
writer; the migration gate re-checks it against a real multi-step run); (4) the
`time_window_resume` binary resumes a paused engagement against the Rust API;
(5) engagement workspace mount semantics (`/workspace`, UID 10001 writable)
match.

---

## 7. Acceptance matrix (the cutover gate)

Cutover may land only when **every** row is ✅. Each row names its evidence
artifact; per the repo doctrine (`AGENTS.md`), CI is billing-limited so evidence
is local and recorded in a `docs/verification/` note, console output is not
sufficient evidence.

| # | Gate | Pass condition | Evidence |
| --- | --- | --- | --- |
| G1 | Graph registration | Rust server registers the same 21 top-level graphs as `langgraph.json` | `/ok` 200 + assistant count |
| G2 | Profile parity | eco/max/test × 27 roles match Python oracle | fixture diff vs `from_credentials_and_profile` |
| G3 | Route inventory | every `default_priority` method admitted/excluded correctly; ≥1 route per method family provider-backed or explicitly waived | per-family smoke log + fixtures |
| G4 | Durable state | started run survives container restart and resumes | restart smoke transcript |
| G5 | HITL / time-window | paused engagement resumes via `time_window_resume` against Rust API | resume smoke transcript |
| G6 | Streaming | `/runs` streaming + `multitask_strategy: interrupt` behaviour matches Python | stream capture |
| G7 | Sandbox + OpenShell | `SANDBOX_URL` tool calls and OpenShell admission succeed from Rust | tool-call transcript |
| G8 | Skillogy / KG | Skillogy retrieval + Neo4j writes succeed from Rust | run touching skills + KG |
| G9 | Client parity | CLI (`clients/cli`, TS) and TUI drive the Rust API for a full engagement | client session transcript |
| G10 | RoE / safety | RoE input validation + time-window enforcement + prompt-injection shield active on Rust default | focused tests + one RoE-blocked run |
| G11 | Event log | real multi-step run produces reader-compatible `events.jsonl` | log diff |
| G12 | Rollback drill | one-line revert to Python default restores a working stack | revert smoke |

Open gaps that **block** G-rows today: route inventory (G3), checkpoint
migration (G4/G5), CLI/TUI parity (G9), RoE validation / bundle ops on the
role-purpose API (G10). These are the explicit "remain to be verified" items
from #1264 and #1268.

---

## 8. The cutover edit and rollback

When the gate is green, the mechanical change is small and reversible:

- Add a `quantum-agent` service (image `decepticon-quantum-server`, port 2024,
  the agent-plane env block, the two credential mounts, `langgraph_data`
  replacement volume, same `depends_on` on `litellm`/`sandbox`/`neo4j`,
  `host.docker.internal` extra-host, healthcheck → `decepticon-quantum-server
  healthcheck`).
- Make it the default agent plane; keep the Python `langgraph` service behind a
  Compose `profiles:` tag (e.g. `--profile legacy-python`) for one release so
  rollback is a profile flip, not a code revert.
- Point `time-window-resumer` and `cli` at the Rust API.

**Rollback** (G12): flip the default back to the `langgraph` service / drop the
profile tag. Because the LiteLLM, Postgres, Neo4j, sandbox and Skillogy planes
never changed, rollback is agent-plane-only and does not disturb provider
credentials or the KG.

Per `AGENTS.md`: update `CHAGELOG.md` before the cutover PR; the PR is
blast-radius-significant (default stack change) so it carries the full
verification note and keeps the "no OSS release / deployment" posture until a
separate release decision.

---

## 9. Open questions for the owner

1. **Migration posture** — confirm B (parallel drain) for rollout with A (clean
   break) as the contract, or require C (state translation) for mid-engagement
   continuity?
2. **Legacy retention** — keep the Python `langgraph` service behind a Compose
   profile for one release (recommended), or remove it at cutover?
3. **Route-inventory bar** — is "≥1 provider-backed route per method family, the
   rest asserted at fixture layer" sufficient, or must every credential-present
   route be exercised live?
4. **Where long verification runs execute** — the full gate includes a release
   image build (~16 min locally for #1264) plus multi-provider smokes; confirm
   where these should run.

---

## 10. References

- PR [#1264](https://github.com/BitterSecurity/Decepticon/pull/1264) — Rust role
  model profiles; `docs/verification/rust-role-model-profiles-20261207.md`.
- PR [#1268](https://github.com/BitterSecurity/Decepticon/pull/1268) — Rust
  role-purpose API; `docs/verification/rust-role-purpose-api-20261207.md`.
- PR [#1265](https://github.com/BitterSecurity/Decepticon/pull/1265) — Quantum
  Harness 0.0.2; [#1258] event-log middleware; [#1244] experimental runtime.
- `docker-compose.yml` (`langgraph`, `litellm`, `time-window-resumer` services),
  `langgraph.json`, `containers/quantum-agent.Dockerfile`.
- `runtime/quantum-agent/{role_models.rs, model_override.rs, operator_api.rs,
  bin/server.rs, role_model_catalog.json}`.
- `model-catalog/README.md`, `config/litellm.yaml`,
  `config/litellm_prod_catalog.json`.
- `packages/decepticon/decepticon/llm/{factory.py, router.py}`,
  `server/plugins_api.py`.
