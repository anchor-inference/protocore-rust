# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""What the native model's ``__init__`` costs, and when it is there.

The pin's models have an ``__init__`` of their own always; a native model has none until a class with an
``__init__`` of its own is made (``super().__init__(**data)`` reaches it), answers a construction of the
native class itself without a second Python frame, and gets none back when the last such class is freed.
The cases that need a process without such a class run in a process of their own.
"""
from __future__ import annotations

import json
import subprocess
import sys


def run(code: str) -> dict:
    """``code`` in a fresh interpreter of the wheel; it prints one JSON object."""
    out = subprocess.run([sys.executable, "-P", "-c", code], capture_output=True, text=True,
                         env={"PYTHONDONTWRITEBYTECODE": "1", "PATH": ""})
    assert out.returncode == 0, out.stderr[-3000:]
    return json.loads(out.stdout)


def test_no_class_with_an_init_of_its_own_leaves_the_native_constructors_alone() -> None:
    answer = run("""
import json
from protocore.contracts.types import Message
print(json.dumps({"own": "__init__" in vars(Message)}))
""")
    assert answer == {"own": False}


def test_the_native_init_goes_with_the_last_class_that_needed_it() -> None:
    """The ``__init__`` a native model is given for ``super().__init__()`` stays while a class with an
    ``__init__`` of its own lives, and a construction of the native class costs it only then: the wrapper was
    never taken off, so a process that made such a class once paid for it to the end."""
    answer = run("""
import gc, json
from protocore.contracts.types import Message

def make():
    class Mine(Message):
        def __init__(self, **data):
            super().__init__(**data)
    class Other(Message):
        def __init__(self, **data):
            super().__init__(**data)
    return Mine(role="user"), Other(role="user"), Mine, Other

out = {"before": "__init__" in vars(Message)}
made, other, Mine, Other = make()
out["alive"] = "__init__" in vars(Message)
del Mine, made
gc.collect()
out["one left"] = "__init__" in vars(Message)
other.__init__(role="user")
del Other, other
gc.collect()
out["none left"] = "__init__" in vars(Message)

class Again(Message):
    def __init__(self, **data):
        super().__init__(**data)

out["again"] = "__init__" in vars(Message) and Again(role="assistant").role.value
print(json.dumps(out))
""")
    assert answer == {"before": False, "alive": True, "one left": True, "none left": False, "again": "assistant"}


def test_a_construction_of_a_native_model_runs_one_python_function_while_a_class_with_an_init_lives() -> None:
    """The native model's ``__init__`` that ``type.__call__`` runs after each constructor answers
    ``None`` itself, without a second Python frame (``_shim_init``) and without the lookups of the class's dictionary."""
    from protocore.contracts.types import Message

    class Mine(Message):
        def __init__(self, **data):
            super().__init__(**data)

    class Plain(Message):
        pass

    assert "__init__" in vars(Message)
    for build in (lambda: Message(role="user", content="x"), lambda: Plain(role="user", content="q"),
                  lambda: Message.model_validate({"role": "user"}), lambda: Message.model_construct(role="user")):
        calls: list[str] = []

        def profile(frame, event, arg, calls=calls):
            if event == "call":
                calls.append(frame.f_code.co_name)

        build()
        sys.setprofile(profile)
        try:
            build()
        finally:
            sys.setprofile(None)
        # The lambda is the call of the build; the native model's __init__ answers by itself.
        assert "_shim_init" not in calls and calls.count("__init__") <= 1, calls
    # And a construction of the class that has an __init__ of its own is not made slower by it.
    assert Mine(role="user").role.value == "user"


#: A class with an ``__init__`` of its own that is dead and not collected (a class is a cycle: only the cyclic
#: collector frees it, wherever the interpreter next allocates), then the collector run at a chosen step of
#: making the next class: ``before`` is the step (``_watch`` or ``_install_init``) it runs at the entry of.
DEAD_CLASS_AT_A_STEP = """
import gc, json
from protocore.contracts.types import Message

def dead():
    class A(Message):
        def __init__(self, **data):
            super().__init__(**data)
    return A.__dict__["__new__"].__globals__

gc.disable()
module = dead()
real = module[{step!r}]

def collecting(*args):
    gc.collect()
    return real(*args)

module[{step!r}] = collecting
try:
    class B(Message):
        def __init__(self, **data):
            super().__init__(**data)
finally:
    module[{step!r}] = real
gc.enable()
out = {{"shim": "__init__" in vars(Message)}}
try:
    out["built"] = B(role="user").role.value
except Exception as error:
    out["built"] = type(error).__name__
print(json.dumps(out))
"""


def test_a_class_freed_while_the_next_one_is_made_leaves_the_native_init_it_needs() -> None:
    """The collector frees the dead class ``A`` in the middle of making ``B``, at the entry of either step
    of it. ``B`` was counted after the native model's ``__init__`` was found in place, so ``A``'s going
    saw one class and took the ``__init__`` off, and every construction of ``B`` failed (``TypeError``:
    ``object.__init__`` takes no keywords) until another class with an ``__init__`` of its own was made."""
    for step in ("_watch", "_install_init"):
        answer = run(DEAD_CLASS_AT_A_STEP.format(step=step))
        assert answer == {"shim": True, "built": "user"}, (step, answer)


def test_classes_made_and_freed_with_the_collector_running_all_the_time_are_all_built() -> None:
    answer = run("""
import gc, json
from protocore.contracts.types import Message

gc.set_threshold(1)
built = 0
for number in range(300):
    class Mine(Message):
        def __init__(self, **data):
            super().__init__(**data)
    built += Mine(role="user").role.value == "user"
    if number % 3 == 0:
        del Mine
gc.set_threshold(700)
print(json.dumps({"built": built}))
""")
    assert answer == {"built": 300}
