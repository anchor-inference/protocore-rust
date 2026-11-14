# End-to-end scenarios

`tests/e2e/` drives `QueryEngine` the way a host does - constructor, `run`,
`rearm`, `stop`, `answer_pending`, `snapshot`, `resume_from_snapshot` - over a
real OpenAI-compatible endpoint, with both providers of the wheel
(`native`: `NativeOpenAICompatibleProvider`, `python`: the facade's
`OpenAICompatibleProvider`). The files read no private attribute, so they run
unchanged on the upstream package (`pip install protocore`), where the
`native` parameters are skipped; that is how the two are compared.

The directory is outside the default `testpaths`. It needs `aiohttp` and
`psutil` besides the `dev` extra.

```bash
pytest tests/e2e                                   # the scenarios that need no model
PROTOCORE_LIVE_BASE_URL=http://host:9000/v1 \
PROTOCORE_LIVE_MODEL=Qwen3.6 pytest tests/e2e      # and the ones marked live
PROTOCORE_E2E_OUT=out/ pytest tests/e2e            # every outcome appended to out/results.jsonl
```

| File | Endpoint | What it holds |
|---|---|---|
| `test_dialogue.py` | live | 20 turns on one engine, four tools (read, list, compute, AskUser answered by the host): every turn settles, every call has its result, the user's messages in order, usage on every round, answers that use the tools |
| `test_stream_cancel.py` | fake and live | a stream stopped after five deltas by `stop()` or by cancelling the driving task: the task ends at once, no task left, the connection closed under the server, the next turn as upstream (a stopped engine stays stopped; a new engine on the same provider answers) |
| `test_provider_failures.py` | fake | 500, 503, 429 + `Retry-After`, 400, 401, a connection cut before the status line and mid-stream, silence before the first byte (once, always), a stream with a line that is not JSON, an empty body, a stream of `[DONE]` only: the outcome equals `EXPECTED`, measured on the upstream provider |
| `test_concurrency.py` | fake and live | 50 engines x 10 turns on one loop and one provider: no answer or request of one engine in another, every call paired, p50/p95 of a turn; a watchdog ends a deadlocked process with every thread's stack |
| `test_soak.py` | fake and live | 8 000 turns on the fake server (`PROTOCORE_SOAK_TURNS`), 2 000 live (`PROTOCORE_SOAK_LIVE_TURNS`), a new engine every 50: `RssAnon`, descriptors, tasks and threads sampled every 100 turns; after a warm-up of 5 000 turns (`PROTOCORE_SOAK_WARMUP`; half the run when it is shorter) the least-squares slope of `RssAnon` is at most 0.5 KiB per turn (`PROTOCORE_SOAK_RSS_SLOPE_KIB`) and descriptors and tasks do not grow |
| `test_snapshot_resume.py` | fake and live | 50 turns, `snapshot()` as JSON, resumed by another interpreter (`PROTOCORE_E2E_RESUME_PYTHON`: another installation): the same history block for block, and the next turn sees the whole conversation |
| `test_compaction_live.py` | live | 24 turns in an 8 192-token window with the model as its own summariser: all three tiers ran, prompts inside the window, a fact of the first turn still answered |

The fake server (`_fake_server.py`) is `aiohttp` on its own thread and loop,
on a real socket: the provider under test reaches it exactly as it reaches a
model server, keep-alive and chunked streams included.
