#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Parsing a streamed answer of 10 000 deltas: the pinned adapter against the native one.

Both sides get the same bytes - the body of a chat-completions stream, in 4 KiB
pieces as a socket hands them over, read through the line splitting, the event splitting, the JSON parse and the
assembler, with no network in between - and are timed for the same work.
Two shapes: ``text`` (10 000 content deltas) and ``calls`` (one tool call
whose arguments arrive in 10 000 pieces).

    python3 export/gate/native_provider/bench_stream.py [--runs 7] [--deltas 10000]

Runs the pinned side in the gate's reference interpreter and the native side
from ``target/release/examples/bench_stream`` (``cargo build --release -p
protocore-openai --example bench_stream``), prints the median of the runs of
each and the ratio.
"""
from __future__ import annotations

import argparse
import asyncio
import json
import os
import statistics
import subprocess
import sys
import time
from pathlib import Path

REPO = Path(__file__).resolve().parents[3]


def body(shape: str, deltas: int) -> bytes:
    out = []
    if shape == "text":
        for n in range(deltas):
            out.append({"choices": [{"index": 0, "delta": {"content": f"tok{n} "}, "finish_reason": None}]})
        out.append({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]})
    else:
        out.append({"choices": [{"index": 0, "delta": {"tool_calls": [{"index": 0, "id": "call_1", "type": "function", "function": {"name": "f", "arguments": ""}}]}, "finish_reason": None}]})
        for n in range(deltas):
            piece = '{"k": ' if n == 0 else (f'"v{n}", "k{n}": ' if n < deltas - 1 else f'"v{n}"}}')
            out.append({"choices": [{"index": 0, "delta": {"tool_calls": [{"index": 0, "function": {"arguments": piece}}]}, "finish_reason": None}]})
        out.append({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]})
    out.append({"choices": [], "usage": {"prompt_tokens": 100, "completion_tokens": deltas}})
    text = "".join(f"data: {json.dumps(event)}\n\n" for event in out) + "data: [DONE]\n\n"
    return text.encode()


async def python_parse(raw: bytes) -> int:
    from protocore.providers.openai_compat.stream import StreamAssembler, normalize_usage, sse_events

    from httpx._decoders import LineDecoder

    async def lines():
        # What `Response.aiter_lines` does with 4 KiB pieces off a socket.
        decoder = LineDecoder()
        for at in range(0, len(raw), 4096):
            for line in decoder.decode(raw[at : at + 4096].decode()):
                yield line
        for line in decoder.flush():
            yield line

    assembler = StreamAssembler()
    count = 0
    async for data in sse_events(lines()):
        if data is None:
            continue
        if data.strip() == "[DONE]":
            break
        chunk = json.loads(data)
        count += len(assembler.feed(chunk))
    count += len(assembler.close())
    normalize_usage(assembler.usage or {})
    return count


def inner(args: argparse.Namespace) -> None:
    result = {}
    for shape in ("text", "calls"):
        raw = body(shape, args.deltas)
        times = []
        produced = 0
        for _ in range(args.runs):
            started = time.perf_counter()
            produced = asyncio.run(python_parse(raw))
            times.append(time.perf_counter() - started)
        result[shape] = {"median_ms": statistics.median(times) * 1000, "deltas": produced, "bytes": len(raw)}
    print(json.dumps(result))


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--runs", type=int, default=7)
    parser.add_argument("--deltas", type=int, default=10_000)
    parser.add_argument("--inner", action="store_true")
    args = parser.parse_args()
    if args.inner:
        inner(args)
        return 0
    sys.path.insert(0, str(REPO / "export" / "scripts"))
    from _gate_golden import python_for  # noqa: PLC0415
    from _upstream import pinned_tree  # noqa: PLC0415

    env = {k: v for k, v in os.environ.items() if not k.startswith(("PYTHON", "VIRTUAL_ENV"))}
    env.update({"PYTHONDONTWRITEBYTECODE": "1", "PYTHONHASHSEED": "0", "PYTHONPATH": str(pinned_tree())})
    pin = json.loads(subprocess.run([python_for(None), "-P", __file__, "--inner", "--runs", str(args.runs), "--deltas", str(args.deltas)], env=env, cwd=REPO, check=True, capture_output=True).stdout)
    native = json.loads(subprocess.run([str(REPO / "target" / "release" / "examples" / "bench_stream"), str(args.runs), str(args.deltas)], cwd=REPO, check=True, capture_output=True).stdout)
    print(f"{'shape':<8}{'bytes':>10}{'deltas out':>12}{'pin ms':>10}{'native ms':>11}{'speed-up':>10}")
    for shape in ("text", "calls"):
        p, n = pin[shape], native[shape]
        same = "" if p["deltas"] == n["deltas"] else f"  (deltas differ: pin {p['deltas']}, native {n['deltas']})"
        print(f"{shape:<8}{p['bytes']:>10}{n['deltas']:>12}{p['median_ms']:>10.2f}{n['median_ms']:>11.2f}{p['median_ms'] / n['median_ms']:>9.1f}x{same}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
