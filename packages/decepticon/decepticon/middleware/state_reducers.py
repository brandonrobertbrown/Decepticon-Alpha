"""Shared LangGraph state-channel reducers.

A reducer is REQUIRED on any agent-state channel that more than one
concurrent graph branch may write in the same superstep. The canonical
trigger is an orchestrator that dispatches several subagents in one turn
(parallel ``task()`` calls): each branch carries the shared middleware
state back on join, and LangGraph rejects the simultaneous writes with
``INVALID_CONCURRENT_GRAPH_UPDATE`` unless the channel declares how to
merge them. (``OmitFromInput`` does NOT prevent this — see #183, which
had to add a reducer to ``workspace_path`` despite it being
``OmitFromInput``.)

``reduce_converging_value`` is the merge for **convergent** channels:
every concurrent writer derives the same value from a single source of
truth (the launcher config, the benchmark harness, or a shared store),
so last-write-wins on a non-None value is both correct and sufficient.

This is deliberately NOT a fit for *accumulating* channels (a growing
list, a monotonic counter) — there last-write-wins would silently drop a
branch's contribution, so those need a structural merge (merge-by-id,
max(), etc.) or must be confined to a single writer instead.
"""

from __future__ import annotations

from typing import TypeVar

_T = TypeVar("_T")


def reduce_converging_value(current: _T | None, update: _T | None) -> _T | None:
    """Last-write-wins-on-non-None merge for convergent state channels.

    Use for any channel whose concurrent writers all carry the same value
    (launcher-set context, benchmark-harness context, shared-store-derived
    summaries). Mirrors the semantics of ``opplan._reduce_engagement_name``
    / ``_reduce_workspace_path`` generically over the value type, so it also
    covers ``dict`` / ``list`` channels. Returns ``update`` unless it is
    ``None``, in which case the prior value is preserved.
    """
    return update if update is not None else current


def _transcript_event_sort_key(event) -> tuple[bool, str]:
    """Stable-sort key ordering transcript events by emit time.

    ``created_at`` is an ISO-8601 UTC string stamped at the instant each event
    is written to the live stream, so lexical order on it IS chronological
    order. Events that carry no ``created_at`` (defensive: every real
    ``StreamingRunnable`` emission sets one) sort AFTER timestamped events and,
    being equal to one another, keep their concatenation order under a stable
    sort — so a transcript with no timestamps degrades to plain concat.
    """
    created_at = event.get("created_at") if isinstance(event, dict) else None
    return (created_at is None, created_at or "")


def reduce_concat_transcript(current, update):
    """Chronological, append-only merge for the accumulating sub-agent
    transcript channel written by one or more concurrent graph branches
    (parallel ``task()`` dispatch). Idempotent on None/empty. Each entry is an
    opaque event dict.

    Blind concatenation groups events branch-by-branch: when the orchestrator
    fans out several sub-agents in ONE superstep, LangGraph folds each branch's
    whole slice through this reducer in turn, so the persisted channel reads
    ``A0 A1 A2 B0 B1 B2`` while the live SSE stream emitted them interleaved by
    wall clock (``A0 B0 A1 B1 A2 B2``). That divergence breaks the channel's
    contract that a reconnecting / post-completion client "reconstructs the same
    view the live SSE stream produced" (#1213 subagent superstep divergence).

    The fix is a stable merge on each event's ``created_at`` emit timestamp,
    which reproduces the live interleaving. The sort is stable, so events that
    share a timestamp (or lack one) keep their relative concat order, and
    within a single branch — already monotonic — order is preserved. This stays
    append-only (no dedup, no mutation of entries); only ordering changes.
    """
    if not update:
        return current or []
    merged = (current or []) + list(update)
    return sorted(merged, key=_transcript_event_sort_key)
