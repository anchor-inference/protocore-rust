// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A field a model of the pin declares `datetime` (or `datetime | None`), where
//! it meets Python objects.
//!
//! What Pydantic 2.13 (pydantic-core 2.46) does with such a field, and how the
//! model base matches it:
//!
//! - **Text and numbers** are read as `Timestamp::parse_str` and
//!   `Timestamp::from_json` read them, which is speedate in pydantic-core's
//!   configuration. The value a reader gets back keeps what the text said: a
//!   naive value stays naive, an offset stays that offset, and the `tzinfo` is
//!   pydantic-core's own `TzInfo` ([`stamp_to_py`]). One exception: a field
//!   nobody supplied holds what its default factory made, `datetime.now(UTC)`,
//!   whose `tzinfo` is `datetime.timezone.utc` ([`field_read`]).
//! - **A `datetime` object** (a subclass too) is kept as the object it is: a
//!   read, a python-mode dump, a copy and a pickle hand back that object, with
//!   its own `tzinfo` (a `ZoneInfo`, say), `fold` and offset to the
//!   microsecond. The model holds it as a host field ([`split`]); the Rust
//!   value holds what pydantic-core reads of it - its fields and its offset
//!   rounded to the second ([`python_stamp`]) - and JSON writes that value as
//!   pydantic-core writes it.
//! - **A `date`** is midnight of that day, naive: it is no `datetime`, and a
//!   reader gets a new `datetime`.
//! - **`bytes`** are read as the text they hold, a `Decimal` as its number.
//! - **Anything else** - a `time`, a `bytearray`, an arbitrary object - is no
//!   datetime, and the refusal is Pydantic's `datetime_type`, naming the
//!   object given.

use std::collections::HashMap;

use protocore::contracts::types::Timestamp;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{
    PyBool, PyByteArray, PyBytes, PyDate, PyDateTime, PyDict, PyFloat, PyInt, PyList, PyString,
    PyTime, PyTuple,
};

use crate::types::model_catalog::MODELS;

/// Whether an annotation of the catalog declares a `datetime` field.
pub(crate) fn is_stamp(annotation: &str) -> bool {
    matches!(annotation.trim(), "datetime" | "datetime | None")
}

/// The fields of `model` the pin declares `datetime` or `datetime | None`.
pub(crate) fn stamp_fields(py: Python<'_>, model: &str) -> &'static [&'static str] {
    static ALL: PyOnceLock<HashMap<&'static str, Vec<&'static str>>> = PyOnceLock::new();
    ALL.get_or_init(py, || {
        let mut all: HashMap<&'static str, Vec<&'static str>> = HashMap::new();
        for spec in MODELS.iter() {
            for field in spec.fields {
                if is_stamp(field.annotation) {
                    let names = all.entry(spec.name).or_default();
                    if !names.contains(&field.name) {
                        names.push(field.name);
                    }
                }
            }
        }
        all
    })
    .get(model)
    .map(Vec::as_slice)
    .unwrap_or(&[])
}

struct Classes {
    datetime: Py<PyAny>,
    utc: Py<PyAny>,
    tz_info: Py<PyAny>,
}

fn classes(py: Python<'_>) -> PyResult<&Classes> {
    static CLASSES: PyOnceLock<Classes> = PyOnceLock::new();
    CLASSES.get_or_try_init(py, || -> PyResult<Classes> {
        let datetime = py.import("datetime")?;
        Ok(Classes {
            datetime: datetime.getattr("datetime")?.unbind(),
            utc: datetime.getattr("timezone")?.getattr("utc")?.unbind(),
            tz_info: py.import("pydantic_core")?.getattr("TzInfo")?.unbind(),
        })
    })
}

/// The `datetime` a reader gets for `stamp`: naive, or at its offset with
/// pydantic-core's `TzInfo` - `datetime.timezone.utc` instead for a UTC value
/// a default factory made (`utc_constant`).
pub(crate) fn stamp_to_py(
    py: Python<'_>,
    stamp: &Timestamp,
    utc_constant: bool,
) -> PyResult<Py<PyAny>> {
    let classes = classes(py)?;
    let zone = match stamp.offset_seconds() {
        None => py.None(),
        Some(0) if utc_constant => classes.utc.clone_ref(py),
        Some(seconds) => classes.tz_info.bind(py).call1((seconds,))?.unbind(),
    };
    let local = stamp.naive_local();
    Ok(classes
        .datetime
        .bind(py)
        .call1((
            local.year(),
            local.month(),
            local.day(),
            local.hour(),
            local.minute(),
            local.second(),
            local.subsec_nanosecond() / 1_000,
            zone,
        ))?
        .unbind())
}

/// The `datetime` of `stamp` with a fixed-offset `datetime.timezone` (what
/// `datetime.fromisoformat` makes of its text, to the second of the offset).
pub(crate) fn stamp_to_py_fixed(py: Python<'_>, stamp: &Timestamp) -> PyResult<Py<PyAny>> {
    let classes = classes(py)?;
    let zone = match stamp.offset_seconds() {
        None => py.None(),
        Some(0) => classes.utc.clone_ref(py),
        Some(seconds) => {
            let datetime = py.import("datetime")?;
            let delta = datetime.getattr("timedelta")?.call1((0, seconds))?;
            datetime.getattr("timezone")?.call1((delta,))?.unbind()
        }
    };
    let local = stamp.naive_local();
    Ok(classes
        .datetime
        .bind(py)
        .call1((
            local.year(),
            local.month(),
            local.day(),
            local.hour(),
            local.minute(),
            local.second(),
            local.subsec_nanosecond() / 1_000,
            zone,
        ))?
        .unbind())
}

/// What a field of `model` named `name` reads back as, for a value `raw` the
/// Rust value wrote, when the field is one of `stamps`: the text read as
/// Pydantic reads it. A field the caller did not supply (`given` does not
/// name it) holds its default factory's `datetime.now(UTC)`. Text no reader
/// reads is left to the declared reading.
pub(crate) fn field_read(
    py: Python<'_>,
    stamps: &[&str],
    name: &str,
    raw: &Bound<'_, PyAny>,
    given: &crate::types::pydantic::GivenFields,
) -> Option<PyResult<Py<PyAny>>> {
    if stamps.is_empty() || !stamps.contains(&name) {
        return None;
    }
    let text = raw.cast::<PyString>().ok()?;
    let stamp = Timestamp::parse_str(text.to_str().ok()?).ok()?;
    let utc_constant = stamp.offset_seconds() == Some(0) && !given.names_field(name);
    Some(stamp_to_py(py, &stamp, utc_constant))
}

/// The offset pydantic-core reads off an object with `utcoffset()`: whole
/// seconds, rounded (`round(utcoffset().total_seconds())`), or `None`.
fn offset_of(value: &Bound<'_, PyAny>) -> PyResult<Option<i32>> {
    let offset = value.call_method0(pyo3::intern!(value.py(), "utcoffset"))?;
    if offset.is_none() {
        return Ok(None);
    }
    let seconds: f64 = offset
        .call_method0(pyo3::intern!(value.py(), "total_seconds"))?
        .extract()?;
    Ok(Some(seconds.round() as i32))
}

fn part(value: &Bound<'_, PyAny>, name: &str) -> PyResult<u32> {
    value.getattr(name)?.extract()
}

/// What pydantic-core reads of a `datetime` object: its fields, and its offset
/// in whole seconds (`None` when `utcoffset()` says none).
pub(crate) fn python_stamp(value: &Bound<'_, PyAny>) -> PyResult<Timestamp> {
    let year: i32 = value.getattr("year")?.extract()?;
    Timestamp::from_python_parts(
        year,
        part(value, "month")?,
        part(value, "day")?,
        part(value, "hour")?,
        part(value, "minute")?,
        part(value, "second")?,
        part(value, "microsecond")?,
        offset_of(value)?,
    )
    .ok_or_else(|| {
        pyo3::exceptions::PyValueError::new_err(format!(
            "a datetime out of range: {}",
            value.repr().map(|r| r.to_string()).unwrap_or_default()
        ))
    })
}

/// `YYYY-MM-DD` of a `date` object.
fn date_text(value: &Bound<'_, PyAny>) -> PyResult<String> {
    let year: i32 = value.getattr("year")?.extract()?;
    Ok(format!(
        "{year:04}-{:02}-{:02}",
        part(value, "month")?,
        part(value, "day")?
    ))
}

/// What pydantic-core writes for a `time` object in JSON: `HH:MM:SS`, the
/// microseconds when there are any, then the offset as for a `datetime`.
fn time_text(value: &Bound<'_, PyAny>) -> PyResult<String> {
    let mut out = format!(
        "{:02}:{:02}:{:02}",
        part(value, "hour")?,
        part(value, "minute")?,
        part(value, "second")?
    );
    let micro = part(value, "microsecond")?;
    if micro != 0 {
        out.push_str(&format!(".{micro:06}"));
    }
    if let Some(offset) = offset_of(value)? {
        // The offset's form is the datetime's: write a datetime at it and
        // keep what follows the time.
        let at = Timestamp::from_python_parts(2000, 1, 1, 0, 0, 0, 0, Some(offset))
            .map(|stamp| stamp.to_iso())
            .unwrap_or_default();
        out.push_str(at.get("2000-01-01T00:00:00".len()..).unwrap_or_default());
    }
    Ok(out)
}

/// The JSON text pydantic-core writes for a `datetime`, `date` or `time`
/// object, or `None` for any other object.
pub(crate) fn json_text(value: &Bound<'_, PyAny>) -> PyResult<Option<String>> {
    if value.is_instance_of::<PyDateTime>() {
        return Ok(Some(python_stamp(value)?.to_iso()));
    }
    if value.is_instance_of::<PyDate>() {
        return Ok(Some(date_text(value)?));
    }
    if value.is_instance_of::<PyTime>() {
        return Ok(Some(time_text(value)?));
    }
    Ok(None)
}

/// What a `datetime` field makes of a Python object given to it.
enum Reading<'py> {
    /// Read as it is: text, a number, `None`, or something the Rust value
    /// refuses as Pydantic does (a bool, a list, a mapping).
    AsIs,
    /// A `datetime` object: kept, and written into the document as its text.
    Kept(String),
    /// Read as this value instead (a `date`, `bytes`, a `Decimal`).
    As(Bound<'py, PyAny>),
    /// No datetime: Pydantic's `datetime_type`.
    Refused,
    /// Refused as Pydantic refuses it: the error type and its explanation.
    Fault(&'static str, &'static str),
}

fn reading<'py>(value: &Bound<'py, PyAny>) -> PyResult<Reading<'py>> {
    let py = value.py();
    if let Ok(number) = value.cast::<PyFloat>()
        && !number.value().is_finite()
    {
        // JSON has no such number (a document would say `null`, which an
        // optional field takes): the refusal is the unix-time reader's.
        return Ok(match Timestamp::from_unix_float(number.value()) {
            Err(fault) => Reading::Fault(fault.kind, fault.detail),
            Ok(_) => Reading::AsIs,
        });
    }
    if value.is_none()
        || value.is_instance_of::<PyString>()
        || value.is_instance_of::<PyBool>()
        || value.is_instance_of::<PyInt>()
        || value.is_instance_of::<PyFloat>()
        || value.is_instance_of::<PyList>()
        || value.is_instance_of::<PyTuple>()
        || value.is_instance_of::<PyDict>()
    {
        return Ok(Reading::AsIs);
    }
    if value.is_instance_of::<PyDateTime>() {
        return Ok(Reading::Kept(python_stamp(value)?.to_iso()));
    }
    if value.is_instance_of::<PyDate>() {
        return Ok(Reading::As(
            PyString::new(py, &date_text(value)?).into_any(),
        ));
    }
    if let Ok(bytes) = value.cast::<PyBytes>() {
        let text = String::from_utf8_lossy(bytes.as_bytes()).into_owned();
        return Ok(Reading::As(PyString::new(py, &text).into_any()));
    }
    if !value.is_instance_of::<PyByteArray>() && is_decimal(value)? {
        let number: f64 = value.call_method0("__float__")?.extract()?;
        return Ok(Reading::As(PyFloat::new(py, number).into_any()));
    }
    Ok(Reading::Refused)
}

fn is_decimal(value: &Bound<'_, PyAny>) -> PyResult<bool> {
    static DECIMAL: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
    let py = value.py();
    let class = DECIMAL.get_or_try_init(py, || -> PyResult<Py<PyAny>> {
        Ok(py.import("decimal")?.getattr("Decimal")?.unbind())
    })?;
    value.is_instance(class.bind(py))
}

/// Objects held for fields, as `HostFields` takes them.
pub(crate) type Held<'py> = Vec<(String, Bound<'py, PyAny>)>;

/// `input` with the `datetime` fields of `model` made what the document
/// reads, and the `datetime` objects given for them, to be held as given.
/// `None` when no such field holds anything to change.
pub(crate) fn split<'py>(
    py: Python<'py>,
    model: &str,
    input: &Bound<'py, PyAny>,
) -> PyResult<Option<(Bound<'py, PyDict>, Held<'py>)>> {
    let fields = stamp_fields(py, model);
    if fields.is_empty() {
        return Ok(None);
    }
    let Ok(mapping) = input.cast::<PyDict>() else {
        return Ok(None);
    };
    let mut copy: Option<Bound<'py, PyDict>> = None;
    let mut held: Held<'py> = Vec::new();
    let mut faults = Vec::new();
    for field in fields {
        let Some(value) = mapping.get_item(*field)? else {
            continue;
        };
        let replaced = match reading(&value)? {
            Reading::AsIs => continue,
            Reading::Fault(kind, detail) => {
                faults.push((*field, value, kind, detail));
                continue;
            }
            Reading::Kept(text) => {
                held.push(((*field).to_string(), value.clone()));
                PyString::new(py, &text).into_any()
            }
            Reading::As(read) => read,
            // A value every reader refuses as no datetime (`datetime_type`);
            // the refusal names the object the caller gave.
            Reading::Refused => PyList::empty(py).into_any(),
        };
        let target = match &copy {
            Some(copy) => copy.clone(),
            None => {
                let made = mapping.copy()?;
                copy = Some(made.clone());
                made
            }
        };
        target.set_item(*field, replaced)?;
    }
    if !faults.is_empty() {
        return Err(refusal(py, model, faults)?);
    }
    Ok(copy.map(|copy| (copy, held)))
}

/// Pydantic's `ValidationError` for `faults` (field, input, type, explanation).
fn refusal<'py>(
    py: Python<'py>,
    model: &str,
    faults: Vec<(&str, Bound<'py, PyAny>, &str, &str)>,
) -> PyResult<PyErr> {
    let lines = PyList::empty(py);
    for (field, value, kind, detail) in faults {
        let line = PyDict::new(py);
        line.set_item("type", kind)?;
        line.set_item("loc", PyTuple::new(py, [field])?)?;
        line.set_item("input", value)?;
        if !detail.is_empty() {
            let ctx = PyDict::new(py);
            ctx.set_item("error", detail)?;
            line.set_item("ctx", ctx)?;
        }
        lines.append(line)?;
    }
    let title = crate::types::model_input::called_as(model);
    let raised = py
        .import("pydantic_core")?
        .getattr("ValidationError")?
        .call_method1("from_exception_data", (title, lines))?;
    Ok(PyErr::from_value(raised))
}

/// The `datetime` objects among `host` held for the fields `stamps`, each with
/// the text the document states it as: what serde reads in place of that
/// text (`timestamp::with_python_values`).
pub(crate) fn exact_values(
    py: Python<'_>,
    stamps: &[&str],
    host: &crate::types::model::HostFields,
) -> PyResult<Vec<(String, Timestamp)>> {
    let mut out = Vec::new();
    if stamps.is_empty() {
        return Ok(out);
    }
    for name in stamps {
        if let Some(value) = host.get(py, name)
            && value.is_instance_of::<PyDateTime>()
        {
            let stamp = python_stamp(&value)?;
            out.push((stamp.to_iso(), stamp));
        }
    }
    Ok(out)
}

/// `host` of a copy whose `update` names `datetime` fields: a `datetime`
/// object given is held as given, and whatever the copy held for a field
/// the update gives anything else is no longer held (the Rust value reads it).
pub(crate) fn host_after_update(
    py: Python<'_>,
    stamps: &[&str],
    host: &crate::types::model::HostFields,
    update: &Bound<'_, PyDict>,
) -> PyResult<crate::types::model::HostFields> {
    let mut dropped: Vec<&str> = Vec::new();
    let mut added: Held<'_> = Vec::new();
    for name in stamps {
        let Some(value) = update.get_item(*name)? else {
            continue;
        };
        match value.is_instance_of::<PyDateTime>() {
            true => added.push(((*name).to_string(), value)),
            false => dropped.push(name),
        }
    }
    if dropped.is_empty() && added.is_empty() {
        return Ok(host.clone());
    }
    Ok(host.without(py, &dropped).with(py, added))
}

/// A python-mode dump of an instance with each `datetime` field the very
/// object the instance holds for it (`fields`, its read fields), as the
/// reference's dump hands back what a field holds. A dump that holds anything
/// else there (a serialiser respelled it) keeps it.
pub(crate) fn held_in_dump(
    py: Python<'_>,
    stamps: &[&str],
    fields: &Bound<'_, PyDict>,
    dumped: Py<PyAny>,
) -> PyResult<Py<PyAny>> {
    let Ok(out) = dumped.bind(py).cast::<PyDict>() else {
        return Ok(dumped);
    };
    for name in stamps {
        let (Some(written), Some(held)) = (out.get_item(*name)?, fields.get_item(*name)?) else {
            continue;
        };
        if written.is(&held) || !same_moment(&written, &held)? {
            continue;
        }
        out.set_item(*name, held)?;
    }
    Ok(dumped)
}

/// Two `datetime` objects the Rust value cannot tell apart: the same type,
/// fields, `fold` and offset (the `tzinfo` a dump of the Rust value makes
/// is not the one the field holds).
fn same_moment(a: &Bound<'_, PyAny>, b: &Bound<'_, PyAny>) -> PyResult<bool> {
    if !a.is_instance_of::<PyDateTime>() || !a.get_type().is(b.get_type()) {
        return Ok(false);
    }
    for attribute in [
        "year",
        "month",
        "day",
        "hour",
        "minute",
        "second",
        "microsecond",
        "fold",
    ] {
        if !a.getattr(attribute)?.eq(b.getattr(attribute)?)? {
            return Ok(false);
        }
    }
    let offset_a = a.call_method0("utcoffset")?;
    let offset_b = b.call_method0("utcoffset")?;
    offset_a.eq(offset_b)
}
