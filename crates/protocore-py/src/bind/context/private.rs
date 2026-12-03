// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The private names of the wire format, result eviction, tool image
//! retention and the ledger: the crate's own helpers, called as the pin's
//! module calls them, and the module's constants as the pin binds them.
//!
//! A compiled pattern the pin binds is a Python `re.Pattern` of the pin's
//! own pattern text and flags: it is data the module exposes, and the
//! crate's matching stays the crate's.

use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFrozenSet, PyModule, PyString, PyTuple};
use serde_json::Value;

use protocore::contracts::types::ToolUseBlock;
use protocore::runtime::context::ledger as lg;
use protocore::runtime::{result_eviction as ev, tool_image_retention as ti, wire_format as wf};

use super::ledger::PyOperatorQuote;
use super::models::core_of;
use crate::bind::context_manager::common::messages_of;
use crate::bind::leaves::{add_function, facade_attr, publish_lazy};
use crate::surface::namespace;
use crate::types::pydantic::{json_to_py, py_to_value};
use crate::types::runtime_constants::snapshot_of;
use crate::types::tool_roles::PyToolRoleMap;

const WIRE: &str = "protocore.runtime.wire_format";
const EVICTION: &str = "protocore.runtime.result_eviction";
const RETENTION: &str = "protocore.runtime.tool_image_retention";
const LEDGER: &str = "protocore.runtime.context.ledger";

/// `text.encode("ascii")` raised by the interpreter, for a token the crate
/// would not have been handed by the pin.
fn ascii_error(py: Python<'_>, text: &str) -> PyErr {
    match PyString::new(py, text).call_method1("encode", ("ascii",)) {
        Ok(_) => PyTypeError::new_err("the text is ASCII"),
        Err(error) => error,
    }
}

// ---- wire_format -------------------------------------------------------------

/// `_b64(text)`.
#[pyfunction]
fn _b64(text: &str) -> String {
    wf::b64(text)
}

/// `_unb64(token)`: what the pin's decoder raises for a token the crate
/// cannot read is raised by that decoder.
#[pyfunction]
fn _unb64(py: Python<'_>, token: &str) -> PyResult<String> {
    if !token.is_ascii() {
        return Err(ascii_error(py, token));
    }
    match wf::unb64(token) {
        Ok(text) => Ok(text),
        Err(_) => {
            let decoded = py
                .import("base64")?
                .call_method1(
                    "urlsafe_b64decode",
                    (pyo3::types::PyBytes::new(py, token.as_bytes()),),
                )?
                .call_method1("decode", ("utf-8",))?;
            decoded.extract()
        }
    }
}

/// `render_seed_mask_head(tool_name, characters, *, error)`.
#[pyfunction]
#[pyo3(signature = (tool_name, characters, *, error))]
fn render_seed_mask_head(
    py: Python<'_>,
    tool_name: &str,
    characters: &Bound<'_, PyAny>,
    error: bool,
) -> PyResult<String> {
    // The number is rendered as the pin's f-string does: through `str()`.
    let rendered = characters.str()?.extract::<String>()?;
    let reported = if error { "; it reported an error" } else { "" };
    let _ = py;
    Ok(format!(
        "[Output of {tool_name} from an earlier turn, {rendered} characters, not in this context{reported}.]"
    ))
}

/// `render_seed_mask_more(count)`.
#[pyfunction]
fn render_seed_mask_more(count: &Bound<'_, PyAny>) -> PyResult<String> {
    let rendered = count.str()?.extract::<String>()?;
    Ok(format!("(+{rendered} more such lines not kept)"))
}

/// `render_seed_mask_preview_heading(characters)`.
#[pyfunction]
fn render_seed_mask_preview_heading(characters: &Bound<'_, PyAny>) -> PyResult<String> {
    let rendered = characters.str()?.extract::<String>()?;
    Ok(format!("It began with {rendered} characters:"))
}

/// `parse_seed_mask(text)`: a `SeedMask`, or `None` for a text that is no mask.
#[pyfunction]
fn parse_seed_mask(py: Python<'_>, text: &str) -> PyResult<Option<Py<PyAny>>> {
    let Some(mask) = wf::parse_seed_mask(text) else {
        return Ok(None);
    };
    let kwargs = PyDict::new(py);
    kwargs.set_item("lines", PyTuple::new(py, &mask.lines)?)?;
    kwargs.set_item("reported_error", mask.reported_error)?;
    kwargs.set_item(
        "characters",
        py.get_type::<pyo3::types::PyInt>()
            .call1((mask.characters.as_str(),))?,
    )?;
    Ok(Some(
        facade_attr(py, WIRE, "SeedMask")?
            .call((), Some(&kwargs))?
            .unbind(),
    ))
}

// ---- result_eviction ---------------------------------------------------------

/// `_normalised_path(path)`.
#[pyfunction]
#[pyo3(signature = (path))]
fn _normalised_path(path: Option<&str>) -> Option<String> {
    match path {
        None | Some("") => None,
        Some(path) => Some(ev::posix_normpath(path)),
    }
}

/// `_call_path(block, *, roles, spellings)`.
#[pyfunction]
#[pyo3(signature = (block, *, roles, spellings))]
fn _call_path(
    block: &Bound<'_, PyAny>,
    roles: PyRef<'_, PyToolRoleMap>,
    spellings: Vec<String>,
) -> PyResult<Option<String>> {
    let block: ToolUseBlock = core_of(block, "ToolUseBlock")?;
    Ok(ev::call_path(&block, &roles.inner, &spellings))
}

// ---- tool_image_retention ----------------------------------------------------

/// `_evictions(history, rc)`: `{(message index, block index): count}`.
#[pyfunction]
fn _evictions<'py>(
    py: Python<'py>,
    history: &Bound<'py, PyAny>,
    rc: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyDict>> {
    let messages = messages_of(history)?;
    let rc = snapshot_of(rc)?;
    let out = PyDict::new(py);
    for ((message, block), count) in ti::evictions(messages.iter().map(|m| m.as_ref()), &rc) {
        out.set_item((message, block), count)?;
    }
    Ok(out)
}

// ---- ledger ------------------------------------------------------------------

/// `_clip(text, limit)`; a negative limit is a negative slice bound, as in
/// the pin.
#[pyfunction]
fn _clip(text: &str, limit: i64) -> String {
    match usize::try_from(limit) {
        Ok(limit) => lg::clip(text, limit),
        Err(_) => {
            // `text[:limit]`, then a boundary at or after `limit // 2`, which
            // every position (and `rfind`'s -1) is.
            let stripped = wf::py_strip(text);
            let chars: Vec<char> = stripped.chars().collect();
            let keep = (chars.len() as i64 + limit).max(0) as usize;
            let head: Vec<char> = chars[..keep].to_vec();
            let at = head
                .iter()
                .rposition(|c| *c == '\n')
                .unwrap_or_else(|| head.len().saturating_sub(1));
            let cut: String = head[..at.min(head.len())].iter().collect();
            format!("{} …", wf::py_rstrip(&cut))
        }
    }
}

/// `_is_noise(kind, value)`: a "number" that is no integer is the pin's
/// `int()` error.
#[pyfunction]
fn _is_noise(py: Python<'_>, kind: &str, value: &str) -> PyResult<bool> {
    if kind == "number" && wf::decimal_value(value).is_none() {
        py.import("builtins")?.getattr("int")?.call1((value,))?;
    }
    Ok(lg::is_noise(kind, value))
}

/// `_context(line, value)`.
#[pyfunction]
fn _context(line: &str, value: &str) -> String {
    lg::context(line, value)
}

/// `_tool_action(name, roles)`.
#[pyfunction]
fn _tool_action(name: &str, roles: PyRef<'_, PyToolRoleMap>) -> &'static str {
    lg::tool_action(name, &roles.inner)
}

/// `_arguments(block)`: a new dict on every call.
#[pyfunction]
fn _arguments(py: Python<'_>, block: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let block: ToolUseBlock = core_of(block, "ToolUseBlock")?;
    json_to_py(py, &Value::Object(lg::arguments(&block)))
}

/// `_path_argument(arguments, roles)`.
#[pyfunction]
fn _path_argument(
    arguments: &Bound<'_, PyDict>,
    roles: PyRef<'_, PyToolRoleMap>,
) -> PyResult<String> {
    let Value::Object(map) = py_to_value(arguments)? else {
        return Err(PyTypeError::new_err("the arguments are not a mapping"));
    };
    Ok(lg::path_argument(&map, &roles.inner))
}

/// `_first_line(text)`.
#[pyfunction]
fn _first_line(text: &str) -> String {
    lg::first_line(text)
}

/// `_cut_to_tokens(text, room_tokens, rc)`.
#[pyfunction]
fn _cut_to_tokens(text: &str, room_tokens: i64, rc: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(lg::cut_to_tokens(text, room_tokens, &*snapshot_of(rc)?))
}

/// `_quote_line(quote, text)`.
#[pyfunction]
fn _quote_line(quote: PyRef<'_, PyOperatorQuote>, text: &str) -> String {
    lg::quote_line(&quote.inner, text)
}

/// `_cut_marker(quote, missing)`.
#[pyfunction]
fn _cut_marker(quote: PyRef<'_, PyOperatorQuote>, missing: i64) -> String {
    lg::cut_marker(&quote.inner, missing)
}

/// `_identifier_lines(ordered)`: `ordered` holds `(index, (value, entry))`
/// with `entry` the state's `[kind, rank, context]`.
#[pyfunction]
fn _identifier_lines(ordered: &Bound<'_, PyAny>) -> PyResult<Vec<String>> {
    let mut values: Vec<(usize, String, lg::IdentifierEntry)> = Vec::new();
    for item in ordered.try_iter()? {
        let item = item?;
        let index = item.get_item(0)?;
        let pair = item.get_item(1)?;
        let value: String = pair.get_item(0)?.extract()?;
        let entry = pair.get_item(1)?;
        let context = if entry.len()? > 2 && entry.get_item(2)?.is_truthy()? {
            entry.get_item(2)?.str()?.to_string()
        } else {
            String::new()
        };
        values.push((
            index.extract::<i64>().unwrap_or(0).max(0) as usize,
            value,
            lg::IdentifierEntry {
                kind: String::new(),
                rank: 0,
                context,
            },
        ));
    }
    let borrowed: Vec<(usize, (&String, &lg::IdentifierEntry))> = values
        .iter()
        .map(|(index, value, entry)| (*index, (value, entry)))
        .collect();
    Ok(lg::identifier_lines(&borrowed))
}

/// `_masked_reply_cut_note(characters)`.
#[pyfunction]
fn _masked_reply_cut_note(characters: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(lg::masked_reply_cut_note(
        &characters.str()?.extract::<String>()?,
    ))
}

/// `_holds_plan(items)`.
#[pyfunction]
fn _holds_plan(items: Vec<String>) -> bool {
    items.iter().any(|item| item.starts_with(lg::PLAN_PREFIX))
}

/// `_merge_items(held, held_at, incoming, incoming_at)`.
#[pyfunction]
fn _merge_items(
    held: Vec<String>,
    held_at: f64,
    incoming: Vec<String>,
    incoming_at: f64,
) -> (Vec<String>, f64) {
    lg::merge_items(&held, held_at, &incoming, incoming_at)
}

/// The quotes of a sequence a ledger helper is given.
fn quotes_of(quotes: &Bound<'_, PyAny>) -> PyResult<Vec<lg::OperatorQuote>> {
    quotes
        .try_iter()?
        .map(|item| Ok(item?.extract::<PyRef<'_, PyOperatorQuote>>()?.inner.clone()))
        .collect()
}

/// `_fit_quotes(quotes, rc, room)`: the lines and the quotes left out.
#[pyfunction]
fn _fit_quotes(
    py: Python<'_>,
    quotes: &Bound<'_, PyAny>,
    rc: &Bound<'_, PyAny>,
    room: i64,
) -> PyResult<(Vec<String>, Vec<Py<PyOperatorQuote>>)> {
    let held = quotes_of(quotes)?;
    let refs: Vec<&lg::OperatorQuote> = held.iter().collect();
    let (lines, omitted) = lg::fit_quotes(&refs, &*snapshot_of(rc)?, room);
    let omitted = omitted
        .into_iter()
        .map(|quote| {
            Py::new(
                py,
                PyOperatorQuote {
                    inner: quote.clone(),
                },
            )
        })
        .collect::<PyResult<Vec<_>>>()?;
    Ok((lines, omitted))
}

/// `_omission_line(omitted, dropped, *, what)`.
#[pyfunction]
#[pyo3(signature = (omitted, dropped, *, what))]
fn _omission_line(omitted: &Bound<'_, PyAny>, dropped: i64, what: &str) -> PyResult<String> {
    let held = quotes_of(omitted)?;
    let refs: Vec<&lg::OperatorQuote> = held.iter().collect();
    Ok(lg::omission_line(&refs, dropped, what))
}

/// `_own_quote_lines(quotes, dropped, rc, room)`.
#[pyfunction]
fn _own_quote_lines(
    quotes: &Bound<'_, PyAny>,
    dropped: i64,
    rc: &Bound<'_, PyAny>,
    room: i64,
) -> PyResult<Vec<String>> {
    let held = quotes_of(quotes)?;
    let refs: Vec<&lg::OperatorQuote> = held.iter().collect();
    Ok(lg::own_quote_lines(
        &refs,
        dropped,
        &*snapshot_of(rc)?,
        room,
    ))
}

/// `_earlier_quote_lines(quotes, dropped, rc, room)`.
#[pyfunction]
fn _earlier_quote_lines(
    quotes: &Bound<'_, PyAny>,
    dropped: i64,
    rc: &Bound<'_, PyAny>,
    room: i64,
) -> PyResult<Vec<String>> {
    let held = quotes_of(quotes)?;
    let refs: Vec<&lg::OperatorQuote> = held.iter().collect();
    Ok(lg::earlier_quote_lines(
        &refs,
        dropped,
        &*snapshot_of(rc)?,
        room,
    ))
}

/// The ledger's names that need the facade's `ToolRole`, built when the
/// facade module first asks for them.
fn ledger_lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    Ok(match name {
        "_ROLE_ACTIONS" => {
            let role = facade_attr(py, "protocore.contracts.tool_roles", "ToolRole")?;
            let pairs = lg::ROLE_ACTIONS
                .iter()
                .map(|(member, action)| {
                    PyTuple::new(
                        py,
                        [
                            role.call1((member.as_str(),))?,
                            PyString::new(py, action).into_any(),
                        ],
                    )
                })
                .collect::<PyResult<Vec<_>>>()?;
            Some(PyTuple::new(py, pairs)?.into_any().unbind())
        }
        _ => None,
    })
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let re = py.import("re")?;

    let ns = namespace::module(m, WIRE)?;
    ns.add(
        "_PARSE_RE",
        re.call_method1("compile", (wf::parse_pattern(),))?,
    )?;
    ns.add("SEED_MASK_KEPT_HEADING", wf::SEED_MASK_KEPT_HEADING)?;
    ns.add(
        "_SEED_MASK_HEAD_RE",
        re.call_method1("compile", (wf::SEED_MASK_HEAD_PATTERN,))?,
    )?;
    ns.add(
        "_SEED_MASK_MORE_RE",
        re.call_method1("compile", (wf::SEED_MASK_MORE_PATTERN,))?,
    )?;
    ns.add(
        "_SEED_MASK_PREVIEW_RE",
        re.call_method1("compile", (wf::SEED_MASK_PREVIEW_PATTERN,))?,
    )?;
    for f in [
        wrap_pyfunction!(_b64, &ns)?,
        wrap_pyfunction!(_unb64, &ns)?,
        wrap_pyfunction!(render_seed_mask_head, &ns)?,
        wrap_pyfunction!(render_seed_mask_more, &ns)?,
        wrap_pyfunction!(render_seed_mask_preview_heading, &ns)?,
        wrap_pyfunction!(parse_seed_mask, &ns)?,
    ] {
        add_function(&ns, WIRE, f)?;
    }

    let ns = namespace::module(m, EVICTION)?;
    for f in [
        wrap_pyfunction!(_normalised_path, &ns)?,
        wrap_pyfunction!(_call_path, &ns)?,
    ] {
        add_function(&ns, EVICTION, f)?;
    }

    let ns = namespace::module(m, RETENTION)?;
    ns.add("_PLACEHOLDER_PROBE", ti::placeholder_probe())?;
    add_function(&ns, RETENTION, wrap_pyfunction!(_evictions, &ns)?)?;

    let ns = namespace::module(m, LEDGER)?;
    ns.add("_OPEN_TAG", lg::OPEN_TAG)?;
    ns.add("_CLOSE_TAG", lg::CLOSE_TAG)?;
    ns.add("_MAX_OPERATOR", lg::MAX_OPERATOR)?;
    ns.add("_MAX_SEEDED_OPERATOR", lg::MAX_SEEDED_OPERATOR)?;
    ns.add("_MAX_SEEDED_OPERATOR_CHARS", lg::MAX_SEEDED_OPERATOR_CHARS)?;
    ns.add("_MAX_FILES", lg::MAX_FILES)?;
    ns.add("_PLAN_PREFIX", lg::PLAN_PREFIX)?;
    ns.add("_EARLIER_ITEM_LABEL", lg::EARLIER_ITEM_LABEL)?;
    ns.add("_EARLIER_WHAT", lg::EARLIER_WHAT)?;
    ns.add("_MAX_IDENTIFIERS", lg::MAX_IDENTIFIERS)?;
    ns.add("_MAX_ERRORS", lg::MAX_ERRORS)?;
    ns.add("_MAX_OPEN", lg::MAX_OPEN)?;
    ns.add("_OPERATOR_CUT_MIN_TOKENS", lg::OPERATOR_CUT_MIN_TOKENS)?;
    ns.add("_TRANSCRIPT_SOURCE", lg::TRANSCRIPT_SOURCE)?;
    ns.add("_ERROR_LINE_MAX_CHARS", lg::ERROR_LINE_MAX_CHARS)?;
    ns.add("_OPEN_ITEM_MAX_CHARS", lg::OPEN_ITEM_MAX_CHARS)?;
    ns.add("_IDENTIFIER_MAX_CHARS", lg::IDENTIFIER_MAX_CHARS)?;
    ns.add("_DISTINCT_LINES_READ", lg::DISTINCT_LINES_READ)?;
    ns.add("_CONTEXT_MAX_CHARS", lg::CONTEXT_MAX_CHARS)?;
    let shapes = lg::SHAPE_SOURCES
        .iter()
        .map(|(kind, source, in_output)| {
            PyTuple::new(
                py,
                [
                    PyString::new(py, kind).into_any(),
                    re.call_method1("compile", (*source,))?,
                    pyo3::types::PyBool::new(py, *in_output)
                        .to_owned()
                        .into_any(),
                ],
            )
        })
        .collect::<PyResult<Vec<_>>>()?;
    ns.add("_SHAPES", PyTuple::new(py, shapes)?)?;
    ns.add("_FILE_SUFFIXES", PyFrozenSet::new(py, lg::FILE_SUFFIXES)?)?;
    ns.add("_PATH_KEYS", PyTuple::new(py, lg::PATH_KEYS)?)?;
    ns.add(
        "_SIGNATURE_RE",
        re.call_method1("compile", (lg::SIGNATURE_PATTERN,))?,
    )?;
    for f in [
        wrap_pyfunction!(_clip, &ns)?,
        wrap_pyfunction!(_is_noise, &ns)?,
        wrap_pyfunction!(_context, &ns)?,
        wrap_pyfunction!(_tool_action, &ns)?,
        wrap_pyfunction!(_arguments, &ns)?,
        wrap_pyfunction!(_path_argument, &ns)?,
        wrap_pyfunction!(_first_line, &ns)?,
        wrap_pyfunction!(_cut_to_tokens, &ns)?,
        wrap_pyfunction!(_quote_line, &ns)?,
        wrap_pyfunction!(_cut_marker, &ns)?,
        wrap_pyfunction!(_identifier_lines, &ns)?,
        wrap_pyfunction!(_holds_plan, &ns)?,
        wrap_pyfunction!(_masked_reply_cut_note, &ns)?,
        wrap_pyfunction!(_merge_items, &ns)?,
        wrap_pyfunction!(_fit_quotes, &ns)?,
        wrap_pyfunction!(_omission_line, &ns)?,
        wrap_pyfunction!(_own_quote_lines, &ns)?,
        wrap_pyfunction!(_earlier_quote_lines, &ns)?,
    ] {
        add_function(&ns, LEDGER, f)?;
    }
    publish_lazy(m, LEDGER, ledger_lazy)?;
    Ok(())
}
