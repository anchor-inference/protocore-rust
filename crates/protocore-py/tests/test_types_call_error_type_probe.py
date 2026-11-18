# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The bad calls ``test_types_call_error_type.py`` makes of every public callable.

Run as a script with the pinned checkout's path first, it reads the pin's
signature of every public function and class of every module and writes the
calls that signature refuses (a required argument left out, one positional
argument too many, an unknown keyword, both, too many with a keyword-only one
named) to a JSON file. Run without it, against the installed wheel, it makes
those calls of the native callables and writes what each raised. Collected by
pytest it asks nothing.

usage: probe.py <pinned tree> <cases.json> <answers.json>   (the pin)
       probe.py <cases.json> <answers.json>                   (the wheel)
"""
from __future__ import annotations

import importlib
import inspect
import json
import pkgutil
import sys
import types
import warnings

warnings.simplefilter("ignore")


def _modules(package: object) -> list[str]:
    names = []
    for info in pkgutil.walk_packages(package.__path__, "protocore."):  # type: ignore[attr-defined]
        if any(part in info.name for part in (".testing", "tests_support.", ".conformance", "_rs")):
            continue
        names.append(info.name)
    return sorted(names)


def _native(obj: object) -> bool:
    if isinstance(obj, types.BuiltinFunctionType):
        return True
    if isinstance(obj, type):
        for dunder in ("__init__", "__new__"):
            for klass in obj.__mro__:
                if dunder in vars(klass):
                    member = vars(klass)[dunder]
                    if isinstance(member, (types.FunctionType, classmethod, staticmethod)):
                        return False
                    if klass is object:
                        break
                    return True
    return False


def _outcome(call: object) -> tuple[str, str]:
    try:
        call()  # type: ignore[operator]
    except BaseException as error:  # noqa: BLE001 - every outcome is recorded
        return type(error).__name__, str(error)
    return "returned", ""


def _cases(package: object) -> list[tuple[str, str, int, dict]]:
    cases = []
    for name in _modules(package):
        try:
            module = importlib.import_module(name)
        except BaseException:  # noqa: BLE001 - a module that does not import has no cases
            continue
        for attr, obj in vars(module).items():
            if attr.startswith("_") or not callable(obj) or getattr(obj, "__module__", None) != name:
                continue
            try:
                signature = inspect.signature(obj)
            except (TypeError, ValueError):
                continue
            params = list(signature.parameters.values())
            kinds = {p.kind for p in params}
            npos = sum(p.kind in (p.POSITIONAL_ONLY, p.POSITIONAL_OR_KEYWORD) for p in params)
            required = [p for p in params
                        if p.default is p.empty and p.kind not in (p.VAR_POSITIONAL, p.VAR_KEYWORD)]
            qual = f"{name}.{attr}"
            if required:
                cases.append((qual, "missing", 0, {}))
            if inspect.Parameter.VAR_POSITIONAL not in kinds:
                cases.append((qual, "too_many", npos + 1, {}))
            if inspect.Parameter.VAR_KEYWORD not in kinds:
                cases.append((qual, "unknown_kw", 0, {"zz_probe": 1}))
                if npos and inspect.Parameter.VAR_POSITIONAL not in kinds:
                    cases.append((qual, "too_many_and_unknown_kw", npos + 1, {"zz_probe": 1}))
            kwonly = [p.name for p in params if p.kind == p.KEYWORD_ONLY]
            if kwonly and inspect.Parameter.VAR_POSITIONAL not in kinds:
                cases.append((qual, "too_many_with_kwonly", npos + 1, {kwonly[0]: None}))
    return cases


def main() -> None:
    args = sys.argv[1:]
    pin = len(args) == 3
    if pin:
        sys.path.insert(0, args.pop(0))
    cases_path, answers_path = args
    import protocore

    if pin:
        cases = _cases(protocore)
        with open(cases_path, "w") as out:
            json.dump(cases, out)
    else:
        with open(cases_path) as given:
            cases = json.load(given)
    answers = []
    for qual, case, npos, kwargs in cases:
        module, _, name = qual.rpartition(".")
        try:
            obj = getattr(importlib.import_module(module), name)
        except BaseException:  # noqa: BLE001 - a name the side does not have is not asked
            continue
        if not pin and not _native(obj):
            continue
        kind, text = _outcome(lambda obj=obj, npos=npos, kwargs=kwargs: obj(*([None] * npos), **kwargs))
        answers.append({"qual": qual, "case": case, "type": kind, "text": text})
    with open(answers_path, "w") as out:
        json.dump({"source": protocore.__file__, "answers": answers}, out)


if __name__ == "__main__":
    main()
