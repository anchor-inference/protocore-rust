# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The pure parts of ``protocore.runtime.context.session_compaction`` against the reference.

``EXPECTED`` is what the pinned Python module (5e0f073) answers for the cases
of ``cases()``: the transcript split and clipped, notes packed, sections
validated, the cut, the rendering of a history for the summariser, the
operator's passages, the settings and the hold policy. The wheel must answer
the same, value for value.
"""
import json

from protocore.contracts.types import *
from protocore.contracts.types import SYNTHETIC_RECOVERY_METADATA_KEY, COMPACTION_LEDGER_METADATA_KEY, COMPACTION_SUMMARY_METADATA_KEY, OPERATOR_WORDS_METADATA_KEY
from protocore.runtime.context import session_compaction as sc

def cases():
    out = {}
    out["split"] = [[t, n, sc.split_transcript(t, n)] for t, n in [
        ("abc", 10), ("aa\nbb\ncc", 5), ("x"*7, 3), ("a\nb", 0), ("", 3), ("ab\n\ncd\nefghij\nk", 4), ("héllo wörld\nñandú", 5), ("a\nb\nc\nd", 3), ("x"*10 + "\nyy", 4)]]
    out["clip"] = [[t, n, sc._clip_middle(t, n)] for t, n in [
        ("abcdef", 6), ("abcdefgh", 4), ("abcdefgh", 3), ("abcdefgh", 0), ("abcdefgh", -2), ("abc", 1), ("héllo wörld ñandú", 5)]]
    out["pack"] = [[n, l, sc._pack(n, l)] for n, l in [
        (["aaaa","bbbb","cccc","dd"], 6), (["a"]*5, 100), (["a"*10]*4, 5), ([], 5), (["xx"], 1), (["a","b","c"], 1)]]
    out["joined"] = [[n, sc._joined(n)] for n in [["x","","z"], [], ["a"]]]
    out["with_base"] = [[p, b, sc._with_base(p, b)] for p, b in [("", "b"), ("p", "b")]]
    S = ["Facts", "Open"]
    out["validate"] = [[s, S2, sc.validate_sections(s, S2)] for s, S2 in [
        ("## Facts\n## Open", S), ("## Facts\n", S), ("## Facts\n## Facts\n## Open", S), ("## Open\n## Facts", S), ("x", []),
        ("##   facts  \n## OPEN\t", S), ("## Facts x\n## Open", S), ("text\n## Facts\r\n## Open\r\n", S), ("## Facts\n## Open", ["Open questions"])]]
    def U(t, **m): return Message(role=MessageRole.user, content_blocks=[TextBlock(text=t)], metadata=m)
    def A(t): return Message(role=MessageRole.assistant, content_blocks=[TextBlock(text=t)])
    ex = lambda n: [U(f"task {n} " + "u"*40), Message(role=MessageRole.assistant, content_blocks=[TextBlock(text=f"look {n}"), ToolUseBlock(tool_call_id=f"c{n}", name="Read", arguments_json='{"p": 1}')]), Message(role=MessageRole.tool, content_blocks=[ToolResultBlock(tool_call_id=f"c{n}", content="res "+"r"*40, is_error=(n==1))]), A(f"answer {n}")]
    hist = ex(0) + ex(1) + ex(2) + ex(3)
    out["cut"] = [[a, b, sc.session_compaction_cut(hist, keep_recent_messages=a, keep_recent_tokens=b)] for a, b in [(0,0),(4,0),(5,0),(100,0),(0,40),(0,10),(0,10000),(6,30),(-1,0)]]
    summ = U("<compacted-turn id='x' k='v'>\nS1\n</compacted-turn>", **{COMPACTION_SUMMARY_METADATA_KEY: True})
    led = U("LEDGER", **{COMPACTION_LEDGER_METADATA_KEY: {"v": 1}})
    nudge = U("NUDGE", **{SYNTHETIC_RECOVERY_METADATA_KEY: "terminal_tool_nudge"})
    note = U("woke up " + "w"*50, **{OPERATOR_WORDS_METADATA_KEY: False})
    sysm = Message(role=MessageRole.system, content_blocks=[TextBlock(text="sys")])
    think = Message(role=MessageRole.assistant, content_blocks=[ThinkingBlock(text="hmm"), TextBlock(text="  spaced  ")])
    mixed = [summ, summ, sysm, *ex(0), led, nudge, note, think, summ, U("  "), *ex(1)]
    r = sc.render_for_summary(mixed)
    out["render"] = [r.previous, r.transcript]
    r = sc.render_for_summary(mixed, settings=sc.SessionCompactionSettings(assistant_chars=4, note_chars=10, tool_argument_chars=3, tool_result_chars=5))
    out["render_small"] = [r.previous, r.transcript]
    out["leading"] = [sc.leading_summaries(mixed), sc.leading_summaries([]), sc.leading_summaries(ex(0))]
    out["users_turn"] = [sc._is_users_turn(m) for m in [*ex(0), led, note, summ, U("x", **{OPERATOR_WORDS_METADATA_KEY: True}), U("x", **{OPERATOR_WORDS_METADATA_KEY: ["a"]})]]
    out["summary_text"] = [sc._summary_text(summ), sc._summary_text(U("<compacted-turn>\n a \n</compacted-turn>"))]
    words = [U("first words"), U("second", **{OPERATOR_WORDS_METADATA_KEY: ["p1", " p2 ", "", "p1"]}), U("first words"), note, led]
    out["passages"] = [[k, sc._operator_passages(words, k)] for k in (0, 1, 2, 5, 400)]
    s = sc.SessionCompactionSettings()
    out["settings"] = [[w, s.words_for(w)] for w in (0, -5, 1000, 400000, 10**7)] + [[w, s.output_tokens_for(w)] for w in (0, 1200, 10000, 10**6)]
    p = sc.SummaryPrompts(sections=("A","B"))
    out["rules"] = p.rules()
    out["rules_brace"] = sc.SummaryPrompts(sections=("A",), section_rules="x {headings} {other} {{y}}").rules()
    pol = sc.CompactionHoldPolicy(retry_seconds=60.0, retry_max_seconds=200.0)
    h = None; chain = []
    for now in (0.0, 100.0, 300.0, 400.0):
        h = pol.after_failure(h, prompt_tokens=1000, now=now); chain.append(h.to_dict())
    out["hold_chain"] = chain
    d = sc.CompactionHoldPolicy()
    out["holds"] = [d.holds(sc.CompactionHold(1000, 1, u, "failed"), prompt_tokens=pt, window=10000, now=n) for u, pt, n in [(100.0, 1050, 50.0), (100.0, 1050, 150.0), (100.0, 2000, 50.0), (None, 1050, 1e9)]] + [d.holds(None, prompt_tokens=1, window=1, now=0.0)]
    ap = d.after_pass(None, prompt_before=1000, prompt_after=950, trigger_tokens=5000)
    out["after_pass"] = [ap.to_dict() if ap else None, (d.after_pass(ap, prompt_before=1000, prompt_after=500, trigger_tokens=5000) or None), d.after_pass(None, prompt_before=1000, prompt_after=6000, trigger_tokens=5000).to_dict()]
    out["hold_from"] = [sc.CompactionHold.from_dict(x) is not None for x in ({"prompt_tokens": "5", "failures": 1.9, "until": "3", "reason": 1}, {"prompt_tokens": 1}, None, {"prompt_tokens": object(), "failures": 1, "until": None, "reason": "x"}, {"prompt_tokens": 1, "failures": 2, "until": None, "reason": "r"})]
    out["hold_from_val"] = repr(sc.CompactionHold.from_dict({"prompt_tokens": "5", "failures": 1.9, "until": "3", "reason": 1}))
    out["repr"] = [repr(sc.Summariser(object, "m")).replace("<class 'object'>", "OBJ"), repr(sc.CompactionProgress("x")), repr(sc.SummaryInput("a", "b")), repr(sc.Summariser(1, "m", "lab").name), sc.Summariser(1, "m").name]
    return out


EXPECTED = json.loads(r'''
{
 "after_pass": [
  {
   "failures": 1,
   "prompt_tokens": 950,
   "reason": "freed_little",
   "until": null
  },
  null,
  {
   "failures": 1,
   "prompt_tokens": 6000,
   "reason": "freed_little",
   "until": null
  }
 ],
 "clip": [
  [
   "abcdef",
   6,
   "abcdef"
  ],
  [
   "abcdefgh",
   4,
   "ab \u2026 [4 chars left out] \u2026 gh"
  ],
  [
   "abcdefgh",
   3,
   "a \u2026 [5 chars left out] \u2026 h"
  ],
  [
   "abcdefgh",
   0,
   " \u2026 [8 chars left out] \u2026 abcdefgh"
  ],
  [
   "abcdefgh",
   -2,
   "abcdefg \u2026 [10 chars left out] \u2026 bcdefgh"
  ],
  [
   "abc",
   1,
   " \u2026 [2 chars left out] \u2026 abc"
  ],
  [
   "h\u00e9llo w\u00f6rld \u00f1and\u00fa",
   5,
   "h\u00e9 \u2026 [12 chars left out] \u2026 d\u00fa"
  ]
 ],
 "cut": [
  [
   0,
   0,
   16
  ],
  [
   4,
   0,
   12
  ],
  [
   5,
   0,
   8
  ],
  [
   100,
   0,
   0
  ],
  [
   0,
   40,
   8
  ],
  [
   0,
   10,
   12
  ],
  [
   0,
   10000,
   0
  ],
  [
   6,
   30,
   8
  ],
  [
   -1,
   0,
   16
  ]
 ],
 "hold_chain": [
  {
   "failures": 1,
   "prompt_tokens": 1000,
   "reason": "failed",
   "until": 60.0
  },
  {
   "failures": 2,
   "prompt_tokens": 1000,
   "reason": "failed",
   "until": 220.0
  },
  {
   "failures": 3,
   "prompt_tokens": 1000,
   "reason": "failed",
   "until": 500.0
  },
  {
   "failures": 4,
   "prompt_tokens": 1000,
   "reason": "failed",
   "until": 600.0
  }
 ],
 "hold_from": [
  true,
  false,
  false,
  false,
  true
 ],
 "hold_from_val": "CompactionHold(prompt_tokens=5, failures=1, until=3.0, reason='1')",
 "holds": [
  true,
  false,
  false,
  true,
  false
 ],
 "joined": [
  [
   [
    "x",
    "",
    "z"
   ],
   "<part 1>\nx\n</part 1>\n\n<part 3>\nz\n</part 3>"
  ],
  [
   [],
   ""
  ],
  [
   [
    "a"
   ],
   "<part 1>\na\n</part 1>"
  ]
 ],
 "leading": [
  2,
  0,
  0
 ],
 "pack": [
  [
   [
    "aaaa",
    "bbbb",
    "cccc",
    "dd"
   ],
   6,
   [
    [
     "aaaa",
     "bbbb"
    ],
    [
     "cccc",
     "dd"
    ]
   ]
  ],
  [
   [
    "a",
    "a",
    "a",
    "a",
    "a"
   ],
   100,
   [
    [
     "a",
     "a",
     "a",
     "a",
     "a"
    ]
   ]
  ],
  [
   [
    "aaaaaaaaaa",
    "aaaaaaaaaa",
    "aaaaaaaaaa",
    "aaaaaaaaaa"
   ],
   5,
   [
    [
     "aaaaaaaaaa",
     "aaaaaaaaaa"
    ],
    [
     "aaaaaaaaaa",
     "aaaaaaaaaa"
    ]
   ]
  ],
  [
   [],
   5,
   []
  ],
  [
   [
    "xx"
   ],
   1,
   [
    [
     "xx"
    ]
   ]
  ],
  [
   [
    "a",
    "b",
    "c"
   ],
   1,
   [
    [
     "a",
     "b"
    ],
    [
     "c"
    ]
   ]
  ]
 ],
 "passages": [
  [
   0,
   []
  ],
  [
   1,
   [
    "first words"
   ]
  ],
  [
   2,
   [
    "p1",
    "first words"
   ]
  ],
  [
   5,
   [
    "p2",
    "p1",
    "first words"
   ]
  ],
  [
   400,
   [
    "p2",
    "p1",
    "first words"
   ]
  ]
 ],
 "render": [
  "S1\n\nS1",
  "[user] task 0 uuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuu\n[assistant] look 0\n[tool call] Read {\"p\": 1}\n[tool result] res rrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrr\n[assistant] answer 0\n[note] woke up wwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwww\n[assistant] spaced\n[summary of earlier turns] S1\n[user] task 1 uuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuu\n[assistant] look 1\n[tool call] Read {\"p\": 1}\n[tool result ERROR] res rrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrr\n[assistant] answer 1"
 ],
 "render_small": [
  "S1\n\nS1",
  "[user] task 0 uuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuu\n[assistant] lo \u2026 [2 chars left out] \u2026  0\n[tool call] Read { \u2026 [5 chars left out] \u2026 }\n[tool result] re \u2026 [39 chars left out] \u2026 rr\n[assistant] an \u2026 [4 chars left out] \u2026  0\n[note] woke  \u2026 [48 chars left out] \u2026 wwwww\n[assistant] sp \u2026 [2 chars left out] \u2026 ed\n[summary of earlier turns] S1\n[user] task 1 uuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuuu\n[assistant] lo \u2026 [2 chars left out] \u2026  1\n[tool call] Read { \u2026 [5 chars left out] \u2026 }\n[tool result ERROR] re \u2026 [39 chars left out] \u2026 rr\n[assistant] an \u2026 [4 chars left out] \u2026  1"
 ],
 "repr": [
  "Summariser(provider=OBJ, model='m', label='')",
  "CompactionProgress(stage='x', parts_total=0, parts_done=0, summariser='')",
  "SummaryInput(previous='a', transcript='b')",
  "'lab'",
  "m"
 ],
 "rules": "Markdown with exactly these level-2 sections, each once, in this order: ## A \u00b7 ## B. Instructions: every rule, preference and boundary the user stated that still applies, in the user's words. Facts: what stays true \u2014 paths, hosts, commands that worked, decisions and their reasons. Progress: one entry per task or topic, with what was done, what is in progress and the exact next step. Open questions: what the transcript does not show; a missing result means the outcome is unknown, not that it happened. Identifiers: every path, id, URL, number or name later work may need, exactly as it appeared. Never write a secret value; name where it is kept instead.",
 "rules_brace": "x ## A {other} {y}",
 "settings": [
  [
   0,
   1200
  ],
  [
   -5,
   1200
  ],
  [
   1000,
   1200
  ],
  [
   400000,
   4000
  ],
  [
   10000000,
   8000
  ],
  [
   0,
   6000
  ],
  [
   1200,
   6000
  ],
  [
   10000,
   31000
  ],
  [
   1000000,
   32000
  ]
 ],
 "split": [
  [
   "abc",
   10,
   [
    "abc"
   ]
  ],
  [
   "aa\nbb\ncc",
   5,
   [
    "aa",
    "bb",
    "cc"
   ]
  ],
  [
   "xxxxxxx",
   3,
   [
    "xxx",
    "xxx",
    "x"
   ]
  ],
  [
   "a\nb",
   0,
   [
    "a",
    "b"
   ]
  ],
  [
   "",
   3,
   [
    ""
   ]
  ],
  [
   "ab\n\ncd\nefghij\nk",
   4,
   [
    "ab\n",
    "cd",
    "efgh",
    "ij",
    "k"
   ]
  ],
  [
   "h\u00e9llo w\u00f6rld\n\u00f1and\u00fa",
   5,
   [
    "h\u00e9llo",
    " w\u00f6rl",
    "d",
    "\u00f1and\u00fa"
   ]
  ],
  [
   "a\nb\nc\nd",
   3,
   [
    "a",
    "b",
    "c",
    "d"
   ]
  ],
  [
   "xxxxxxxxxx\nyy",
   4,
   [
    "xxxx",
    "xxxx",
    "xx",
    "yy"
   ]
  ]
 ],
 "summary_text": [
  "S1",
  "a"
 ],
 "users_turn": [
  true,
  false,
  false,
  false,
  false,
  false,
  false,
  true,
  false
 ],
 "validate": [
  [
   "## Facts\n## Open",
   [
    "Facts",
    "Open"
   ],
   ""
  ],
  [
   "## Facts\n",
   [
    "Facts",
    "Open"
   ],
   "section '## Open' appears 0 times (expected once)"
  ],
  [
   "## Facts\n## Facts\n## Open",
   [
    "Facts",
    "Open"
   ],
   "section '## Facts' appears 2 times (expected once)"
  ],
  [
   "## Open\n## Facts",
   [
    "Facts",
    "Open"
   ],
   "sections are out of order"
  ],
  [
   "x",
   [],
   ""
  ],
  [
   "##   facts  \n## OPEN\t",
   [
    "Facts",
    "Open"
   ],
   ""
  ],
  [
   "## Facts x\n## Open",
   [
    "Facts",
    "Open"
   ],
   "section '## Facts' appears 0 times (expected once)"
  ],
  [
   "text\n## Facts\r\n## Open\r\n",
   [
    "Facts",
    "Open"
   ],
   ""
  ],
  [
   "## Facts\n## Open",
   [
    "Open questions"
   ],
   "section '## Open questions' appears 0 times (expected once)"
  ]
 ],
 "with_base": [
  [
   "",
   "b",
   "b"
  ],
  [
   "p",
   "b",
   "<previous-summary>\np\n</previous-summary>\n\nb"
  ]
 ]
}
''')


def test_the_pure_functions_answer_as_the_reference_does() -> None:
    got = json.loads(json.dumps(cases(), sort_keys=True, default=str))
    for name in EXPECTED:
        assert got[name] == EXPECTED[name], name
    assert got.keys() == EXPECTED.keys()


def test_a_session_compaction_is_a_frozen_dataclass_of_the_pin() -> None:
    import dataclasses

    assert [f.name for f in dataclasses.fields(sc.SessionCompaction)] == [
        "summary", "summary_text", "source", "carried", "tail", "summariser",
        "failures", "parts", "merge_rounds", "section_problem", "reason",
    ]
    hold = sc.CompactionHold(1, 2, None, "failed")
    assert dataclasses.replace(hold, failures=5).failures == 5
    assert dataclasses.asdict(hold) == {"prompt_tokens": 1, "failures": 2, "until": None, "reason": "failed"}
    try:
        hold.failures = 3  # type: ignore[misc]
    except dataclasses.FrozenInstanceError:
        pass
    else:
        raise AssertionError("a frozen dataclass takes no assignment")
    assert sc.Summariser("p", "m") == sc.Summariser("p", "m")
    assert hash(sc.Summariser("p", "m")) == hash(sc.Summariser("p", "m"))


def test_the_init_binds_arguments_as_a_dataclass_does() -> None:
    import pytest

    with pytest.raises(TypeError, match="missing 2 required positional arguments: 'previous' and 'transcript'"):
        sc.SummaryInput()
    with pytest.raises(TypeError, match="unexpected keyword argument 'nope'"):
        sc.SummaryInput("a", "b", nope=1)
    with pytest.raises(TypeError, match="multiple values for argument 'previous'"):
        sc.SummaryInput("a", previous="b")
    assert sc.CompactionProgress("merging", parts_done=2).parts_done == 2
