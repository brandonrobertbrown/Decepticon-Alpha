# Subagent superstep divergence fix — 2026-12-07

Issue [#1213](https://github.com/BitterSecurity/Decepticon/issues/1213):
the durable sub-agent transcript order diverges from the live SSE stream when
the orchestrator fans out several `task()` calls in one graph superstep. This
is the separate correctness problem the finding-reporter recursion-margin fix
([#1239](https://github.com/BitterSecurity/Decepticon/pull/1239)) left open.

## What was wrong

`StreamingRunnable` emits each sub-agent event (`subagent_start` /
`subagent_message` / `subagent_tool_call` / `subagent_tool_result` /
`subagent_end`) to the live stream and appends the same dict to a per-call
`transcript` list stamped with a `created_at` UTC timestamp at emit time.
deepagents' `task()` tool forwards that list to the orchestrator's
`subagent_transcripts` channel, whose reducer `reduce_concat_transcript`
merges concurrent writes. The channel's documented contract is that a
reconnecting or post-completion client "reconstructs the same view the live
SSE stream produced."

The reducer merged by blind concatenation. When the orchestrator dispatches
parallel sub-agents in one superstep, LangGraph folds each branch's whole
transcript slice through the reducer in turn, so the persisted channel reads
branch-by-branch (`A0 A1 A2 B0 B1 B2`) while the live stream emitted the same
events interleaved by wall clock (`A0 B0 A1 B1 A2 B2`). The persisted view
therefore diverged from the live view — the exact invariant the channel
promises.

A single sub-agent (linear ReAct loop) was unaffected; the divergence
required the parallel-`task()` fan-out the channel exists to support.

## The fix

`reduce_concat_transcript` now performs a **stable merge on each event's
`created_at`** emit timestamp instead of blind concatenation. ISO-8601 UTC
strings sort lexically in chronological order, so the persisted order matches
the live interleaving. The sort is stable, so events that share a timestamp —
or (defensively) carry none — keep their arrival order, and a single branch,
already monotonic, is never reordered. The reducer stays append-only and
idempotent on `None`/empty: no deduplication, no mutation of entries, and the
same-object identity return on a falsy update is preserved. Only ordering
changed. Re-sorting the accumulated channel on each merge is `O(n log n)` on an
already-near-sorted list (Timsort) at observability-event volume.

## Reproduction

A minimal real LangGraph `StateGraph` with the actual `reduce_concat_transcript`
channel and two parallel nodes (`START → a`, `START → b`, both → `END`) each
returning three timestamp-interleaved events:

- Before: persisted `[A0, A1, A2, B0, B1, B2]` ≠ chronological
  `[A0, B0, A1, B1, A2, B2]` → **diverges**.
- After: persisted `[A0, B0, A1, B1, A2, B2]` == chronological → **matches**.

## Local verification

GitHub Actions is billing-limited, so checks were run locally.

- `uv run ruff check` and `ruff format --check` on the changed files: pass.
- `uv run basedpyright packages/decepticon/decepticon/middleware/state_reducers.py`:
  0 errors, 0 warnings.
- Targeted: `tests/unit/core/test_subagent_transcript_state.py` — 8 passed,
  including two new regression cases (parallel-superstep chronological merge
  with fold-order independence and no event loss; within-branch monotonic and
  equal-timestamp order preserved). `test_subagent_streaming.py` — pass.
- With `state_reducers.py` reverted to `main`, the new parallel-superstep
  regression test fails (1 failed, 7 passed); with the fix it passes.
- Full CI mirror `make ci-test` (`uv run --extra mcp pytest -n auto -q -m "not
  slow"`): **6321 passed, 8 skipped, 2 failed**. The 2 failures
  (`sandbox_web/test_cookie_bridge.py::test_browser_redirect_keeps_final_host_cookie_in_original_session`
  and
  `sandbox_web/test_safety_kernel.py::test_public_web_rejects_loopback_aliases[localhost.]`)
  are pre-existing and unrelated: they fail identically on clean `main` with
  this change stashed, and fail with a `socket.gaierror` DNS-resolution error
  from the network-restricted verification container, not from the transcript
  reducer.

## Limits

The fix is scoped to persisted-transcript ordering. It does not change event
content, the per-event tool-result size cap, the `session_id` grouping
consumers use, or any live-stream behavior. The two environmental
`sandbox_web` failures above are out of scope for this change.
