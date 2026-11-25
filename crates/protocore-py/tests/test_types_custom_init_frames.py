# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""What a class with an ``__init__`` of its own needs to give its body the built instance, and what a failure
to give it says.

Before 3.13 the call of ``super().__init__()`` writes the locals of the body's frames back through ``ctypes``;
3.13 and later write through the frame's locals view. A frame that cannot be changed keeps the stand-in, which
forwards, and a warning says so.
"""
from __future__ import annotations

import sys
import threading
import warnings
from pathlib import Path

import pytest

from pin_compare import answers as ask, pinned_tree, reference_python

PROBE = Path(__file__).with_name("test_types_custom_init_ctypes_probe.py")


def test_a_class_is_refused_where_ctypes_is_needed_and_missing() -> None:
    """Before 3.13 the call of ``super().__init__()`` gives the body its instance through ``ctypes``. Without
    it the class is refused when it is made (``UnbuiltError`` naming ``ctypes``), not built with a body whose
    ``type(self) is Cls`` is false and no word of it. The pin needs no ``ctypes`` and makes the class."""
    pin = ask(reference_python(), PROBE, str(pinned_tree()))
    wheel = ask(sys.executable, PROBE)
    assert pin == {"built": "user", "class": "made", "type is class": True}
    if sys.version_info >= (3, 13):
        assert wheel == pin
    else:
        assert wheel == {"class": ["UnbuiltError", True]}


def test_a_frame_that_cannot_be_given_the_instance_is_said_so() -> None:
    """A frame the call came from that cannot be changed keeps the stand-in, which forwards to the instance;
    the difference is not silent: a ``RuntimeWarning`` names it."""
    from protocore.contracts.types import Message

    class Mine(Message):
        def __init__(self, **data):
            super().__init__(**data)

    constructor = Mine.__dict__["__new__"]
    constructor = getattr(constructor, "__func__", constructor)
    module = constructor.__globals__
    real = module["_bound"]

    def refuses(frame, standin, instance):
        raise RuntimeError("no")

    module["_bound"] = refuses
    try:
        with pytest.warns(RuntimeWarning, match=r"frame\(s\) of the __init__ of Mine .* still hold the stand-in"):
            made = Mine(role="user")
    finally:
        module["_bound"] = real
    assert made.role.value == "user"
    with warnings.catch_warnings():
        warnings.simplefilter("error")
        assert Mine(role="user").role.value == "user"



def test_frames_that_no_stack_leads_to_are_said_so() -> None:
    """The call of ``super().__init__()`` is made where the stack does not lead to the frame that runs the
    body (a body that runs in a greenlet and a call made in another one: a greenlet's chain ends at its own
    top, and no thread's stack has the frame): the frames of the body keep the stand-in, which forwards, and a
    ``RuntimeWarning`` says so. Nothing said was a silent difference (``type(self) is Cls`` false there)."""
    from protocore.contracts.types import Message

    def suspended():
        yield sys._getframe()

    elsewhere = suspended()
    frame = next(elsewhere)  # a frame that is on no stack: the generator is suspended

    class Mine(Message):
        def __init__(self, **data):
            # What a greenlet makes of the stack: the call is made where the frame that runs this body is on
            # no stack above it and on no other thread's (here: the frame the stand-in holds is another one).
            object.__setattr__(self, "_origin", frame)
            worker = threading.Thread(target=lambda: Message.__init__(self, **data))
            worker.start()
            worker.join()

    with pytest.warns(RuntimeWarning, match=r"frames of the __init__ of Mine were not found .*still hold the stand-in"):
        made = Mine(role="user")
    assert made.role.value == "user"
    elsewhere.close()


def test_the_frame_a_body_runs_in_is_let_go_of_when_it_returns() -> None:
    """The stand-in holds the frame of its body for ``_rebind``, and the frame holds the stand-in: the pair is
    let go of when the body returns, so a stand-in a body kept does not keep a frame (and what it holds) alive."""
    from protocore.contracts.types import Message

    kept: list = []

    class Mine(Message):
        def __init__(self, **data):
            kept.append(self)
            super().__init__(**data)

    Mine(role="user")
    assert object.__getattribute__(kept[0], "_origin") is None
