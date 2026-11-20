#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Parity golden of the native OpenAI-compatible provider.

The pinned adapter (``protocore.providers.openai_compat``) and the native
provider (``crates/protocore-openai``, run through ``examples/parity.rs``) are
each pointed at the same fake chat-completions server, which answers every
scenario with recorded replies. For each scenario the two outcomes are
compared: the deltas of a stream or the response of a call, the error with its
class, message and verdict, and the request each side sent (body in key order,
headers that mean something).

A difference is a failure unless ``export/gate/native_provider_exceptions.toml``
names the scenario, the fields that differ and the reason. The file may name at
most a tenth of the scenarios; a stale entry (the fields no longer differ) fails
too, so the list only ever shrinks.

    python3 export/gate/native_provider/parity.py            # run, print the table
    python3 export/gate/native_provider/parity.py --check    # exit 1 on a failure
    python3 export/gate/native_provider/parity.py --only NAME [--show]

A scenario may carry ``callbacks``: which of ``admission``, ``on_usage``,
``on_failure`` and ``pricing`` are given, what each does (``ok``, ``raise``,
``cancel``, ``hang``; a reserve may also be ``none`` or ``refuse``), and
``cancel_after`` / ``abandon_after_first`` for the cancellation of the call and
the stream abandoned by its reader. Both sides write down every call their
callbacks get, in order, and that log is compared like the rest.
The script re-runs itself in the gate's reference interpreter with the pinned
checkout on ``sys.path`` and builds the native example first.
"""
from __future__ import annotations

import argparse
import asyncio
import json
import os
import re
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path
from typing import Any

REPO = Path(__file__).resolve().parents[3]
EXCEPTIONS = REPO / "export" / "gate" / "native_provider_exceptions.toml"
CEILING = 0.10


# ---------------------------------------------------------------------------
# The fake server.


class FakeServer:
    """HTTP/1.1, ``Connection: close``, one scripted reply per request."""

    def __init__(self) -> None:
        self.script: list[dict[str, Any]] = []
        self.seen: list[dict[str, Any]] = []
        self.server: asyncio.AbstractServer | None = None
        self.port = 0

    async def start(self) -> None:
        self.server = await asyncio.start_server(self._handle, "127.0.0.1", 0)
        self.port = self.server.sockets[0].getsockname()[1]

    @property
    def base_url(self) -> str:
        return f"http://127.0.0.1:{self.port}/v1"

    def arm(self, script: list[dict[str, Any]]) -> None:
        self.script = script
        self.seen = []

    async def _handle(self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        try:
            head = await reader.readuntil(b"\r\n\r\n")
        except (asyncio.IncompleteReadError, ConnectionError):
            writer.close()
            return
        lines = head.decode("latin-1").split("\r\n")
        path = lines[0].split(" ")[1]
        headers = {}
        header_lines = []
        for line in lines[1:]:
            if ":" in line:
                name, value = line.split(":", 1)
                headers[name.strip().lower()] = value.strip()
                header_lines.append([name.strip().lower(), value.strip()])
        body = await reader.readexactly(int(headers.get("content-length", "0")))
        n = len(self.seen)
        self.seen.append({"path": path, "headers": headers, "header_lines": header_lines, "body": body.decode("utf-8")})
        reply = self.script[min(n, len(self.script) - 1)] if self.script else {"type": "reset"}
        try:
            await self._reply(reply, reader, writer)
        except (ConnectionError, asyncio.CancelledError):
            pass
        finally:
            writer.close()

    async def _reply(self, reply: dict[str, Any], reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        kind = reply["type"]
        if kind == "reset":
            return
        if kind == "silent":
            await reader.read()
            return
        if kind == "json":
            body = reply["body"].encode("utf-8")
            extra = {}
            if reply.get("gzip"):
                import gzip

                body = gzip.compress(body)
                extra["content-encoding"] = "gzip"
            head = f"HTTP/1.1 {reply['status']} X\r\ncontent-type: application/json\r\ncontent-length: {len(body)}\r\nconnection: close\r\n"
            for name, value in {**reply.get("headers", {}), **extra}.items():
                head += f"{name}: {value}\r\n"
            writer.write(head.encode() + b"\r\n" + body)
            await writer.drain()
            return
        # sse
        writer.write(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n")
        for part in reply["chunks"]:
            if isinstance(part, dict):
                await asyncio.sleep(part["pause"])
                continue
            raw = part.encode("utf-8")
            writer.write(f"{len(raw):x}\r\n".encode() + raw + b"\r\n")
            await writer.drain()
        end = reply.get("end", "clean")
        if end == "clean":
            writer.write(b"0\r\n\r\n")
            await writer.drain()
        elif end == "hang":
            await reader.read()


# ---------------------------------------------------------------------------
# Scenarios.


def text(t: str) -> dict[str, Any]:
    return {"kind": "text", "text": t}


def message(role: str, *blocks: dict[str, Any], **extra: Any) -> dict[str, Any]:
    return {"role": role, "content_blocks": list(blocks), **extra}


def tool_use(call_id: str, name: str, args: str) -> dict[str, Any]:
    return {"kind": "tool_use", "tool_call_id": call_id, "name": name, "arguments_json": args}


def tool_result(call_id: str, content: str, **extra: Any) -> dict[str, Any]:
    return {"kind": "tool_result", "tool_call_id": call_id, "content": content, **extra}


HELLO = [message("user", text("hello"))]


def request(messages: list[dict[str, Any]] | None = None, **fields: Any) -> dict[str, Any]:
    return {"model": "m-1", "messages": messages or HELLO, **fields}


def jreply(status: int, body: Any, **headers: str) -> dict[str, Any]:
    return {"type": "json", "status": status, "body": body if isinstance(body, str) else json.dumps(body), "headers": headers}


def data(obj: Any) -> str:
    return "data: " + (obj if isinstance(obj, str) else json.dumps(obj)) + "\n\n"


def sse(*events: Any, end: str = "clean", raw: list[Any] | None = None) -> dict[str, Any]:
    chunks = raw if raw is not None else [data(e) for e in events]
    return {"type": "sse", "chunks": chunks, "end": end}


def delta(content: Any = None, finish: str | None = None, **fields: Any) -> dict[str, Any]:
    d: dict[str, Any] = dict(fields)
    if content is not None:
        d["content"] = content
    return {"choices": [{"index": 0, "delta": d, "finish_reason": finish}]}


def usage_event(**usage: Any) -> dict[str, Any]:
    return {"choices": [], "usage": usage}


def call_piece(index: int | None, call_id: str | None = None, name: str | None = None, args: str | None = None) -> dict[str, Any]:
    fragment: dict[str, Any] = {}
    if index is not None:
        fragment["index"] = index
    if call_id is not None:
        fragment["id"] = call_id
        fragment["type"] = "function"
    function: dict[str, Any] = {}
    if name is not None:
        function["name"] = name
    if args is not None:
        function["arguments"] = args
    if function:
        fragment["function"] = function
    return delta(tool_calls=[fragment])


SCENARIOS: list[dict[str, Any]] = []


def scenario(name: str, kind: str, server: list[dict[str, Any]], req: dict[str, Any] | None = None, spec: dict[str, Any] | None = None, schema: dict[str, Any] | None = None, callbacks: dict[str, Any] | None = None) -> None:
    SCENARIOS.append(
        {
            "name": name,
            "kind": kind,
            "server": server,
            "request": req or request(),
            "spec": {"name": "fake", "api_key": "sk-test", "timeout_seconds": 5.0, "connect_timeout_seconds": 2.0, **(spec or {})},
            "schema": schema or {"type": "object"},
            "callbacks": callbacks,
        }
    )


OK_TEXT = jreply(200, {"choices": [{"message": {"content": "hi"}, "finish_reason": "stop"}], "usage": {"prompt_tokens": 3, "completion_tokens": 1}})
STOP = delta(finish="stop")
DONE = "[DONE]"

# Plain answers -------------------------------------------------------------
scenario("text_plain", "text", [jreply(200, {"choices": [{"message": {"content": "hi there"}, "finish_reason": "stop"}], "usage": {"prompt_tokens": 11, "completion_tokens": 3, "prompt_tokens_details": {"cached_tokens": 4}}})])
scenario("text_parts_and_length", "text", [jreply(200, {"choices": [{"message": {"content": [{"type": "text", "text": "cu"}, {"text": "t"}, "junk"]}, "finish_reason": "length"}]})])
scenario("text_no_usage_no_choices", "text", [jreply(200, {"id": "x"})])
scenario("text_deepseek_cache_fields", "text", [jreply(200, {"choices": [{"message": {"content": "x"}}], "usage": {"prompt_tokens": 100, "completion_tokens": 7, "prompt_cache_hit_tokens": 64, "completion_tokens_details": {"reasoning_tokens": 5}, "cost": 0.25}})])
scenario("text_anthropic_shaped_usage", "text", [jreply(200, {"choices": [{"message": {"content": "x"}}], "usage": {"input_tokens": 9, "output_tokens": 2, "cache_read_input_tokens": 5, "cache_creation_input_tokens": 3, "total_tokens": 99}})])
scenario("text_gzip_body", "text", [{**jreply(200, {"choices": [{"message": {"content": "zipped é"}}], "usage": {"prompt_tokens": 1, "completion_tokens": 1}}), "gzip": True}])
scenario("text_not_json", "text", [jreply(200, "<html>nope</html>")])
scenario("text_json_array", "text", [jreply(200, "[1, 2]")])
scenario("text_error_in_200", "text", [jreply(200, {"error": {"message": "overloaded", "type": "overloaded_error"}})])
scenario("structured_object", "structured", [jreply(200, {"choices": [{"message": {"content": "Sure: {\"a\": 1, \"b\": \"é\"} done"}}]})])
scenario("structured_json_schema", "structured", [jreply(200, {"choices": [{"message": {"content": "{\"a\": [1, 2.5, null]}"}}]})], spec={"capabilities": {"json_schema_response": True}}, schema={"type": "object", "properties": {"a": {"type": "array"}}})
scenario("structured_no_object", "structured", [jreply(200, {"choices": [{"message": {"content": "no object here"}, "finish_reason": "length"}]})])

# Streams -------------------------------------------------------------------
scenario("stream_text", "stream", [sse(delta("", role="assistant"), delta("Hel"), delta("lo"), STOP, usage_event(prompt_tokens=7, completion_tokens=2), DONE)])
scenario("stream_comments_and_split_events", "stream", [sse(raw=[": keep-alive\n\n", "data: " + json.dumps(delta("ok"))[:12], {"pause": 0.02}, json.dumps(delta("ok"))[12:] + "\n\n", "event: ping\n\n", data(STOP), data(DONE)])])
scenario("stream_crlf_and_no_space", "stream", [sse(raw=["data:" + json.dumps(delta("a")) + "\r\n\r\n", "data:" + json.dumps(delta(finish="stop")) + "\r\n\r\ndata:[DONE]\r\n\r\n"])])
scenario("stream_unreadable_and_non_object_events", "stream", [sse(raw=[data("{not json"), data("[1,2]"), data(delta("kept")), data(STOP), data(DONE)])])
scenario("stream_event_without_blank_line_at_close", "stream", [sse(raw=[data(delta("a")), "data: " + json.dumps(delta(finish="stop"))])])
scenario("stream_reasoning_content", "stream", [sse(delta(reasoning_content="think"), delta(reasoning="more"), delta("answer"), STOP, usage_event(prompt_tokens=5, completion_tokens=9, completion_tokens_details={"reasoning_tokens": 4}), DONE)])
scenario("stream_reasoning_details_kept", "stream", [sse(delta(reasoning_details=[{"type": "reasoning.text", "text": "a"}, "junk"]), delta("x"), STOP, usage_event(prompt_tokens=5, completion_tokens=9, completion_tokens_details={"reasoning_tokens": 4}), DONE)], spec={"capabilities": {"replay_reasoning_details": True}})
scenario("stream_reasoning_details_dropped", "stream", [sse(delta(reasoning_details=[{"type": "reasoning.text"}]), delta("x"), STOP, DONE)])
scenario(
    "stream_tool_calls_in_pieces",
    "stream",
    [sse(call_piece(0, "call_a", "lookup", ""), call_piece(0, args='{"q": "ru'), call_piece(0, args='st"}'), call_piece(1, "call_b", "other", "{}"), delta(finish="tool_calls"), usage_event(prompt_tokens=20, completion_tokens=9), DONE)],
)
scenario("stream_two_calls_same_index_different_ids", "stream", [sse(call_piece(0, "c1", "f", '{"a":1}'), call_piece(0, "c2", "g", '{"b":2}'), delta(finish="tool_calls"), DONE)])
scenario("stream_arguments_before_name", "stream", [sse(call_piece(0, "c1", None, '{"a"'), call_piece(0, None, "f", ":1}"), delta(finish="tool_calls"), DONE)])
scenario("stream_call_without_id_or_index", "stream", [sse(call_piece(None, None, "f", "{}"), call_piece(None, None, "g", "{}"), delta(finish="tool_calls"), DONE)])
scenario("stream_call_never_named", "stream", [sse(call_piece(0, "c1", None, '{"a": 1}'), delta(finish="tool_calls"), DONE)])
scenario("stream_arguments_cut_by_length", "stream", [sse(call_piece(0, "c1", "f", '{"a": 1, "b": [1,'), delta(finish="length"), DONE)])
scenario("stream_arguments_cut_without_cap", "stream", [sse(call_piece(0, "c1", "f", '{"a": "unfinis'), delta(finish="tool_calls"), DONE)])
scenario("stream_arguments_cut_repair_off", "stream", [sse(call_piece(0, "c1", "f", '{"a": 1, "b": [1,'), delta(finish="length"), DONE)], spec={"capabilities": {"repair_partial_arguments": False}})
scenario("stream_arguments_in_fence", "stream", [sse(call_piece(0, "c1", "f", '```json\n{"a": 1}\n```'), delta(finish="tool_calls"), DONE)])
scenario("stream_arguments_not_an_object", "stream", [sse(call_piece(0, "c1", "f", "[1, 2]"), call_piece(1, "c2", "g", "   "), call_piece(2, "c3", "h", "garbage"), delta(finish="tool_calls"), DONE)])
scenario("stream_done_with_calls_no_finish", "stream", [sse(call_piece(0, "c", "f", "{}"), DONE)])
scenario("stream_finish_without_done", "stream", [sse(delta("a"), STOP)])
scenario("stream_finish_reasons", "stream", [sse(delta("a"), delta(finish="function_call"), DONE)])
scenario("stream_unknown_finish_reason", "stream", [sse(delta("a"), delta(finish="weird"), DONE)])
scenario("stream_content_filter", "stream", [sse(delta("a"), delta(finish="content_filter"), DONE)])
scenario("stream_usage_variants", "stream", [sse(delta("a"), STOP, usage_event(prompt_tokens=100, completion_tokens=7, prompt_cache_hit_tokens=64, cost=0.5, total_tokens=0), DONE)])
scenario("stream_no_usage", "stream", [sse(delta("a"), STOP, DONE)])
scenario("stream_empty_deltas_are_progress", "stream", [sse(delta(), {"choices": []}, {"choices": [{"delta": None}]}, STOP, DONE)])
scenario("stream_text_tool_calls_dsml", "stream", [sse(delta("Before <｜DSML｜tool_calls><｜DSML｜invoke name=\"f\"><｜DSML｜parameter name=\"a\" string=\"true\">1</｜DSML｜parameter></｜DSML｜invoke></｜DSML｜tool_calls>"), STOP, DONE)], spec={"capabilities": {"text_tool_calls": ["dsml"]}})
scenario("stream_text_tool_calls_prose_mention", "stream", [sse(delta("use <DSML:tool_calls> in prose " + "x" * 50), STOP, DONE)], spec={"capabilities": {"text_tool_calls": ["dsml"]}})
scenario("stream_cut_mid_body", "stream", [sse(delta("half"), end="abort")])
scenario("stream_clean_end_no_finish", "stream", [sse(delta("half"))])
scenario("stream_empty_body", "stream", [sse(raw=[])])
scenario("stream_error_in_200", "stream", [sse({"error": {"message": "slow down", "code": 429}})])
scenario("stream_error_in_200_context", "stream", [sse({"error": {"message": "maximum context length is 100 tokens. However, you requested 200 tokens (150 in the messages, 50 in the completion).", "code": 400}})])
scenario("stream_error_in_200_plain_string", "stream", [sse({"error": "boom"})])
scenario("stream_error_with_choices_is_data", "stream", [sse({"error": {"message": "x"}, "choices": [{"delta": {"content": "kept"}, "finish_reason": "stop"}]}, DONE)])

# Refusals -------------------------------------------------------------------
for status, body, headers, label in [
    (400, {"error": {"message": "bad schema", "type": "invalid_request_error"}}, {}, "400"),
    (401, {"error": {"message": "bad key", "code": "invalid_api_key"}}, {}, "401"),
    (402, {"error": {"message": "pay up"}}, {}, "402"),
    (403, "forbidden", {}, "403_text"),
    (404, {"error": {"message": "no route"}}, {}, "404"),
    (408, "slow client", {}, "408"),
    (413, {"error": {"message": "too big"}}, {}, "413"),
    (422, {"error": {"message": "unprocessable"}}, {}, "422"),
    (429, {"error": {"message": "Rate limit reached", "type": "rate_limit_error"}}, {"Retry-After": "7"}, "429_retry_after"),
    (429, {"error": {"message": "slow", "code": "rate_limit_exceeded"}}, {"retry-after-ms": "1500", "retry-after": "9"}, "429_retry_after_ms"),
    (429, {"error": {"message": "windows"}}, {"x-ratelimit-reset-requests": "1s", "x-ratelimit-reset-tokens": "6m0s"}, "429_ratelimit_reset"),
    (429, {"error": {"message": "no more", "code": "insufficient_quota"}}, {"Retry-After": "5"}, "429_quota_is_billing"),
    (429, {"error": {"message": "slow"}}, {"Retry-After": "999999"}, "429_wait_over_a_day"),
    (429, {"error": {"message": "slow"}}, {"Retry-After": "nonsense"}, "429_unparseable_wait"),
    (500, "upstream exploded", {}, "500_text"),
    (500, {"error": {"message": "internal", "code": 500}}, {}, "500_numeric_code"),
    (500, {"error": {"message": "internal", "code": "upstream_error"}}, {"Retry-After": "3"}, "500_named_code"),
    (503, {"error": {"message": "busy"}}, {"Retry-After": "11"}, "503"),
    (504, "gateway timeout", {}, "504"),
    (529, {"error": {"message": "overloaded", "type": "overloaded_error"}}, {}, "529"),
    (400, {"error": {"message": "violates policy", "code": "content_policy_violation"}}, {}, "400_policy"),
    (400, {"error": {"message": "The model `x` does not exist", "code": "model_not_found"}}, {}, "400_model_not_found"),
    (400, {"error": {"message": "This model's maximum context length is 8192 tokens. However, you requested 9000 tokens (7000 in the messages, 2000 in the completion)."}}, {}, "400_context_split"),
    (400, {"error": {"message": "You requested 1000 output tokens and your prompt contains at least 32001 input tokens, for a total of at least 33001 tokens. maximum context length is 32768 tokens"}}, {}, "400_context_output_prompt"),
    (400, {"error": {"message": "prompt is too long: 210000 tokens > 200000 maximum"}}, {}, "400_context_anthropic"),
    (400, {"error": {"message": "request (40000 tokens) exceeds the available context size (32768 tokens)", "n_ctx": 32768, "n_prompt_tokens": 40000}}, {}, "400_context_llama_cpp"),
    (500, {"error": {"message": "Your messages resulted in 130000 tokens, over the context length"}}, {}, "500_context"),
    (429, {"error": {"message": "too many tokens per minute"}}, {}, "429_tokens_is_not_context"),
    (400, "", {}, "400_empty_body"),
    (400, "[1, 2]", {}, "400_json_array"),
    (400, '{"error": "plain string error"}', {}, "400_error_string"),
    (400, '{"error": {"message": null, "type": null, "code": 12}}', {}, "400_nulls_and_numeric_code"),
]:
    for kind in ("text",):
        scenario(f"refused_{label}", kind, [jreply(status, body, **headers)])
scenario("refused_stream_429_retry_after", "stream", [jreply(429, {"error": {"message": "Rate limit reached", "type": "rate_limit_error"}}, **{"Retry-After": "7"})])
scenario("refused_stream_500", "stream", [jreply(500, "upstream exploded")])
scenario("refused_stream_400_constrained_tool", "stream", [jreply(400, {"error": {"message": "no forced tool"}})], req=request(tools=[{"name": "plan", "description": "d", "parameters": {"type": "object"}}], extra={"forced_tool_choice": "plan"}))
scenario("refused_stream_400_tool_choice_auto_is_not_constrained", "stream", [jreply(400, {"error": {"message": "x"}})], req=request(tools=[{"name": "plan", "description": "d", "parameters": {"type": "object"}}]))
scenario("refused_text_400_constrained_structured", "structured", [jreply(400, {"error": {"message": "no response_format"}})])
scenario("refused_stream_body_with_bad_utf8", "stream", [jreply(500, "caf\\u00e9 \\ud800")])

# Timeouts and connections ------------------------------------------------------
scenario("timeout_read_text", "text", [{"type": "silent"}], spec={"timeout_seconds": 0.3})
scenario("timeout_read_stream_headers", "stream", [{"type": "silent"}], spec={"timeout_seconds": 0.3})
scenario("timeout_read_stream_body", "stream", [sse(delta("slow"), end="hang")], spec={"timeout_seconds": 0.3})
scenario("first_byte_resent_then_answer", "stream", [{"type": "silent"}, sse(delta("late", finish="stop"), DONE)], spec={"first_byte_timeout_seconds": 0.3, "first_byte_retries": 1})
scenario("first_byte_exhausted", "stream", [{"type": "silent"}], spec={"first_byte_timeout_seconds": 0.2, "first_byte_retries": 1})
scenario("first_byte_zero_retries", "stream", [{"type": "silent"}], spec={"first_byte_timeout_seconds": 0.2, "first_byte_retries": 0})
scenario("first_byte_comment_counts_as_a_line", "stream", [sse(raw=[": hi\n\n", {"pause": 0.4}, data(delta("x", finish="stop")), data(DONE)])], spec={"first_byte_timeout_seconds": 0.3, "first_byte_retries": 0})
scenario("first_byte_error_status_is_an_answer", "stream", [jreply(500, "boom")], spec={"first_byte_timeout_seconds": 0.3})
scenario("connection_reset", "text", [{"type": "reset"}])
scenario("connection_reset_stream", "stream", [{"type": "reset"}])

# Request format -------------------------------------------------------------
TOOL = {"name": "plan", "description": "Plan it", "parameters": {"type": "object", "properties": {"a": {"type": "string"}}, "required": ["a"], "additional_properties": False}}
TOOL_PERMISSIVE = {"name": "look", "description": "Look", "parameters": {"type": "object", "properties": {}, "required": []}}
OK_STREAM = [sse(delta("ok", finish="stop"), DONE)]
scenario("request_defaults_stream", "stream", OK_STREAM)
scenario("request_defaults_text", "text", [OK_TEXT])
scenario("request_tools_and_forced_choice", "text", [OK_TEXT], req=request(tools=[TOOL, TOOL_PERMISSIVE], extra={"forced_tool_choice": "plan"}))
scenario("request_tool_choice_required", "text", [OK_TEXT], req=request(tools=[TOOL], extra={"tool_choice_required": True}))
scenario("request_choice_dropped_without_support", "text", [OK_TEXT], req=request(tools=[TOOL], extra={"forced_tool_choice": "plan", "tool_choice_required": True}), spec={"capabilities": {"forced_tool_choice": False, "tool_choice_required": False, "schema_additional_properties": False}})
scenario("request_no_tools_no_choice", "text", [OK_TEXT], req=request(extra={"forced_tool_choice": "plan"}))
scenario("request_temperature_request", "text", [OK_TEXT], req=request(temperature=0.9, max_tokens=123))
scenario("request_temperature_endpoint_wins", "text", [OK_TEXT], req=request(temperature=0.9), spec={"temperature": 0.2})
scenario("request_max_tokens_field_and_no_stream_usage", "stream", OK_STREAM, spec={"capabilities": {"max_tokens_field": "max_completion_tokens", "stream_usage": False}})
scenario("request_extra_body_and_cache_prompt", "text", [OK_TEXT], spec={"extra_body": {"top_k": 40, "model": "overridden", "stream": True}, "capabilities": {"cache_prompt": True}})
scenario("request_response_format_passthrough", "text", [OK_TEXT], req=request(extra={"response_format": {"type": "json_object"}}))
scenario("request_cache_key_field_and_header", "text", [OK_TEXT], req=request(observability={"session_id": "s-1"}), spec={"cache_key_field": "prompt_cache_key", "cache_key_header": "x-session", "headers": {"X-Extra": "1", "Authorization": "Bearer override"}})
scenario("request_cache_key_without_routing_key", "text", [OK_TEXT], spec={"cache_key_field": "prompt_cache_key", "cache_key_header": "x-session"})
for dialect in ("none", "openai", "chat_template", "llama_cpp", "deepseek", "openrouter"):
    for thinking, effort in ((True, "medium"), (False, "low"), (True, None)):
        extra: dict[str, Any] = {"enable_thinking": thinking}
        if effort:
            extra["reasoning_effort"] = effort
        scenario(f"request_thinking_{dialect}_{'on' if thinking else 'off'}_{effort or 'noeffort'}", "text", [OK_TEXT], req=request(extra=extra), spec={"capabilities": {"thinking": dialect, "reasoning_off_effort": "none"}})
scenario("request_thinking_none_given", "text", [OK_TEXT], req=request(extra={"reasoning_effort": "high"}), spec={"capabilities": {"thinking": "deepseek"}})
scenario("request_thinking_effort_names", "text", [OK_TEXT], req=request(extra={"enable_thinking": True, "reasoning_effort": "xhigh"}), spec={"capabilities": {"thinking": "deepseek", "effort_names": {"xhigh": "ultra"}}})
scenario("request_thinking_template_kwargs_merge", "text", [OK_TEXT], req=request(extra={"enable_thinking": False}), spec={"extra_body": {"chat_template_kwargs": {"x": 1}}, "capabilities": {"thinking": "chat_template"}})
scenario(
    "request_cache_control",
    "text",
    [OK_TEXT],
    req=request(
        [message("system", text("sys")), message("user", text("u1")), message("assistant", text("a"), tool_use("c1", "f", "{}")), message("tool", tool_result("c1", "r")), message("user", text("u2"))],
        extra={"cache_breakpoints": [{"message_index": 0, "cache_control_type": "ephemeral", "rationale": "r"}, {"message_index": 3, "cache_control_type": "1h", "rationale": "r"}, {"message_index": 4, "cache_control_type": "5m", "rationale": "r"}, {"message_index": 9, "cache_control_type": "1h", "rationale": "r"}]},
    ),
    spec={"capabilities": {"cache_control": True}},
)
CONVERSATION = [
    message("system", text("be brief")),
    message("user", text("question")),
    message("assistant", {"kind": "thinking", "text": "hmm"}, text("let me look"), tool_use("c1", "look", ""), tool_use("c2", "other", '{"x": 1}'), reasoning_content=None),
    message("tool", tool_result("c1", "result one"), tool_result("c2", "result two", is_error=True)),
    message("assistant", text("done"), reasoning_content="deep thought"),
    message("assistant"),
    message("user", text("again")),
    message("user", text("more")),
]
scenario("request_conversation_default", "text", [OK_TEXT], req=request(CONVERSATION))
scenario("request_reasoning_replay_when_present", "text", [OK_TEXT], req=request(CONVERSATION), spec={"capabilities": {"reasoning_replay": "when_present"}})
scenario("request_reasoning_replay_required_thinking_on", "text", [OK_TEXT], req=request(CONVERSATION, extra={"enable_thinking": True}), spec={"capabilities": {"reasoning_replay": "required", "thinking": "deepseek"}})
scenario("request_reasoning_replay_required_thinking_off", "text", [OK_TEXT], req=request(CONVERSATION, extra={"enable_thinking": False}), spec={"capabilities": {"reasoning_replay": "required", "thinking": "deepseek"}})
scenario(
    "request_reasoning_details_replayed",
    "text",
    [OK_TEXT],
    req=request(
        [
            message("user", text("q")),
            message("assistant", text("a"), reasoning_items=[{"format": "openai_compat.reasoning_details", "endpoint": "fake", "model": "m-1", "details": [{"t": 1}, "junk"], "tokens": 3}, {"format": "openai_compat.reasoning_details", "endpoint": "other", "model": "m-1", "details": [{"t": 2}]}]),
            message("user", text("next")),
        ]
    ),
    spec={"capabilities": {"replay_reasoning_details": True}},
)
scenario(
    "request_tool_pairs_repaired",
    "text",
    [OK_TEXT],
    req=request(
        [
            message("user", text("q")),
            message("tool", tool_result("orphan", "nobody asked")),
            message("assistant", tool_use("c1", "f", "{}"), tool_use("c2", "g", "{}")),
            message("tool", tool_result("c2", "only second")),
            message("user", text("next")),
            message("assistant", tool_use("c3", "h", "{}")),
        ]
    ),
)
scenario("request_tool_pairs_not_repaired", "text", [OK_TEXT], req=request([message("user", text("q")), message("tool", tool_result("orphan", "x")), message("assistant", tool_use("c1", "f", "{}"))]), spec={"capabilities": {"repair_tool_pairs": False}})
IMG = {"blob_ref": "blob://one", "mime_type": "image/png"}
IMG2 = {"blob_ref": "blob://two", "mime_type": "image/jpeg"}


def with_images(role: str, body: str, *images: dict[str, Any]) -> dict[str, Any]:
    """A user message holding one text block; its images ride in its metadata."""
    return message(role, text(body), metadata={"protocore.image_refs": [{"kind": "image_ref", **image} for image in images]})


scenario("request_images_sent", "text", [OK_TEXT], req=request([with_images("user", "look", IMG)]), spec={"capabilities": {"images": {}}})
scenario("request_images_window_and_limits", "text", [OK_TEXT], req=request([with_images("user", "two", IMG, IMG2), message("assistant", text("a")), with_images("user", "more", {"blob_ref": "blob://missing", "mime_type": "image/png"}, {"blob_ref": "blob://" + "x" * 40, "mime_type": "image/png"})]), spec={"capabilities": {"images": {"max_images": 3, "max_bytes": 20, "mime_types": ["image/png"]}}})
scenario("request_images_unsupported", "text", [OK_TEXT], req=request([with_images("user", "look", IMG)]))
TOOL_IMG = {"blob_ref": "blob://shot", "mime_type": "image/png", "width": 800, "height": 600}
TOOL_IMG_NOSIZE = {"blob_ref": "blob://small", "mime_type": "image/png"}
IMAGE_CONVO = [message("user", text("go")), message("assistant", tool_use("c1", "shot", "{}"), tool_use("c2", "shot", "{}")), message("tool", tool_result("c1", "one", images=[TOOL_IMG]), tool_result("c2", "two", images=[TOOL_IMG_NOSIZE, {"blob_ref": "blob://missing", "mime_type": "image/png"}])), message("user", text("what?"))]
scenario("request_tool_images_in_carrier_turn", "text", [OK_TEXT], req=request(IMAGE_CONVO), spec={"capabilities": {"images": {}}})
scenario("request_tool_images_in_tool_message", "text", [OK_TEXT], req=request(IMAGE_CONVO), spec={"capabilities": {"images": {}, "tool_result_images": True}})
scenario("request_tool_images_unsupported", "text", [OK_TEXT], req=request(IMAGE_CONVO))

# Counting routes --------------------------------------------------------------
scenario("count_vllm_count", "count", [jreply(200, {"count": 42, "tokens": [1, 2]})], spec={"tokenize": "vllm"}, req=request(tools=[TOOL], extra={"enable_thinking": True}))
scenario("count_vllm_token_list", "count", [jreply(200, {"tokens": [1, 2, 3]})], spec={"tokenize": "vllm"})
scenario("count_vllm_no_route", "count", [jreply(404, "nope")], spec={"tokenize": "vllm"})
scenario("count_vllm_server_error", "count", [jreply(500, "boom")], spec={"tokenize": "vllm"})
scenario("count_vllm_not_json", "count", [jreply(200, "<html>")], spec={"tokenize": "vllm"})
scenario("count_vllm_json_list", "count", [jreply(200, "[1]")], spec={"tokenize": "vllm"})
scenario("count_llama_cpp", "count", [jreply(200, {"prompt": "<rendered>"}), jreply(200, {"tokens": [1, 2, 3, 4]})], spec={"tokenize": "llama_cpp"})
scenario("count_llama_cpp_no_prompt", "count", [jreply(200, {"nope": 1})], spec={"tokenize": "llama_cpp"})
scenario("count_llama_cpp_template_missing", "count", [jreply(501, "")], spec={"tokenize": "llama_cpp"})
scenario("count_not_configured", "count", [OK_TEXT])


# Callbacks ---------------------------------------------------------------------
LEDGER = {"admission": {}}
LEDGER_AND_OBSERVERS = {"admission": {}, "on_usage": "ok", "on_failure": "ok"}
STREAM_ANSWER = [sse(delta("he"), delta("llo"), STOP, usage_event(prompt_tokens=7, completion_tokens=3), DONE)]
HANG_STREAM = [sse(delta("begin"), end="hang")]
scenario("callbacks_text_settles", "text", [OK_TEXT], callbacks=LEDGER_AND_OBSERVERS)
scenario("callbacks_structured_settles", "structured", [jreply(200, {"choices": [{"message": {"content": "{\"a\": 1}"}}], "usage": {"prompt_tokens": 5, "completion_tokens": 2}})], callbacks=LEDGER_AND_OBSERVERS)
scenario("callbacks_stream_settles_before_finish", "stream", STREAM_ANSWER, callbacks=LEDGER_AND_OBSERVERS)
scenario("callbacks_text_no_counts_settles_incomplete", "text", [jreply(200, {"choices": [{"message": {"content": "x"}}]})], callbacks=LEDGER_AND_OBSERVERS)
scenario("callbacks_reserve_none_needs_no_accounting", "text", [OK_TEXT], callbacks={"admission": {"reserve": "none"}, "on_usage": "ok"})
scenario("callbacks_reserve_refused_text", "text", [OK_TEXT], callbacks={"admission": {"reserve": "refuse"}})
scenario("callbacks_reserve_refused_stream", "stream", STREAM_ANSWER, callbacks={"admission": {"reserve": "refuse"}})
scenario("callbacks_reserve_raises", "text", [OK_TEXT], callbacks={"admission": {"reserve": "raise"}})
scenario("callbacks_reserve_raises_stream", "stream", STREAM_ANSWER, callbacks={"admission": {"reserve": "raise"}})
scenario("callbacks_reserve_cancelled_in_flight", "text", [OK_TEXT], callbacks={"admission": {"reserve": "hang"}, "cancel_after": 0.2})
scenario("callbacks_refusal_releases_refused", "text", [jreply(429, {"error": {"message": "slow"}}, **{"Retry-After": "7", "Set-Cookie": "secret"})], callbacks=LEDGER_AND_OBSERVERS)
scenario("callbacks_refusal_stream_releases_refused", "stream", [jreply(500, "upstream exploded")], callbacks=LEDGER_AND_OBSERVERS)
scenario("callbacks_refusal_in_200_stream", "stream", [sse({"error": {"message": "slow down", "code": 429}})], callbacks=LEDGER_AND_OBSERVERS)
scenario("callbacks_refusal_in_200_text", "text", [jreply(200, {"error": {"message": "overloaded", "type": "overloaded_error"}})], callbacks=LEDGER_AND_OBSERVERS)
scenario("callbacks_stream_cut_mid_body_releases_interrupted", "stream", [sse(delta("half"), end="abort")], callbacks=LEDGER_AND_OBSERVERS)
scenario("callbacks_stream_no_finish_releases_interrupted", "stream", [sse(delta("half"))], callbacks=LEDGER_AND_OBSERVERS)
scenario("callbacks_timeout_releases_interrupted", "text", [{"type": "silent"}], spec={"timeout_seconds": 0.3}, callbacks=LEDGER_AND_OBSERVERS)
scenario("callbacks_connection_reset_releases_interrupted", "text", [{"type": "reset"}], callbacks=LEDGER_AND_OBSERVERS)
scenario("callbacks_first_byte_exhausted_releases", "stream", [{"type": "silent"}], spec={"first_byte_timeout_seconds": 0.2, "first_byte_retries": 1}, callbacks=LEDGER_AND_OBSERVERS)
scenario("callbacks_cancel_stream_mid_body", "stream", HANG_STREAM, callbacks={**LEDGER, "cancel_after": 0.3})
scenario("callbacks_cancel_text_in_flight", "text", [{"type": "silent"}], callbacks={**LEDGER, "cancel_after": 0.3})
scenario("callbacks_cancel_stream_before_first_byte", "stream", [{"type": "silent"}], spec={"first_byte_timeout_seconds": 5.0}, callbacks={**LEDGER, "cancel_after": 0.3})
scenario("callbacks_cancel_inside_usage_observer", "text", [OK_TEXT], callbacks={"admission": {}, "on_usage": "hang", "cancel_after": 0.3})
scenario("callbacks_cancel_inside_failure_observer", "text", [jreply(500, "boom")], callbacks={"admission": {}, "on_failure": "hang", "cancel_after": 0.3})
scenario("callbacks_cancel_inside_settle", "text", [OK_TEXT], callbacks={"admission": {"settle": "cancel"}})
scenario("callbacks_cancel_inside_release", "text", [jreply(500, "boom")], callbacks={"admission": {"release": "cancel"}})
scenario("callbacks_stream_abandoned_then_closed", "stream", HANG_STREAM, callbacks={**LEDGER, "abandon_after_first": True})
scenario("callbacks_stream_abandoned_after_usage", "stream", STREAM_ANSWER, callbacks={**LEDGER, "abandon_after_first": True})
scenario("callbacks_settle_raises_answer_stands", "text", [OK_TEXT], callbacks={"admission": {"settle": "raise"}})
scenario("callbacks_settle_raises_stream_stands", "stream", STREAM_ANSWER, callbacks={"admission": {"settle": "raise"}})
scenario("callbacks_release_raises_refusal_stands", "text", [jreply(500, "boom")], callbacks={"admission": {"release": "raise"}})
scenario("callbacks_release_raises_interrupted_stream", "stream", [sse(delta("half"), end="abort")], callbacks={"admission": {"release": "raise"}})
scenario("callbacks_settle_cancelled", "stream", STREAM_ANSWER, callbacks={"admission": {"settle": "cancel"}})
scenario("callbacks_usage_observer_raises", "text", [OK_TEXT], callbacks={"on_usage": "raise", "admission": {}})
scenario("callbacks_usage_observer_raises_stream", "stream", STREAM_ANSWER, callbacks={"on_usage": "raise", "admission": {}})
scenario("callbacks_usage_observer_cancelled", "text", [OK_TEXT], callbacks={"on_usage": "cancel", "admission": {}})
scenario("callbacks_usage_observer_cancelled_stream", "stream", STREAM_ANSWER, callbacks={"on_usage": "cancel", "admission": {}})
scenario("callbacks_usage_observer_alone", "text", [OK_TEXT], callbacks={"on_usage": "ok"})
scenario("callbacks_usage_observer_no_counts_still_hears", "text", [jreply(200, {"choices": [{"message": {"content": "x"}}]})], callbacks={"on_usage": "ok"})
scenario("callbacks_failure_observer_raises", "text", [jreply(400, {"error": {"message": "bad"}})], callbacks={"on_failure": "raise", "admission": {}})
scenario("callbacks_failure_observer_cancelled", "text", [jreply(400, {"error": {"message": "bad"}})], callbacks={"on_failure": "cancel", "admission": {}})
scenario("callbacks_failure_observer_context_overflow", "text", [jreply(400, {"error": {"message": "This model's maximum context length is 8192 tokens. However, you requested 9000 tokens (7000 in the messages, 2000 in the completion)."}})], callbacks={"on_failure": "ok"})
scenario("callbacks_failure_observer_not_called_on_success", "text", [OK_TEXT], callbacks={"on_failure": "ok"})
scenario("callbacks_pricing_prices_estimate_and_usage", "text", [OK_TEXT], callbacks={"admission": {}, "pricing": "price", "on_usage": "ok"})
scenario("callbacks_pricing_stream", "stream", STREAM_ANSWER, callbacks={"admission": {}, "pricing": "price", "on_usage": "ok"})
scenario("callbacks_pricing_server_cost_kept", "text", [jreply(200, {"choices": [{"message": {"content": "x"}}], "usage": {"prompt_tokens": 1, "completion_tokens": 1, "cost": 0.5}})], callbacks={"admission": {}, "pricing": "price", "on_usage": "ok"})
scenario("callbacks_pricing_unknown_model", "text", [OK_TEXT], callbacks={"admission": {}, "pricing": "none"})
scenario("callbacks_pricing_raises_before_the_request", "text", [OK_TEXT], callbacks={"admission": {}, "pricing": "raise"})
scenario("callbacks_pricing_alone_prices_usage", "text", [OK_TEXT], callbacks={"pricing": "price"})
scenario("callbacks_pricing_alone_raises_after_the_request", "text", [OK_TEXT], callbacks={"pricing": "raise"})
scenario("callbacks_pricing_no_counts_not_asked", "text", [jreply(200, {"choices": [{"message": {"content": "x"}}]})], callbacks={"pricing": "raise"})
scenario("callbacks_count_asks_nothing", "count", [jreply(200, {"count": 42})], spec={"tokenize": "vllm"}, callbacks=LEDGER_AND_OBSERVERS)
scenario("callbacks_image_loader_with_admission", "text", [OK_TEXT], req=request([with_images("user", "look", IMG)]), spec={"capabilities": {"images": {}}}, callbacks=LEDGER)


# ---------------------------------------------------------------------------
# The Python side.


def build_python_spec(sc: dict[str, Any], base_url: str) -> Any:
    from protocore.providers.openai_compat.spec import (
        EndpointSpec,
        ImageLimits,
        ProviderCapabilities,
        ReasoningReplay,
        ThinkingDialect,
        TokenizeDialect,
    )
    from protocore.providers.text_tool_calls import DSML

    raw = dict(sc["spec"])
    caps = dict(raw.pop("capabilities", {}))
    if "thinking" in caps:
        caps["thinking"] = ThinkingDialect(caps["thinking"])
    if "reasoning_replay" in caps:
        caps["reasoning_replay"] = ReasoningReplay(caps["reasoning_replay"])
    if "images" in caps:
        images = dict(caps["images"])
        if "mime_types" in images:
            images["mime_types"] = frozenset(images["mime_types"])
        caps["images"] = ImageLimits(**images)
    if "text_tool_calls" in caps:
        caps["text_tool_calls"] = tuple(DSML for _ in caps["text_tool_calls"])
    if "tokenize" in raw:
        raw["tokenize"] = TokenizeDialect(raw["tokenize"])
    return EndpointSpec(base_url=base_url, capabilities=ProviderCapabilities(**caps), **raw)


def python_error(exc: BaseException) -> dict[str, Any]:
    if not hasattr(exc, "classified"):
        return {"class": type(exc).__name__, "message": str(exc), "retryable": None, "classified": None}
    classified = getattr(exc, "classified", None)
    out: dict[str, Any] = {
        "class": type(exc).__name__,
        "message": str(exc),
        "retryable": getattr(exc, "retryable", None),
        "classified": None
        if classified is None
        else {
            "reason": classified.reason.value,
            "retryable": classified.retryable,
            "should_fallback": classified.should_fallback,
            "retry_after_seconds": classified.retry_after_seconds,
            "provider_message": classified.provider_message,
        },
    }
    if type(exc).__name__ == "LLMContextWindowExceeded":
        out["context_window"] = exc.context_window
        out["input_tokens"] = exc.input_tokens
        out["requested_output_tokens"] = exc.requested_output_tokens
    return out


class PythonCallbacks:
    """The scenario's callbacks as the Python adapter is given them."""

    def __init__(self, config: dict[str, Any]) -> None:
        self.config = config
        self.log: list[str] = []

    async def behave(self, mode: str) -> None:
        if mode == "raise":
            raise RuntimeError("boom")
        if mode == "cancel":
            raise asyncio.CancelledError
        if mode == "hang":
            await asyncio.sleep(3600)

    def admission(self) -> Any:
        from protocore.providers.spend import SpendRefused

        outer, cfg = self, self.config["admission"]

        class Admission:
            async def reserve(self, estimate: Any) -> str | None:
                outer.log.append(f"reserve {estimate.model} {estimate.purpose} p={estimate.prompt_tokens} m={estimate.max_output_tokens} c={estimate.cost_usd}")
                mode = cfg.get("reserve", "ok")
                if mode == "none":
                    return None
                if mode == "refuse":
                    raise SpendRefused("daily cap", retry_after_seconds=30)
                if mode == "raise":
                    raise RuntimeError("ledger down")
                if mode == "hang":
                    await asyncio.sleep(3600)
                return "res-1"

            async def settle(self, reservation: str, settlement: Any) -> None:
                outer.log.append(f"settle {reservation} complete={settlement.complete} cost={settlement.cost_usd} in={settlement.usage.get('input_tokens')} out={settlement.usage.get('output_tokens')}")
                await outer.behave(cfg.get("settle", "ok"))

            async def release(self, reservation: str, *, outcome: Any, detail: str) -> None:
                outer.log.append(f"release {reservation} {outcome.value} {detail}")
                await outer.behave(cfg.get("release", "ok"))

        return Admission()

    def on_usage(self) -> Any:
        async def on_usage(seen: Any) -> None:
            self.log.append(f"usage {seen.purpose} in={seen.normalized.get('input_tokens')} out={seen.normalized.get('output_tokens')}")
            await self.behave(self.config["on_usage"])

        return on_usage

    def on_failure(self) -> Any:
        async def on_failure(seen: Any) -> None:
            self.log.append(f"failure {seen.status} {seen.failure.reason.value if seen.failure else None} headers={sorted(seen.headers)}")
            await self.behave(self.config["on_failure"])

        return on_failure

    def pricing(self) -> Any:
        from protocore.providers.spend import ModelPricing

        mode = self.config["pricing"]

        def lookup(model: str) -> Any:
            self.log.append(f"pricing {model}")
            if mode == "raise":
                raise KeyError(model)
            if mode == "none":
                return None
            return ModelPricing(input=1_000_000.0, output=2_000_000.0)

        return lookup


async def python_loader(blob_ref: str) -> tuple[bytes, str]:
    if "missing" in blob_ref:
        raise KeyError("no such blob")
    return blob_ref.encode(), "image/png"


async def run_python(sc: dict[str, Any], base_url: str) -> dict[str, Any]:
    from protocore.contracts.llm import CacheBreakpoint, LLMError, LLMRequest
    from protocore.providers.openai_compat.provider import OpenAICompatibleProvider

    spec = build_python_spec(sc, base_url)
    config = sc.get("callbacks") or {}
    hooks = PythonCallbacks(config)
    given: dict[str, Any] = {}
    if "admission" in config:
        given["admission"] = hooks.admission()
    if "on_usage" in config:
        given["on_usage"] = hooks.on_usage()
    if "on_failure" in config:
        given["on_failure"] = hooks.on_failure()
    if "pricing" in config:
        given["pricing"] = hooks.pricing()
    provider = OpenAICompatibleProvider(spec, image_loader=python_loader, **given)
    raw_request = json.loads(json.dumps(sc["request"]))
    extra = raw_request.get("extra") or {}
    if "cache_breakpoints" in extra:
        extra["cache_breakpoints"] = [CacheBreakpoint(**b) for b in extra["cache_breakpoints"]]
    req = LLMRequest.model_validate(raw_request)
    if "cache_breakpoints" in extra:
        req = req.model_copy(update={"extra": {**req.extra, "cache_breakpoints": extra["cache_breakpoints"]}})
    kind = sc["kind"]

    cancelled = {"class": "CancelledError", "message": "", "retryable": None, "classified": None}
    deltas: list[Any] = []

    async def call() -> dict[str, Any]:
        if kind == "stream":
            error = None
            stream = provider.stream_with_tools(req)
            try:
                async for item in stream:
                    deltas.append(item.model_dump(mode="json"))
                    if config.get("abandon_after_first"):
                        break
            except asyncio.CancelledError:
                error = cancelled
            except Exception as exc:
                error = python_error(exc)
            finally:
                try:
                    await stream.aclose()
                except asyncio.CancelledError:
                    error = error or cancelled
            return {"deltas": deltas, "error": error}
        try:
            if kind == "count":
                return {"count": await provider.count_request_tokens(req), "error": None}
            if kind == "text":
                response = await provider.complete_text(req)
            else:
                response = await provider.complete_structured(req, sc["schema"])
        except asyncio.CancelledError:
            return {"response": None, "count": None, "error": cancelled}
        except Exception as exc:
            return {"response": None, "count": None, "error": python_error(exc)}
        usage = response.usage
        return {
            "response": {
                "text": response.message.text,
                "stop_reason": response.stop_reason.value,
                "usage": {name: getattr(usage, name) for name in type(usage).model_fields},
            },
            "error": None,
        }

    try:
        task = asyncio.ensure_future(call())
        if config.get("cancel_after") is not None:
            await asyncio.sleep(config["cancel_after"])
            task.cancel()
        out = await task
        if "admission" in config or "on_usage" in config or "on_failure" in config or "pricing" in config:
            out["callbacks"] = hooks.log
        return out
    finally:
        await provider.aclose()


# ---------------------------------------------------------------------------
# Comparison.

_IGNORED_HEADERS = {"host", "user-agent", "accept", "accept-encoding", "connection", "content-length", "accept-language"}
_TAG = re.compile(r"call_[0-9a-f]{12}_")


def normalise(value: Any) -> Any:
    if isinstance(value, dict):
        return {k: normalise(v) for k, v in value.items() if v is not None}
    if isinstance(value, list):
        return [normalise(v) for v in value]
    if isinstance(value, str):
        return _TAG.sub("call_TAG_", value)
    if isinstance(value, float) and value == int(value) and abs(value) < 1e15:
        return float(value)
    return value


def request_view(seen: list[dict[str, Any]]) -> list[dict[str, Any]]:
    out = []
    for item in seen:
        try:
            body: Any = json.loads(item["body"])
        except ValueError:
            body = item["body"]
        out.append(
            {
                "path": item["path"],
                "headers": sorted(line for line in item["header_lines"] if line[0] not in _IGNORED_HEADERS),
                "body": body,
            }
        )
    return out


def keys_in_order(value: Any) -> Any:
    """The key order of every object, as a comparable structure."""
    if isinstance(value, dict):
        return [[k, keys_in_order(v)] for k, v in value.items()]
    if isinstance(value, list):
        return [keys_in_order(v) for v in value]
    return value


def round_waits(outcome: dict[str, Any]) -> None:
    """A wait computed from an HTTP date depends on the clock."""
    error = outcome.get("error") or {}
    classified = error.get("classified") or {}
    wait = classified.get("retry_after_seconds")
    if isinstance(wait, float) and wait > 30:
        classified["retry_after_seconds"] = round(wait / 10) * 10


def flatten(value: Any, prefix: str = "") -> dict[str, Any]:
    if isinstance(value, dict):
        out: dict[str, Any] = {}
        for k, v in value.items():
            out.update(flatten(v, f"{prefix}.{k}" if prefix else k))
        return out or {prefix: {}}
    if isinstance(value, list):
        out = {}
        for i, v in enumerate(value):
            out.update(flatten(v, f"{prefix}[{i}]"))
        return out or {prefix: []}
    return {prefix: value}


def differences(py: dict[str, Any], rs: dict[str, Any]) -> list[str]:
    a, b = flatten(py), flatten(rs)
    paths = sorted(set(a) | set(b))
    return [p for p in paths if a.get(p, "<absent>") != b.get(p, "<absent>")]


def field_of(path: str) -> str:
    """The field family of a difference path, as the exceptions file names it."""
    path = re.sub(r"\[\d+\]", "[]", path)
    return path


# ---------------------------------------------------------------------------
# The run.


async def run_all(args: argparse.Namespace) -> int:
    server = FakeServer()
    await server.start()
    exceptions = load_exceptions()
    results = []
    selected = [s for s in SCENARIOS if not args.only or s["name"] == args.only]
    with tempfile.TemporaryDirectory() as tmp:
        for sc in selected:
            server.arm(sc["server"])
            py_outcome = await run_python(sc, server.base_url)
            py_requests = request_view(server.seen)
            server.arm(sc["server"])
            path = Path(tmp) / f"{sc['name']}.json"
            path.write_text(json.dumps({"kind": sc["kind"], "spec": sc["spec"], "request": sc["request"], "schema": sc["schema"], "callbacks": sc.get("callbacks")}))
            proc = await asyncio.create_subprocess_exec(
                args.example, "--base-url", server.base_url, str(path), stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE
            )
            out, err = await proc.communicate()
            rs_requests = request_view(server.seen)
            try:
                rs_outcome = json.loads(out.decode().strip().splitlines()[-1])
            except (ValueError, IndexError):
                rs_outcome = {"crash": (out + err).decode(errors="replace")[-500:]}
            round_waits(py_outcome)
            round_waits(rs_outcome)
            py_view = normalise({"outcome": py_outcome, "requests": py_requests})
            rs_view = normalise({"outcome": rs_outcome, "requests": rs_requests})
            diffs = differences(py_view, rs_view)
            if py_view["requests"] and rs_view["requests"] and not [d for d in diffs if d.startswith("requests")]:
                # Equal as values: the order of keys is part of the request.
                if keys_in_order([r["body"] for r in py_requests]) != keys_in_order([r["body"] for r in rs_requests]):
                    diffs.append("requests.body<key order>")
            results.append({"name": sc["name"], "diffs": diffs, "python": py_view, "native": rs_view})
            if args.dump:
                print(json.dumps({"scenario": sc["name"], "python": py_view["outcome"], "native": rs_view["outcome"]}, indent=1)[:3000])
    server.server.close()
    return report(results, exceptions, args)


def load_exceptions() -> dict[str, dict[str, Any]]:
    if not EXCEPTIONS.exists():
        return {}
    data = tomllib.loads(EXCEPTIONS.read_text(encoding="utf-8"))
    return {e["scenario"]: e for e in data.get("exceptions", [])}


def report(results: list[dict[str, Any]], exceptions: dict[str, dict[str, Any]], args: argparse.Namespace) -> int:
    failures: list[str] = []
    excepted = 0
    for r in results:
        name, diffs = r["name"], r["diffs"]
        allowed = exceptions.get(name)
        if diffs and allowed is None:
            failures.append(f"DIFF   {name}: {', '.join(field_of(d) for d in diffs[:6])}{' ...' if len(diffs) > 6 else ''}")
            if args.show:
                for d in diffs:
                    print(f"       {d}\n         python: {flatten(r['python']).get(d, '<absent>')!r}\n         native: {flatten(r['native']).get(d, '<absent>')!r}")
            continue
        if allowed is not None:
            excepted += 1
            listed = set(allowed.get("fields", []))
            seen = {field_of(d) for d in diffs}
            if not diffs:
                failures.append(f"STALE  {name}: listed in the exceptions but equal now")
            elif not seen <= listed:
                failures.append(f"DIFF   {name}: differs beyond the listed fields: {sorted(seen - listed)}")
            elif listed - seen:
                failures.append(f"STALE  {name}: listed fields no longer differ: {sorted(listed - seen)}")
        print(f"{'ok  ' if not diffs else 'exc '}  {name}")
    unknown = sorted(set(exceptions) - {r["name"] for r in results}) if not args.only else []
    for name in unknown:
        failures.append(f"STALE  {name}: no such scenario")
    ratio = excepted / max(1, len(results))
    if ratio > CEILING and not args.only:
        failures.append(f"CEILING {excepted} of {len(results)} scenarios are excepted ({ratio:.0%} > {CEILING:.0%})")
    print()
    for line in failures:
        print(line)
    print(f"native-provider parity: {len(results)} scenarios, {len(results) - excepted - len([f for f in failures if f.startswith('DIFF')])} equal, {excepted} excepted ({ratio:.1%}), {len(failures)} failure(s)")
    return 1 if failures else 0


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--only")
    parser.add_argument("--show", action="store_true", help="print each difference with both values")
    # Where `cargo build` below puts the example: the target directory the
    # environment names, else the workspace's.
    target = Path(os.environ.get("CARGO_TARGET_DIR") or REPO / "target")
    parser.add_argument("--example", default=str(target / "debug" / "examples" / "parity"))
    parser.add_argument("--dump", action="store_true", help="print what both sides did, for each selected scenario")
    parser.add_argument("--inner", action="store_true")
    parser.add_argument("--list", action="store_true")
    args = parser.parse_args()
    if args.list:
        print(len(SCENARIOS))
        return 0
    if not args.inner:
        sys.path.insert(0, str(REPO / "export" / "scripts"))
        from _gate_golden import python_for  # noqa: PLC0415
        from _upstream import pinned_tree  # noqa: PLC0415

        tree = pinned_tree()
        subprocess.run(["cargo", "build", "-p", "protocore-openai", "--example", "parity"], cwd=REPO, check=True)
        env = {k: v for k, v in os.environ.items() if not k.startswith(("PYTHON", "VIRTUAL_ENV"))}
        env.update({"PYTHONDONTWRITEBYTECODE": "1", "PYTHONHASHSEED": "0", "PYTHONPATH": str(tree)})
        run = subprocess.run([python_for(None), "-P", __file__, "--inner", *sys.argv[1:]], env=env, cwd=REPO)
        return run.returncode
    return asyncio.run(run_all(args))


if __name__ == "__main__":
    raise SystemExit(main())
