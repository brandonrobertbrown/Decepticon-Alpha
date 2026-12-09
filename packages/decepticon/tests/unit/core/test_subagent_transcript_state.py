"""Durable sub-agent transcript persistence.

``StreamingRunnable`` emits sub-agent activity as transient LangGraph custom
events. Those are lost on reconnect / for completed runs because nothing about
them lands in the checkpoint. This module proves the durable counterpart: the
wrapper now ALSO returns a ``subagent_transcripts`` state key (forwarded to the
parent graph by deepagents' ``task()`` tool), and the orchestrator channel's
reducer accumulates those entries across calls.

Covered here:
  * invoke()/ainvoke() return a non-empty ``subagent_transcripts`` list whose
    entries are the same event dicts that were streamed (same ``type`` values).
  * the persisted tool-result copy is capped while the streamed copy stays full.
  * ``reduce_concat_transcript`` concatenates across two sub-agent calls and is
    idempotent on ``None`` / empty updates.
"""

from __future__ import annotations

from datetime import datetime, timezone
from typing import Any

import pytest
from langchain_core.messages import AIMessage, HumanMessage, ToolMessage
from langchain_core.runnables import Runnable

from decepticon.core.subagent_streaming import (
    TRANSCRIPT_STATE_KEY,
    StreamingRunnable,
    clear_subagent_renderer,
    set_subagent_renderer,
)
from decepticon.middleware.state_reducers import reduce_concat_transcript
from decepticon.middleware.subagent_transcript_state import SubagentTranscriptState


class FakeSubagentRunnable(Runnable):
    """Minimal fake compiled subagent that replays a scripted message stream.

    Each yielded state is a cumulative ``{"messages": [...]}`` snapshot, exactly
    how a real LangGraph ``stream(stream_mode="values")`` surfaces growth.
    """

    def __init__(self, message_growth: list[list[Any]]):
        self._snapshots = [{"messages": list(m)} for m in message_growth]

    def stream(self, input: Any, config: Any = None, stream_mode: str = "values", **kwargs: Any):
        yield from self._snapshots

    async def astream(
        self, input: Any, config: Any = None, stream_mode: str = "values", **kwargs: Any
    ):
        for snap in self._snapshots:
            yield snap

    def invoke(self, input: Any, config: Any = None, **kwargs: Any) -> Any:  # pragma: no cover
        return self._snapshots[-1] if self._snapshots else {"messages": []}

    async def ainvoke(
        self, input: Any, config: Any = None, **kwargs: Any
    ) -> Any:  # pragma: no cover
        return self._snapshots[-1] if self._snapshots else {"messages": []}


@pytest.fixture
def writer_renderer():
    """Active renderer so the wrapper streams (not the no-channel fast path)."""

    class _R:
        def on_subagent_start(self, *a: Any, **k: Any) -> None: ...
        def on_subagent_end(self, *a: Any, **k: Any) -> None: ...
        def on_subagent_message(self, *a: Any, **k: Any) -> None: ...
        def on_subagent_tool_call(self, *a: Any, **k: Any) -> None: ...
        def on_subagent_tool_result(self, *a: Any, **k: Any) -> None: ...

    token = set_subagent_renderer(_R())
    try:
        yield
    finally:
        clear_subagent_renderer(token)


def _tool_using_growth() -> list[list[Any]]:
    """A realistic stream: AI thinks + calls a tool, then the tool result, then
    a final AI message. Each snapshot is cumulative."""
    tool_call_msg = AIMessage(
        content="scanning now",
        tool_calls=[
            {"id": "tc-1", "name": "bash", "args": {"command": "nmap -sV t"}, "type": "tool_call"}
        ],
    )
    tool_result_msg = ToolMessage(content="22/tcp open ssh", tool_call_id="tc-1")
    final_msg = AIMessage(content="found ssh")
    base = [HumanMessage(content="scan target")]
    return [
        base + [tool_call_msg],
        base + [tool_call_msg, tool_result_msg],
        base + [tool_call_msg, tool_result_msg, final_msg],
    ]


def _types(transcript: list[dict]) -> list[str]:
    return [e["type"] for e in transcript]


class TestTranscriptInReturnedState:
    def test_invoke_returns_transcript_with_expected_event_types(
        self, writer_renderer: None
    ) -> None:
        wrapper = StreamingRunnable(FakeSubagentRunnable(_tool_using_growth()), "recon")

        out = wrapper.invoke({"messages": [HumanMessage(content="scan target")]})

        assert isinstance(out, dict)
        transcript = out[TRANSCRIPT_STATE_KEY]
        assert isinstance(transcript, list) and transcript, "transcript must be a non-empty list"
        assert all(isinstance(e, dict) for e in transcript)

        types = _types(transcript)
        # Brackets the run with start/end and carries the tool round-trip.
        assert types[0] == "subagent_start"
        assert types[-1] == "subagent_end"
        for expected in ("subagent_tool_call", "subagent_tool_result", "subagent_message"):
            assert expected in types, f"missing {expected} in {types}"

        # Every persisted entry is tagged with this invocation's session_id.
        session_ids = {e["session_id"] for e in transcript}
        assert len(session_ids) == 1
        assert all(
            datetime.fromisoformat(e["created_at"]).tzinfo == timezone.utc for e in transcript
        )

    @pytest.mark.asyncio
    async def test_ainvoke_returns_transcript_with_expected_event_types(
        self, writer_renderer: None
    ) -> None:
        wrapper = StreamingRunnable(FakeSubagentRunnable(_tool_using_growth()), "recon")

        out = await wrapper.ainvoke({"messages": [HumanMessage(content="scan target")]})

        transcript = out[TRANSCRIPT_STATE_KEY]
        assert isinstance(transcript, list) and transcript
        types = _types(transcript)
        assert types[0] == "subagent_start"
        assert types[-1] == "subagent_end"
        assert "subagent_tool_result" in types
        assert all(
            datetime.fromisoformat(e["created_at"]).tzinfo == timezone.utc for e in transcript
        )

    def test_persisted_tool_result_is_capped_while_stream_stays_full(
        self, writer_renderer: None, monkeypatch: pytest.MonkeyPatch
    ) -> None:
        monkeypatch.setenv("DECEPTICON_SUBAGENT_TRANSCRIPT_RESULT_CAP", "10")
        big = "A" * 5000
        tool_call_msg = AIMessage(
            content="",
            tool_calls=[{"id": "tc-1", "name": "bash", "args": {}, "type": "tool_call"}],
        )
        tool_result_msg = ToolMessage(content=big, tool_call_id="tc-1")
        base = [HumanMessage(content="go")]
        growth = [base + [tool_call_msg], base + [tool_call_msg, tool_result_msg]]

        wrapper = StreamingRunnable(FakeSubagentRunnable(growth), "recon")
        out = wrapper.invoke({"messages": base})

        persisted_results = [
            e for e in out[TRANSCRIPT_STATE_KEY] if e["type"] == "subagent_tool_result"
        ]
        assert persisted_results, "expected a persisted tool_result event"
        capped = persisted_results[0]["content"]
        assert capped.startswith("A" * 10)
        assert capped.endswith("…[truncated]")
        assert len(capped) < len(big)


class TestReduceConcatTranscript:
    def test_concatenates_across_two_calls(self) -> None:
        first = [{"type": "subagent_start"}, {"type": "subagent_end"}]
        second = [{"type": "subagent_start"}, {"type": "subagent_tool_call"}]
        merged = reduce_concat_transcript(first, second)
        assert merged == first + second
        # Order-stable and append-only (no dedup, no reorder).
        assert [e["type"] for e in merged] == [
            "subagent_start",
            "subagent_end",
            "subagent_start",
            "subagent_tool_call",
        ]

    def test_idempotent_on_none_and_empty(self) -> None:
        assert reduce_concat_transcript(None, None) == []
        assert reduce_concat_transcript(None, []) == []
        existing = [{"type": "subagent_start"}]
        assert reduce_concat_transcript(existing, None) is existing
        assert reduce_concat_transcript(None, [{"type": "x"}]) == [{"type": "x"}]

    def test_parallel_superstep_merge_is_chronological_not_branch_grouped(self) -> None:
        """#1213: when the orchestrator fans out parallel task() calls in one
        superstep, LangGraph folds each branch's whole transcript slice through
        this reducer in turn. Blind concat then groups events branch-by-branch
        (A0 A1 A2 B0 B1 B2), diverging from the live SSE stream that emitted them
        interleaved by wall clock (A0 B0 A1 B1 A2 B2). The reducer must merge on
        each event's ``created_at`` so the persisted order matches the stream."""

        def ev(agent: str, seq: int, t: int) -> dict:
            return {
                "type": "subagent_message",
                "agent": agent,
                "seq": seq,
                "created_at": f"2026-12-07T00:00:{t:02d}+00:00",
            }

        # Branch A emits at t=1,3,5 and branch B at t=2,4,6: a true interleave.
        branch_a = [ev("A", 0, 1), ev("A", 1, 3), ev("A", 2, 5)]
        branch_b = [ev("B", 0, 2), ev("B", 1, 4), ev("B", 2, 6)]

        # LangGraph folds parallel branch updates one after another against the
        # pre-superstep channel value.
        merged = reduce_concat_transcript(reduce_concat_transcript([], branch_a), branch_b)

        order = [(e["agent"], e["seq"]) for e in merged]
        assert order == [("A", 0), ("B", 0), ("A", 1), ("B", 1), ("A", 2), ("B", 2)]
        # Fold order must not matter: B-first yields the same chronological view.
        merged_bfirst = reduce_concat_transcript(reduce_concat_transcript([], branch_b), branch_a)
        assert [(e["agent"], e["seq"]) for e in merged_bfirst] == order
        # Append-only: every input event survives exactly once (no dedup/loss).
        assert len(merged) == len(branch_a) + len(branch_b)

    def test_within_branch_monotonic_order_and_timestamp_ties_preserved(self) -> None:
        """A single branch is already monotonic; the stable merge must not
        reorder it, and events sharing a timestamp keep their arrival order."""
        same_t = "2026-12-07T00:00:09+00:00"
        update = [
            {"type": "subagent_start", "created_at": same_t, "seq": 0},
            {"type": "subagent_tool_call", "created_at": same_t, "seq": 1},
            {"type": "subagent_tool_result", "created_at": same_t, "seq": 2},
        ]
        merged = reduce_concat_transcript([], update)
        assert [e["seq"] for e in merged] == [0, 1, 2]


class TestSchemaExtendsAgentState:
    def test_schema_declares_transcript_channel_and_keeps_base_channels(self) -> None:
        # TypedDict subclasses don't keep the base in __mro__ or support
        # issubclass(); the real proof that we EXTENDED (not replaced) AgentState
        # is that the subclass __annotations__ merge in the base channels. If
        # this regressed to a bare TypedDict, "messages"/"jump_to" would vanish
        # and create_agent would drop deepagents' own state surface.
        keys = SubagentTranscriptState.__annotations__
        assert TRANSCRIPT_STATE_KEY in keys
        # Base channels preserved (inherited from langchain AgentState).
        assert "messages" in keys
        assert "jump_to" in keys
        assert "structured_response" in keys
