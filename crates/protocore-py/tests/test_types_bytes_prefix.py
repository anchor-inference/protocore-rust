# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A ``bytes`` field read back from its dump: plain and ``base64:``-prefixed.

``WorkspaceUnit.content`` is written in JSON as ``base64:`` plus the standard
encoding, so a model that holds one reads the body back from that form. Every
other ``bytes`` field (``ToolResultImage.data``) is plain standard base64, and
reads as it did.
"""
from __future__ import annotations

import base64
import os
import subprocess
import sys
from pathlib import Path

import pytest

from protocore import _rs

BODY = b"\xff\xfe\x00\x80 binary body"
ENCODED = base64.b64encode(BODY).decode("ascii")


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    root = Path(__file__).resolve().parents[3]
    fields = dict(
        line.split("=", 1) for line in (root / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return root / "export" / "pinned" / fields["commit"].strip()


def test_the_pin_writes_a_workspace_body_with_the_prefix_and_this_reads_it_back() -> None:
    code = (
        "import sys, datetime, json\n"
        f"sys.path.insert(0, {str(_pinned_tree())!r})\n"
        "from protocore.contracts.workspace import WorkspaceUnit\n"
        "t = datetime.datetime(2026, 1, 1, tzinfo=datetime.timezone.utc)\n"
        "u = WorkspaceUnit(id='u', tenant_id='t', scope='session', scope_key='k', path='p',"
        f" size_bytes=1, sha256='x', created_at=t, updated_at=t, content={BODY!r})\n"
        "print(json.dumps(u.model_dump(mode='json')['content']))\n"
    )
    out = subprocess.run([sys.executable, "-P", "-c", code], capture_output=True, text=True,
                         env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1"})
    assert out.returncode == 0, out.stderr[-3000:]
    import json

    written = json.loads(out.stdout)
    assert written == "base64:" + ENCODED
    assert _rs._read_annotated(written, "bytes | None") == BODY


@pytest.mark.parametrize("annotation", ["bytes", "bytes | None"])
def test_a_prefixed_body_reads_as_the_bytes_it_encodes(annotation: str) -> None:
    assert _rs._read_annotated("base64:" + ENCODED, annotation) == BODY
    assert _rs._read_annotated("base64:", annotation) == b""


@pytest.mark.parametrize("annotation", ["bytes", "bytes | None"])
def test_a_plain_body_reads_as_it_did(annotation: str) -> None:
    assert _rs._read_annotated(ENCODED, annotation) == BODY
    assert _rs._read_annotated("", annotation) == b""


def test_none_and_non_text_are_left_alone() -> None:
    assert _rs._read_annotated(None, "bytes | None") is None
    assert _rs._read_annotated(b"raw", "bytes") is None
    assert _rs._read_annotated(3, "bytes") is None


def test_tool_result_image_data_is_unchanged() -> None:
    from protocore.contracts.types import ToolResultImage

    image = ToolResultImage(data=BODY)
    assert image.data == BODY
    assert ToolResultImage.model_validate(image.model_dump(mode="json")).data == BODY
    assert image.model_dump(mode="json")["data"] == ENCODED
    assert ToolResultImage.model_validate_json(image.model_dump_json()).data == BODY
