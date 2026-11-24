# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The names of ``pydantic.BaseModel`` a native model answers for beside its own.

Most of them are Pydantic's own functions, taken off ``BaseModel`` and put on
the native class unchanged (``model_api.rs``): the version 1 names
(``dict``, ``json``, ``parse_obj``, ``schema``, ...) warn with
``PydanticDeprecatedSince20`` in Pydantic's words and call the version 2 names
the native class answers, as they do on a Pydantic model. The ones below are
the few whose body reads what only a Pydantic model has (its validator, its
``__pydantic_fields_set__``), written over the native class's own methods.
"""
from __future__ import annotations

import inspect
import json as _json
import warnings
from typing import Any

#: Set by ``install``: the error a name of the pin raises when the wheel does
#: not build what it was asked.
UnbuiltError: type[Exception] = Exception

#: Set by ``install``: ``computed_returns(model)``, the return type of each
#: computed field the native model ``model`` declares.
computed_returns: Any = None


#: Set by ``install``: ``refuse_strings(cls, given, refused)`` of ``model/refusal.py``.
refuse_strings: Any = None


def install(unbuilt: type[Exception], returns: Any, refuse: Any = None) -> None:
    global UnbuiltError, computed_returns, refuse_strings
    UnbuiltError = unbuilt
    computed_returns = returns
    refuse_strings = refuse


def copy(self: Any, *, include: Any = None, exclude: Any = None, update: dict[str, Any] | None = None,
         deep: bool = False) -> Any:
    """Returns a copy of the model.

    !!! warning "Deprecated"
        This method is now deprecated; use `model_copy` instead.

    If you need `include` or `exclude`, use:

    ```python {test="skip" lint="skip"}
    data = self.model_dump(include=include, exclude=exclude, round_trip=True)
    data = {**data, **(update or {})}
    copied = self.model_validate(data)
    ```

    Args:
        include: Optional set or mapping specifying which fields to include in the copied model.
        exclude: Optional set or mapping specifying which fields to exclude in the copied model.
        update: Optional dictionary of field-value pairs to override field values in the copied model.
        deep: If True, the values of fields that are Pydantic models will be deep-copied.

    Returns:
        A copy of the model with included, excluded and updated fields as specified.
    """
    from pydantic.warnings import PydanticDeprecatedSince20

    warnings.warn(
        'The `copy` method is deprecated; use `model_copy` instead. '
        'See the docstring of `BaseModel.copy` for details about how to handle `include` and `exclude`.',
        category=PydanticDeprecatedSince20,
        stacklevel=2,
    )
    if include is not None or exclude is not None:
        # Pydantic's copy leaves the left-out fields out of the copy's
        # dictionary: an instance missing a declared field, which a native
        # model cannot be.
        raise UnbuiltError(
            f"{type(self).__name__}.copy(include=..., exclude=...) is not built: a native model holds every "
            "field it declares, so a copy cannot leave one out; use model_dump(include=..., exclude=...) and "
            "model_validate, as the deprecation says"
        )
    return self.model_copy(update=update, deep=deep)


copy.__deprecated__ = (  # type: ignore[attr-defined]
    'The `copy` method is deprecated; use `model_copy` instead. '
    'See the docstring of `BaseModel.copy` for details about how to handle `include` and `exclude`.'
)


def model_validate_strings(cls: type, obj: Any, *, strict: bool | None = None, extra: Any = None,
                           context: Any | None = None, by_alias: bool | None = None,
                           by_name: bool | None = None) -> Any:
    """Validate the given object with string data against the Pydantic model.

    Args:
        obj: The object containing string data to validate.
        strict: Whether to enforce types strictly.
        extra: Whether to ignore, allow, or forbid extra data during model validation.
            See the [`extra` configuration value][pydantic.ConfigDict.extra] for details.
        context: Extra variables to pass to the validator.
        by_alias: Whether to use the field's alias when validating against the provided input data.
        by_name: Whether to use the field's name when validating against the provided input data.

    Returns:
        The validated Pydantic model.
    """
    __tracebackhide__ = True
    import pydantic
    from pydantic import PydanticUserError

    if by_alias is False and by_name is not True:
        raise PydanticUserError(
            'At least one of `by_alias` or `by_name` must be set to True.',
            code='validate-by-alias-and-name-false',
        )
    asked = {name: value for name, value in (("strict", strict), ("extra", extra)) if value is not None}
    if asked:
        raise UnbuiltError(
            f"{cls.__name__}.model_validate_strings({', '.join(f'{name}=...' for name in asked)}) is not built: "
            "the native model validates as its own configuration says"
        )
    # The context goes where Pydantic's goes: to a subclass's validators
    # and model_post_init (no validator of a native model reads one).
    passed = {"context": context} if context is not None else {}
    # Strings mode reads each value as the JSON mode reads its text: a
    # number, a moment, a member of an enumeration from the text that
    # spells it. The native model reads a JSON document the same way.
    try:
        text = _json.dumps(obj)
    except (TypeError, ValueError):
        text = None
    try:
        return cls.model_validate(obj, **passed) if text is None else cls.model_validate_json(text, **passed)
    except pydantic.ValidationError as error:
        # Strings mode words its refusals as it reads: the lines in the order of the fields (a
        # missing field before an extra one), and an input that is not a mapping is not a string.
        found = refuse_strings(cls, obj, error) if refuse_strings is not None else None
        if found is None:
            raise
        raise found from None


def computed_fields(cls: type, returns: dict[str, Any]) -> dict[str, Any]:
    """``__pydantic_computed_fields__`` of a native model: one ``ComputedFieldInfo``
    per computed field it declares (``returns``: each one's return type), as
    Pydantic makes it of a ``@computed_field`` property without arguments."""
    from pydantic.fields import ComputedFieldInfo

    out: dict[str, Any] = {}
    for name, returned in returns.items():
        wrapped = inspect.getattr_static(cls, name)
        doc = getattr(wrapped, "__doc__", None)
        out[name] = ComputedFieldInfo(
            wrapped_property=wrapped,
            return_type=returned,
            alias=None,
            alias_priority=None,
            exclude_if=None,
            title=None,
            field_title_generator=None,
            description=inspect.cleandoc(doc) if doc else None,
            deprecated=None,
            examples=None,
            json_schema_extra=None,
            repr=True,
        )
    return out


def _model_computed_fields() -> Any:
    """The class attribute ``model_computed_fields`` every native model holds,
    one object for all of them: Pydantic's own descriptor (read off an
    instance it warns, as Pydantic's does) over the mapping ``computed_fields``
    makes, once per class, the first time it is read - the return types name
    other modules of the package, which are not imported yet when the
    extension makes its classes. A class answers for the first native model
    of its MRO that declares computed fields."""
    from pydantic._internal._utils import deprecated_instance_property

    made: dict[type, dict[str, Any]] = {}

    def model_computed_fields(cls: type) -> dict[str, Any]:
        """A mapping of computed field names to their respective [`ComputedFieldInfo`][pydantic.fields.ComputedFieldInfo] instances.

        !!! warning
            Accessing this attribute from a model instance is deprecated, and will not work in Pydantic V3.
            Instead, you should access this attribute from the model class.
        """
        try:
            return made[cls]
        except KeyError:
            pass
        returns: dict[str, Any] = {}
        for klass in cls.__mro__:
            if klass.__module__.startswith("protocore"):
                returns = computed_returns(klass.__name__)
                if returns:
                    break
        found = made[cls] = computed_fields(cls, returns)
        return found

    return deprecated_instance_property(classmethod(model_computed_fields))


#: Made on first use (``model_api.rs``), after ``install``.
model_computed_fields: Any = None


def made_model_computed_fields() -> Any:
    global model_computed_fields
    if model_computed_fields is None:
        model_computed_fields = _model_computed_fields()
    return model_computed_fields


def _validate_strings_method() -> Any:
    return classmethod(model_validate_strings)


validate_strings_method: Any = None


def made_validate_strings_method() -> Any:
    global validate_strings_method
    if validate_strings_method is None:
        validate_strings_method = _validate_strings_method()
    return validate_strings_method


def init_private_attributes(self: Any, context: Any, /) -> None:
    """This function is meant to behave like a BaseModel method to initialise private attributes.

    It takes context as an argument since that's what pydantic-core passes when calling it.

    Args:
        self: The BaseModel instance.
        context: The context.
    """
    # The ``model_post_init`` Pydantic gives a model with private attributes.
    # It initialises them only when the instance has none yet; a native model
    # initialises its own when it is made, so there is nothing left to do,
    # as on a model the pin's validation made.
    return None
