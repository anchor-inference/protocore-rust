// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/prompts/jinja_provider.py @ 5e0f073.
//!
//! The sandboxed prompt template provider: a registry of canonical names to
//! template files, a loader that refuses every include outside an allowlist,
//! strict undefined variables, no autoescaping, and the reference's
//! whitespace rules (`trim_blocks`, `lstrip_blocks`, one trailing newline
//! dropped). Rendering is MiniJinja configured to give what Jinja2 gives
//! (`env.rs`, `value.rs`); the errors are the reference's three outcomes —
//! not found, render error, or an exception the reference lets through.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use indexmap::IndexMap;
use minijinja::{Environment, Error, ErrorKind, TemplateSource, Value};

use super::env::{MISSING_TAG, OVERFLOW_TAG, SECURITY_TAG, UNDEFINED_RECEIVER, environment};
use super::no_context;
use super::value::{Invalid, OrderedMap, TYPE_ERROR_TAG, py_class_name, py_type_name, str_repr};

/// Canonical name → bundled file name, in the reference's order.
pub const BUNDLED_TEMPLATES: &[(&str, &str)] = &[
    ("leader_system", "leader_system.j2"),
    ("planner", "planner.j2"),
    ("subagent_contract", "subagent_contract.j2"),
    ("finalization", "finalization.j2"),
    ("environment_manifest", "environment_manifest.j2"),
    ("terminal_tool_nudge", "terminal_tool_nudge.j2"),
    (
        "terminal_tool_nudge_write_first",
        "terminal_tool_nudge_write_first.j2",
    ),
    (
        "finalize_prose_gate_repair",
        "finalize_prose_gate_repair.j2",
    ),
    (
        "tool_call_truncation_recovery_en",
        "tool_call_truncation_recovery_en.j2",
    ),
    (
        "tool_call_truncation_recovery_ru",
        "tool_call_truncation_recovery_ru.j2",
    ),
    (
        "tool_call_truncation_resume",
        "tool_call_truncation_resume.j2",
    ),
    ("tool_result_interrupted", "tool_result_interrupted.j2"),
    (
        "tool_result_pairing_repair",
        "tool_result_pairing_repair.j2",
    ),
    ("partial_reply_resume", "partial_reply_resume.j2"),
    ("result_eviction", "result_eviction.j2"),
    ("result_stale_trim", "result_stale_trim.j2"),
    ("tool_image_elided", "tool_image_elided.j2"),
    ("untrusted_tool_output", "untrusted_tool_output.j2"),
    ("compaction_turn_summary", "compaction_turn_summary.j2"),
    ("compaction_fold_summary", "compaction_fold_summary.j2"),
];

/// The files a template body may `include` / `import` / `extends`.
pub const BUNDLED_INCLUDE_ALLOWLIST: &[&str] = &["macros.j2", "environment_manifest.j2"];

/// The bundled template files, compiled in: file name → source.
pub const BUNDLED_SOURCES: &[(&str, &str)] = &[
    (
        "compaction_fold_summary.j2",
        include_str!("templates/compaction_fold_summary.j2"),
    ),
    (
        "compaction_turn_summary.j2",
        include_str!("templates/compaction_turn_summary.j2"),
    ),
    (
        "environment_manifest.j2",
        include_str!("templates/environment_manifest.j2"),
    ),
    ("finalization.j2", include_str!("templates/finalization.j2")),
    (
        "finalize_prose_gate_repair.j2",
        include_str!("templates/finalize_prose_gate_repair.j2"),
    ),
    (
        "leader_system.j2",
        include_str!("templates/leader_system.j2"),
    ),
    ("macros.j2", include_str!("templates/macros.j2")),
    ("planner.j2", include_str!("templates/planner.j2")),
    (
        "result_eviction.j2",
        include_str!("templates/result_eviction.j2"),
    ),
    (
        "result_stale_trim.j2",
        include_str!("templates/result_stale_trim.j2"),
    ),
    (
        "subagent_contract.j2",
        include_str!("templates/subagent_contract.j2"),
    ),
    (
        "terminal_tool_nudge.j2",
        include_str!("templates/terminal_tool_nudge.j2"),
    ),
    (
        "terminal_tool_nudge_write_first.j2",
        include_str!("templates/terminal_tool_nudge_write_first.j2"),
    ),
    (
        "tool_call_truncation_recovery_en.j2",
        include_str!("templates/tool_call_truncation_recovery_en.j2"),
    ),
    (
        "tool_call_truncation_recovery_ru.j2",
        include_str!("templates/tool_call_truncation_recovery_ru.j2"),
    ),
    (
        "tool_call_truncation_resume.j2",
        include_str!("templates/tool_call_truncation_resume.j2"),
    ),
    (
        "tool_image_elided.j2",
        include_str!("templates/tool_image_elided.j2"),
    ),
    (
        "tool_result_interrupted.j2",
        include_str!("templates/tool_result_interrupted.j2"),
    ),
    (
        "tool_result_pairing_repair.j2",
        include_str!("templates/tool_result_pairing_repair.j2"),
    ),
    (
        "untrusted_tool_output.j2",
        include_str!("templates/untrusted_tool_output.j2"),
    ),
    (
        "partial_reply_resume.j2",
        include_str!("templates/partial_reply_resume.j2"),
    ),
];

/// What `render` can fail with, by the class the reference raises.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptTemplateError {
    /// `PromptTemplateNotFoundError`: an unknown name, or its file missing.
    NotFound(String),
    /// `PromptTemplateRenderError`: a parse error of the entry template, an
    /// undefined variable, a sandbox violation, a refused include.
    Render(String),
    /// An exception the reference does not wrap and lets escape `render`:
    /// `class` is its Python class (`TypeError`,
    /// `jinja2.exceptions.TemplateSyntaxError`, ...).
    Unwrapped {
        /// The Python class of the exception.
        class: &'static str,
        /// `str()` of the exception.
        message: String,
        /// The line the template error is on, when it is a template error.
        lineno: Option<usize>,
        /// The template file the error is in.
        filename: Option<String>,
    },
}

impl PromptTemplateError {
    /// The error without the loader's marks of a template imported without
    /// context (`no_context.rs`): the names the reference's message has.
    fn cleaned(self) -> Self {
        match self {
            Self::NotFound(m) => Self::NotFound(no_context::clean(&m)),
            Self::Render(m) => Self::Render(no_context::clean(&m)),
            Self::Unwrapped {
                class,
                message,
                lineno,
                filename,
            } => Self::Unwrapped {
                class,
                message: no_context::clean(&message),
                lineno,
                filename: filename.map(|f| no_context::clean(&f)),
            },
        }
    }
}

impl std::fmt::Display for PromptTemplateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(m) | Self::Render(m) => f.write_str(m),
            Self::Unwrapped { class, message, .. } => write!(f, "{class}: {message}"),
        }
    }
}

impl std::error::Error for PromptTemplateError {}

/// Where the template files come from.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum TemplateRoot {
    /// A directory on disk, read as Jinja2's `FileSystemLoader` reads it
    /// (and reloaded when a file's mtime changes, as `auto_reload` does).
    Dir(PathBuf),
    /// The bundled templates compiled into the crate.
    Bundled,
}

/// How a provider is built; the defaults are the reference's.
#[derive(Debug, Clone)]
pub struct ProviderOptions {
    /// The templates; [`TemplateRoot::Bundled`] by default.
    pub root: TemplateRoot,
    /// Canonical name → file name; [`BUNDLED_TEMPLATES`] when `None`.
    pub registry: Option<Vec<(String, String)>>,
    /// Files a template may include; [`BUNDLED_INCLUDE_ALLOWLIST`] when
    /// `None`.
    pub include_allowlist: Option<BTreeSet<String>>,
    /// Inject `current_date` (today, ISO) when the context lacks it.
    pub inject_current_date: bool,
}

impl Default for ProviderOptions {
    fn default() -> Self {
        Self {
            root: TemplateRoot::Bundled,
            registry: None,
            include_allowlist: None,
            inject_current_date: true,
        }
    }
}

/// The sandboxed prompt template provider.
#[derive(Debug)]
pub struct JinjaPromptTemplateProvider {
    root: TemplateRoot,
    registry: IndexMap<String, String>,
    include_allowlist: BTreeSet<String>,
    inject_current_date: bool,
    env: Environment<'static>,
}

impl JinjaPromptTemplateProvider {
    /// A provider over `options`.
    pub fn new(options: ProviderOptions) -> Self {
        let registry: IndexMap<String, String> = match options.registry {
            Some(registry) if !registry.is_empty() => registry.into_iter().collect(),
            _ => BUNDLED_TEMPLATES
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        };
        let include_allowlist = options.include_allowlist.unwrap_or_else(|| {
            BUNDLED_INCLUDE_ALLOWLIST
                .iter()
                .map(|s| s.to_string())
                .collect()
        });
        let entry_points: BTreeSet<String> = registry.values().cloned().collect();
        let mut env = environment();
        let loader = Loader {
            root: options.root.clone(),
            allowed: Arc::new(
                include_allowlist
                    .iter()
                    .cloned()
                    .chain(entry_points)
                    .collect(),
            ),
        };
        env.set_loader(move |name| loader.load(name));
        Self {
            root: options.root,
            registry,
            include_allowlist,
            inject_current_date: options.inject_current_date,
            env,
        }
    }

    /// The canonical names this provider can render, in registry order.
    pub fn known_templates(&self) -> Vec<&str> {
        self.registry.keys().map(String::as_str).collect()
    }

    /// Canonical name → file name.
    pub fn registry(&self) -> &IndexMap<String, String> {
        &self.registry
    }

    /// The files a template may include.
    pub fn include_allowlist(&self) -> &BTreeSet<String> {
        &self.include_allowlist
    }

    /// Where the templates come from.
    pub fn root(&self) -> &TemplateRoot {
        &self.root
    }

    /// Whether `current_date` is injected.
    pub fn inject_current_date(&self) -> bool {
        self.inject_current_date
    }

    /// Render template `name` (a canonical name, not a file name) with
    /// `context`.
    pub fn render(
        &self,
        name: &str,
        context: Option<OrderedMap>,
    ) -> Result<String, PromptTemplateError> {
        let Some(file_name) = self.registry.get(name) else {
            let mut known: Vec<&str> = self.registry.keys().map(String::as_str).collect();
            known.sort();
            let known: Vec<String> = known.iter().map(|k| str_repr(k)).collect();
            return Err(PromptTemplateError::NotFound(format!(
                "unknown prompt template: {} — known: [{}]",
                str_repr(name),
                known.join(", ")
            )));
        };
        LOAD_FAILURES.with(|f| f.borrow_mut().clear());
        let template = match self.env.get_template(file_name) {
            Ok(template) => template,
            Err(err) => return Err(self.load_error(name, file_name, &err)),
        };
        let mut ctx = context.unwrap_or_default();
        if self.inject_current_date && !ctx.contains_key("current_date") {
            ctx.insert("current_date", today_iso());
        }
        let ctx = ctx.into_value();
        template
            .render(ctx.clone())
            .map_err(|err| self.render_error(name, file_name, &err, &ctx).cleaned())
    }

    /// Compile `body`, a template source handed in rather than read through
    /// the loader, as [`Self::render_body`] would: a source the engine cannot
    /// parse is Jinja2's `TemplateSyntaxError`, unwrapped.
    pub fn check_body(&self, body: &str) -> Result<(), PromptTemplateError> {
        let source = jinja2_source(body);
        if uses_do_tag(&source) {
            return Err(PromptTemplateError::Unwrapped {
                class: "jinja2.exceptions.TemplateSyntaxError",
                message: "Encountered unknown tag 'do'.".to_string(),
                lineno: None,
                filename: None,
            });
        }
        match self.env.template_from_str(&source) {
            Ok(_) => Ok(()),
            Err(err) => {
                let err = innermost(&err);
                Err(unwrapped(
                    "jinja2.exceptions.TemplateSyntaxError",
                    syntax_message(err),
                    err,
                ))
            }
        }
    }

    /// Render `body` in this provider's environment - its loader (so the
    /// body imports and includes what a bundled template may), filters and
    /// sandbox - as the reference's `self._env.from_string(body).render(ctx)`
    /// does: no `current_date` is added, and an error is the exception that
    /// call raises, Jinja2's own (`UndefinedError`, `SecurityError`,
    /// `TemplateNotFound`, ...) rather than the provider's wrapping.
    pub fn render_body(
        &self,
        body: &str,
        context: Option<OrderedMap>,
    ) -> Result<String, PromptTemplateError> {
        self.check_body(body)?;
        LOAD_FAILURES.with(|f| f.borrow_mut().clear());
        let source = jinja2_source(body);
        let template = self.env.template_from_str(&source).map_err(|err| {
            let err = innermost(&err);
            unwrapped(
                "jinja2.exceptions.TemplateSyntaxError",
                syntax_message(err),
                err,
            )
        })?;
        let ctx = context.unwrap_or_default().into_value();
        template
            .render(ctx.clone())
            .map_err(|err| self.body_error(&err, &ctx).cleaned())
    }

    fn body_error(&self, err: &Error, ctx: &Value) -> PromptTemplateError {
        let inner = innermost(err);
        if unwrapped_load_error(inner).is_some() {
            return self.render_error("", "", err, ctx);
        }
        match inner.kind() {
            ErrorKind::UndefinedError | ErrorKind::UnknownMethod | ErrorKind::UnknownFunction => {
                match self.undefined_message(inner, ctx) {
                    Undefined::Security(message) => {
                        unwrapped("jinja2.exceptions.SecurityError", message, inner)
                    }
                    Undefined::Missing(message) => {
                        unwrapped("jinja2.exceptions.UndefinedError", message, inner)
                    }
                }
            }
            ErrorKind::TemplateNotFound => {
                let included = included_name(inner.detail().unwrap_or_default());
                let message = LOAD_FAILURES
                    .with(|f| f.borrow().get(&included).cloned())
                    .unwrap_or(included);
                unwrapped("jinja2.exceptions.TemplateNotFound", message, inner)
            }
            ErrorKind::UnknownFilter | ErrorKind::UnknownTest => {
                let what = if inner.kind() == ErrorKind::UnknownFilter {
                    "filter"
                } else {
                    "test"
                };
                let message = format!("No {what} named {}.", str_repr(&unknown_name(inner)));
                unwrapped("jinja2.exceptions.TemplateAssertionError", message, inner)
            }
            _ => self.render_error("", "", err, ctx),
        }
    }

    fn load_error(&self, name: &str, file_name: &str, err: &Error) -> PromptTemplateError {
        let err = innermost(err);
        if let Some(unwrapped) = unwrapped_load_error(err) {
            return unwrapped;
        }
        match err.kind() {
            ErrorKind::TemplateNotFound => PromptTemplateError::NotFound(format!(
                "template file missing on disk: {}",
                str_repr(file_name)
            )),
            _ => PromptTemplateError::Render(format!(
                "template {} ({}) failed to parse: {}",
                str_repr(name),
                str_repr(file_name),
                syntax_message(err)
            )),
        }
    }

    fn render_error(
        &self,
        name: &str,
        file_name: &str,
        err: &Error,
        ctx: &Value,
    ) -> PromptTemplateError {
        let err = innermost(err);
        let detail = err.detail().unwrap_or_default();
        if let Some(unwrapped) = unwrapped_load_error(err) {
            return unwrapped;
        }
        let in_entry = err.name() == Some(file_name);
        match err.kind() {
            ErrorKind::UndefinedError | ErrorKind::UnknownMethod | ErrorKind::UnknownFunction => {
                match self.undefined_message(err, ctx) {
                    Undefined::Security(message) => PromptTemplateError::Render(format!(
                        "template {} attempted sandboxed operation: {message}",
                        str_repr(name)
                    )),
                    Undefined::Missing(message) => PromptTemplateError::Render(format!(
                        "template {} referenced undefined variable: {message}",
                        str_repr(name)
                    )),
                }
            }
            ErrorKind::TemplateNotFound => {
                let included = included_name(detail);
                let message = LOAD_FAILURES
                    .with(|f| f.borrow().get(&included).cloned())
                    .unwrap_or(included);
                PromptTemplateError::Render(format!(
                    "template {} attempted disallowed include: {message}",
                    str_repr(name)
                ))
            }
            ErrorKind::UnknownFilter | ErrorKind::UnknownTest => {
                let what = if err.kind() == ErrorKind::UnknownFilter {
                    "filter"
                } else {
                    "test"
                };
                let message = format!("No {what} named {}.", str_repr(&unknown_name(err)));
                if in_entry {
                    // Jinja2 finds an unknown filter or test when it compiles
                    // the template.
                    PromptTemplateError::Render(format!(
                        "template {} ({}) failed to parse: {message}",
                        str_repr(name),
                        str_repr(file_name)
                    ))
                } else {
                    unwrapped("jinja2.exceptions.TemplateAssertionError", message, err)
                }
            }
            ErrorKind::SyntaxError => unwrapped(
                "jinja2.exceptions.TemplateSyntaxError",
                syntax_message(err),
                err,
            ),
            ErrorKind::CannotUnpack => unwrapped("TypeError", detail.to_string(), err),
            ErrorKind::InvalidOperation if detail.starts_with("unable to calculate ") => {
                match zero_division(detail) {
                    Some(message) => unwrapped("ZeroDivisionError", message, err),
                    None => unwrapped("TypeError", detail.to_string(), err),
                }
            }
            ErrorKind::TooManyArguments | ErrorKind::MissingArgument => {
                unwrapped("TypeError", detail.to_string(), err)
            }
            _ => tagged_error(detail, err)
                .unwrap_or_else(|| unwrapped("TypeError", detail.to_string(), err)),
        }
    }

    /// The message Jinja2's `StrictUndefined` (or the sandbox) gives for an
    /// undefined value the engine reported.
    fn undefined_message(&self, err: &Error, ctx: &Value) -> Undefined {
        let detail = err.detail();
        if let Some(rest) = detail.and_then(|d| d.strip_prefix(SECURITY_TAG)) {
            return Undefined::Security(rest.to_string());
        }
        if let Some(rest) = detail.and_then(|d| d.strip_prefix(MISSING_TAG)) {
            return Undefined::Missing(rest.to_string());
        }
        let span = error_span(err);
        if err.kind() == ErrorKind::UnknownFunction {
            let name = span
                .split('(')
                .next()
                .unwrap_or_default()
                .trim()
                .to_string();
            return Undefined::Missing(format!("{} is undefined", str_repr(&name)));
        }
        if detail == Some(UNDEFINED_RECEIVER) || (detail.is_none() && !is_identifier(span.trim())) {
            // A method called on, or a filter applied to, an undefined value:
            // the expression before the span names it.
            if let Some(expr) = expression_before_span(err) {
                return self.describe_undefined(err, &expr, ctx);
            }
            return Undefined::Missing("undefined value".to_string());
        }
        let Some(expr) = detail.and_then(undefined_expression) else {
            // A macro parameter the call did not pass.
            if detail.is_none() && is_identifier(span.trim()) {
                return Undefined::Missing(format!(
                    "parameter {} was not provided",
                    str_repr(span.trim())
                ));
            }
            return Undefined::Missing(detail.unwrap_or("undefined value").to_string());
        };
        let expr = if expr.contains("(...)") {
            // The engine names a computed base `(...)`; the source has it.
            let full = if span.starts_with(['.', '[']) {
                format!("{}{span}", expression_before_span(err).unwrap_or_default())
            } else {
                span.clone()
            };
            match split_last_lookup(expr) {
                Some((_, key)) => {
                    let needle = match key.strip_prefix('\'').and_then(|k| k.strip_suffix('\'')) {
                        Some(attr) => format!(".{attr}"),
                        None => format!("[{key}]"),
                    };
                    match full.find(&needle) {
                        Some(at) => format!("{}{needle}", &full[..at]),
                        None => expr.to_string(),
                    }
                }
                None => expr.to_string(),
            }
        } else {
            expr.to_string()
        };
        self.describe_undefined(err, &expr, ctx)
    }

    /// What Jinja2 says when `expr` (a name or a lookup) is undefined.
    fn describe_undefined(&self, err: &Error, expr: &str, ctx: &Value) -> Undefined {
        if is_identifier(expr) {
            return Undefined::Missing(format!("{} is undefined", str_repr(expr)));
        }
        let Some((base, key)) = split_last_lookup(expr) else {
            return Undefined::Missing(format!("{} is undefined", str_repr(expr)));
        };
        let key_value = self
            .eval(&key, ctx)
            .unwrap_or_else(|| Value::from(key.as_str()));
        if is_identifier(base)
            && let Some(type_name) = local_type_name(err, base)
        {
            return attribute_message_named(
                &type_name,
                &py_class_from_type(&type_name),
                &key_value,
            );
        }
        match self.eval(base, ctx) {
            Some(base) => attribute_message(&base, &key_value),
            None if is_identifier(base) && !self.defined(base, ctx) => {
                Undefined::Missing(format!("{} is undefined", str_repr(base)))
            }
            None => Undefined::Missing(format!("{} is undefined", str_repr(expr))),
        }
    }

    fn defined(&self, name: &str, ctx: &Value) -> bool {
        ctx.get_attr(name).is_ok_and(|v| !v.is_undefined())
    }

    fn eval(&self, expr: &str, ctx: &Value) -> Option<Value> {
        let compiled = self.env.compile_expression_owned(expr.to_string()).ok()?;
        let value = compiled.eval(ctx.clone()).ok()?;
        (!value.is_undefined()).then_some(value)
    }
}

/// The expression just before the error's span inside its tag: the value a
/// failing method call, lookup or filter was applied to.
fn expression_before_span(err: &Error) -> Option<String> {
    let source = err.template_source()?;
    let range = err.range()?;
    let before = source.get(..range.start)?;
    let start = before
        .rfind("{{")
        .map(|i| i + 2)
        .max(before.rfind("{%").map(|i| i + 2))?;
    let mut expr = before[start..].trim_start_matches(['-', '+']).trim();
    for keyword in ["if ", "elif ", "set ", "for ", "with "] {
        if let Some(rest) = expr.strip_prefix(keyword) {
            expr = rest.trim();
        }
    }
    // The last operand: after an operator, `=`, `(`, `,` or ` in `.
    let cut = expr
        .rfind(|c: char| {
            matches!(
                c,
                '=' | '(' | ',' | '~' | '+' | '-' | '*' | '/' | '%' | '>' | '<'
            )
        })
        .map(|i| i + 1)
        .unwrap_or(0);
    let mut expr = expr[cut..].trim();
    if let Some(idx) = expr
        .rfind(" in ")
        .or_else(|| expr.rfind(" and "))
        .or_else(|| expr.rfind(" or "))
    {
        expr = expr[idx..]
            .split_once(' ')
            .map(|(_, r)| r.trim())
            .unwrap_or(expr);
        expr = expr.split_once(' ').map(|(_, r)| r.trim()).unwrap_or(expr);
    }
    let expr = expr
        .strip_prefix("not ")
        .unwrap_or(expr)
        .trim_end_matches('|')
        .trim();
    (!expr.is_empty()).then(|| expr.to_string())
}

/// `X` of the engine's "`X` is undefined" (with an optional
/// " (from file:line)").
fn undefined_expression(detail: &str) -> Option<&str> {
    let rest = detail.strip_prefix('`')?;
    let end = rest.find("` is undefined")?;
    Some(&rest[..end])
}

/// The innermost engine error: an error inside an included template comes
/// wrapped in one that names the include.
fn innermost(err: &Error) -> &Error {
    let mut current = err;
    while let Some(inner) =
        std::error::Error::source(current).and_then(|s| s.downcast_ref::<Error>())
    {
        current = inner;
    }
    current
}

/// Python's `ZeroDivisionError` message for the engine's
/// "unable to calculate <a> <op> <b>", as the interpreter the crate answers
/// as ([`python_minor`](crate::runtime::text_analysis::python_minor)) words it.
fn zero_division(detail: &str) -> Option<String> {
    zero_division_on(detail, crate::runtime::text_analysis::python_minor())
}

/// [`zero_division`] on CPython `3.<minor>`: 3.14 says "division by zero" of
/// every operator, 3.13 adds "by zero" to the float modulo of 3.12.
fn zero_division_on(detail: &str, minor: u32) -> Option<String> {
    let expr = detail.strip_prefix("unable to calculate ")?;
    let mut parts = expr.split_whitespace();
    let (a, op, b) = (parts.next()?, parts.next()?, parts.next()?);
    if op == "**" {
        // Zero to a negative power.
        let zero = a.parse::<f64>().is_ok_and(|a| a == 0.0);
        let negative = b.parse::<f64>().is_ok_and(|b| b < 0.0);
        return (zero && negative).then(|| {
            if minor >= 14 {
                "zero to a negative power"
            } else {
                "0.0 cannot be raised to a negative power"
            }
            .to_string()
        });
    }
    // The engine writes a bool as `true` / `false` and an int as its digits;
    // anything else is a float (`1.5`, `1e16`, `NaN`, `inf`).
    let is_bool = |x: &str| matches!(x, "true" | "false" | "True" | "False");
    let is_float = |x: &str| {
        !(is_bool(x)
            || x.trim_start_matches('-')
                .bytes()
                .all(|c| c.is_ascii_digit()))
    };
    let b_zero = matches!(b, "false" | "False")
        || b.trim_start_matches('-')
            .trim_start_matches('0')
            .trim_start_matches('.')
            .trim_start_matches('0')
            .is_empty();
    if !b_zero {
        return None;
    }
    let float = is_float(b) || is_float(a);
    if minor >= 14 {
        return matches!(op, "/" | "//" | "%").then(|| "division by zero".to_string());
    }
    Some(
        match (op, float) {
            ("/", false) => "division by zero",
            ("/", true) => "float division by zero",
            ("//", false) => "integer division or modulo by zero",
            ("//", true) => "float floor division by zero",
            ("%", false) => "integer modulo by zero",
            ("%", true) if minor >= 13 => "float modulo by zero",
            ("%", true) => "float modulo",
            _ => return None,
        }
        .to_string(),
    )
}

enum Undefined {
    Security(String),
    Missing(String),
}

/// What Jinja2 says about `base.key` when `key` did not resolve.
fn attribute_message(base: &Value, key: &Value) -> Undefined {
    if let Some(invalid) = base.downcast_object_ref::<Invalid>() {
        return Undefined::Security(invalid.message.clone());
    }
    if let Some(name) = key.as_str() {
        if name.starts_with('_') && builtin_has_attribute(base, name) {
            return Undefined::Security(format!(
                "access to attribute {} of {} object is unsafe.",
                str_repr(name),
                str_repr(&py_class_name(base))
            ));
        }
        return Undefined::Missing(format!(
            "{} has no attribute {}",
            str_repr(&py_type_name(base)),
            str_repr(name)
        ));
    }
    Undefined::Missing(format!(
        "{} has no element {}",
        py_type_name(base),
        super::value::py_repr(key).unwrap_or_default()
    ))
}

/// What Jinja2 says about `key` missing on a value of type `type_name`
/// (`"dict object"`, `"None"`) whose class is `class`.
fn attribute_message_named(type_name: &str, class: &str, key: &Value) -> Undefined {
    if let Some(name) = key.as_str() {
        if name.starts_with('_') && class_has_attribute(class, name) {
            return Undefined::Security(format!(
                "access to attribute {} of {} object is unsafe.",
                str_repr(name),
                str_repr(class)
            ));
        }
        return Undefined::Missing(format!(
            "{} has no attribute {}",
            str_repr(type_name),
            str_repr(name)
        ));
    }
    Undefined::Missing(format!(
        "{type_name} has no element {}",
        super::value::py_repr(key).unwrap_or_default()
    ))
}

fn py_class_from_type(type_name: &str) -> String {
    match type_name.strip_suffix(" object") {
        Some(name) => name.rsplit('.').next().unwrap_or(name).to_string(),
        None => "NoneType".to_string(),
    }
}

/// The type of local `name` as the engine's debug information shows it at
/// the error (a loop variable or a macro parameter, which the context of the
/// render does not hold).
fn local_type_name(err: &Error, name: &str) -> Option<String> {
    let info = err.display_debug_info().to_string();
    let prefix = format!("{name}: ");
    let printed = info.lines().find_map(|line| {
        line.trim_start()
            .strip_prefix(&prefix)
            .map(|rest| rest.trim_end_matches(',').to_string())
    })?;
    let first = printed.chars().next()?;
    Some(
        match printed.as_str() {
            "none" | "None" => "None",
            "true" | "false" | "True" | "False" => "bool object",
            "undefined" | "Undefined" => return None,
            _ if first == '"' => "str object",
            _ if first == '[' => "list object",
            _ if first == '(' => "tuple object",
            _ if first == '{' || printed.starts_with("OrderedMap") => "dict object",
            _ if first.is_ascii_digit() || first == '-' => {
                if printed.contains(['.', 'e', 'i', 'n']) {
                    "float object"
                } else {
                    "int object"
                }
            }
            _ => return None,
        }
        .to_string(),
    )
}

/// Underscore attributes every Python object has (`dir(object)`, 3.12).
const OBJECT_ATTRS: &[&str] = &[
    "__class__",
    "__delattr__",
    "__dir__",
    "__doc__",
    "__eq__",
    "__format__",
    "__ge__",
    "__getattribute__",
    "__getstate__",
    "__gt__",
    "__hash__",
    "__init__",
    "__init_subclass__",
    "__le__",
    "__lt__",
    "__ne__",
    "__new__",
    "__reduce__",
    "__reduce_ex__",
    "__repr__",
    "__setattr__",
    "__sizeof__",
    "__str__",
    "__subclasshook__",
];
const STR_ATTRS: &[&str] = &[
    "__add__",
    "__contains__",
    "__getitem__",
    "__getnewargs__",
    "__iter__",
    "__len__",
    "__mod__",
    "__mul__",
    "__rmod__",
    "__rmul__",
];
const INT_ATTRS: &[&str] = &[
    "__abs__",
    "__add__",
    "__and__",
    "__bool__",
    "__ceil__",
    "__divmod__",
    "__float__",
    "__floor__",
    "__floordiv__",
    "__getnewargs__",
    "__index__",
    "__int__",
    "__invert__",
    "__lshift__",
    "__mod__",
    "__mul__",
    "__neg__",
    "__or__",
    "__pos__",
    "__pow__",
    "__radd__",
    "__rand__",
    "__rdivmod__",
    "__rfloordiv__",
    "__rlshift__",
    "__rmod__",
    "__rmul__",
    "__ror__",
    "__round__",
    "__rpow__",
    "__rrshift__",
    "__rshift__",
    "__rsub__",
    "__rtruediv__",
    "__rxor__",
    "__sub__",
    "__truediv__",
    "__trunc__",
    "__xor__",
];
const FLOAT_ATTRS: &[&str] = &[
    "__abs__",
    "__add__",
    "__bool__",
    "__ceil__",
    "__divmod__",
    "__float__",
    "__floor__",
    "__floordiv__",
    "__getformat__",
    "__getnewargs__",
    "__int__",
    "__mod__",
    "__mul__",
    "__neg__",
    "__pos__",
    "__pow__",
    "__radd__",
    "__rdivmod__",
    "__rfloordiv__",
    "__rmod__",
    "__rmul__",
    "__round__",
    "__rpow__",
    "__rsub__",
    "__rtruediv__",
    "__sub__",
    "__truediv__",
    "__trunc__",
];
const NONE_ATTRS: &[&str] = &["__bool__"];
const LIST_ATTRS: &[&str] = &[
    "__add__",
    "__class_getitem__",
    "__contains__",
    "__delitem__",
    "__getitem__",
    "__iadd__",
    "__imul__",
    "__iter__",
    "__len__",
    "__mul__",
    "__reversed__",
    "__rmul__",
    "__setitem__",
];
const TUPLE_ATTRS: &[&str] = &[
    "__add__",
    "__class_getitem__",
    "__contains__",
    "__getitem__",
    "__getnewargs__",
    "__iter__",
    "__len__",
    "__mul__",
    "__rmul__",
];
const DICT_ATTRS: &[&str] = &[
    "__class_getitem__",
    "__contains__",
    "__delitem__",
    "__getitem__",
    "__ior__",
    "__iter__",
    "__len__",
    "__or__",
    "__reversed__",
    "__ror__",
    "__setitem__",
];

/// Whether the Python object behind an engine value has attribute `name`.
fn builtin_has_attribute(value: &Value, name: &str) -> bool {
    class_has_attribute(&py_class_name(value), name)
}

fn class_has_attribute(class: &str, name: &str) -> bool {
    if OBJECT_ATTRS.contains(&name) {
        return true;
    }
    let own: &[&str] = match class {
        "str" => STR_ATTRS,
        "int" | "bool" => INT_ATTRS,
        "float" => FLOAT_ATTRS,
        "NoneType" => NONE_ATTRS,
        "list" => LIST_ATTRS,
        "tuple" => TUPLE_ATTRS,
        "dict" => DICT_ATTRS,
        _ => &[],
    };
    own.contains(&name)
}

fn is_identifier(text: &str) -> bool {
    let mut chars = text.chars();
    matches!(chars.next(), Some(c) if c.is_alphabetic() || c == '_')
        && chars.all(|c| c.is_alphanumeric() || c == '_')
}

/// `a.b.c` → (`a.b`, `"c"`), `a[0]` → (`a`, `0`).
fn split_last_lookup(expr: &str) -> Option<(&str, String)> {
    if let Some(stripped) = expr.strip_suffix(']') {
        let open = stripped.rfind('[')?;
        return Some((&expr[..open], stripped[open + 1..].to_string()));
    }
    let dot = expr.rfind('.')?;
    let attr = &expr[dot + 1..];
    is_identifier(attr).then(|| (&expr[..dot], format!("'{attr}'")))
}

fn error_span(err: &Error) -> String {
    match (err.template_source(), err.range()) {
        (Some(source), Some(range)) => source.get(range).unwrap_or_default().to_string(),
        _ => String::new(),
    }
}

/// The name of an unknown filter or test: the identifier the span starts
/// with after `|` or `is`.
fn unknown_name(err: &Error) -> String {
    if let Some(detail) = err.detail() {
        // MiniJinja says "filter <name> is unknown" / "test <name> is unknown".
        let mut words = detail.split_whitespace();
        if let (Some(_), Some(name)) = (words.next(), words.next()) {
            return name.trim_matches(['`', '\'', '"']).to_string();
        }
    }
    error_span(err)
}

/// The template a refused include named: MiniJinja says
/// "tried to include non-existing template '<name>'".
fn included_name(detail: &str) -> String {
    if let Some(start) = detail.find('\'')
        && let Some(end) = detail.rfind('\'')
        && end > start
    {
        return no_context::unmarked(&detail[start + 1..end]).to_string();
    }
    detail.to_string()
}

/// Jinja2's parser message for a syntax error the engine reports.
fn syntax_message(err: &Error) -> String {
    let detail = err.detail().unwrap_or("syntax error");
    if let Some(tag) = detail
        .strip_prefix("unknown statement ")
        .map(|t| t.trim().to_string())
    {
        return format!("Encountered unknown tag {}.", str_repr(&tag));
    }
    if detail.starts_with("unexpected end of input")
        && let Some(open) = err.template_source().and_then(innermost_open_block)
    {
        let expected: &[&str] = match open.as_str() {
            "if" => &["elif", "else", "endif"],
            "for" => &["endfor", "else"],
            other => {
                return format!(
                    "Unexpected end of template. Jinja was looking for the following tags: 'end{other}'. The innermost block that needs to be closed is {}.",
                    str_repr(other)
                );
            }
        };
        let tags: Vec<String> = expected.iter().map(|t| str_repr(t)).collect();
        return format!(
            "Unexpected end of template. Jinja was looking for the following tags: {}. The innermost block that needs to be closed is {}.",
            tags.join(" or "),
            str_repr(&open)
        );
    }
    if detail == "unexpected end of variable block" {
        return "unexpected 'end of print statement'".to_string();
    }
    detail.to_string()
}

/// The innermost block tag left open at the end of `source`.
fn innermost_open_block(source: &str) -> Option<String> {
    const BLOCKS: &[&str] = &[
        "if",
        "for",
        "macro",
        "call",
        "filter",
        "block",
        "with",
        "autoescape",
    ];
    let mut stack: Vec<String> = Vec::new();
    let mut rest = source;
    while let Some(start) = rest.find("{%") {
        let after = &rest[start + 2..];
        let end = after.find("%}").unwrap_or(after.len());
        let body = after[..end].trim_matches(['-', '+', ' ', '\t', '\n']);
        let word = body.split_whitespace().next().unwrap_or_default();
        if BLOCKS.contains(&word) {
            stack.push(word.to_string());
        } else if word == "set" && !body.contains('=') {
            stack.push("set".to_string());
        } else if let Some(closed) = word.strip_prefix("end")
            && stack.last().map(String::as_str) == Some(closed)
        {
            stack.pop();
        }
        rest = &after[end.min(after.len())..];
    }
    stack.pop()
}

fn unwrapped(class: &'static str, message: String, err: &Error) -> PromptTemplateError {
    PromptTemplateError::Unwrapped {
        class,
        message,
        lineno: err.line(),
        filename: err.name().map(str::to_string),
    }
}

/// An error a filter, method or the loader raised as a Python exception of
/// the reference (its detail starts with a tag).
fn tagged_error(detail: &str, err: &Error) -> Option<PromptTemplateError> {
    let rest = detail.strip_prefix('\u{1}')?;
    if let Some(message) = detail.strip_prefix(TYPE_ERROR_TAG) {
        return Some(unwrapped("TypeError", message.to_string(), err));
    }
    if let Some(message) = detail.strip_prefix(OVERFLOW_TAG) {
        return Some(unwrapped("OverflowError", message.to_string(), err));
    }
    let (class, message) = rest.split_once(':')?;
    let class: &'static str = match class {
        "ValueError" => "ValueError",
        "ZeroDivisionError" => "ZeroDivisionError",
        "FilterArgumentError" => "jinja2.exceptions.FilterArgumentError",
        "UnicodeDecodeError" => "UnicodeDecodeError",
        _ => "RuntimeError",
    };
    Some(unwrapped(class, message.to_string(), err))
}

fn unwrapped_load_error(err: &Error) -> Option<PromptTemplateError> {
    let detail = err.detail()?;
    if detail.starts_with("\u{1}UnicodeDecodeError:") {
        return tagged_error(detail, err);
    }
    None
}

fn today_iso() -> String {
    let today = jiff::Zoned::now().date();
    format!(
        "{:04}-{:02}-{:02}",
        today.year(),
        today.month(),
        today.day()
    )
}

thread_local! {
    /// What the loader said about each template it could not load during the
    /// current render, by name: the message Jinja2's `TemplateNotFound`
    /// carries for it.
    static LOAD_FAILURES: RefCell<BTreeMap<String, String>> = const { RefCell::new(BTreeMap::new()) };
}

/// The loader: a name is loadable when it is an entry point (a file of the
/// registry) or in the include allowlist, as the reference's
/// `_AllowlistedFileSystemLoader.get_source` decides.
#[derive(Debug, Clone)]
struct Loader {
    root: TemplateRoot,
    allowed: Arc<BTreeSet<String>>,
}

impl Loader {
    fn load(&self, marked_name: &str) -> Result<Option<TemplateSource>, Error> {
        let name = no_context::unmarked(marked_name);
        let marked = name.len() != marked_name.len();
        if !self.allowed.contains(name) {
            return Err(Error::new(ErrorKind::TemplateNotFound, name.to_string()));
        }
        let loaded = self.load_allowed(name, marked)?;
        if loaded.is_none() {
            let message = match &self.root {
                TemplateRoot::Dir(dir) => format!(
                    "{} not found in search path: {}",
                    str_repr(name),
                    str_repr(&dir.to_string_lossy())
                ),
                TemplateRoot::Bundled => name.to_string(),
            };
            LOAD_FAILURES.with(|f| f.borrow_mut().insert(name.to_string(), message));
        }
        Ok(loaded)
    }

    fn load_allowed(&self, name: &str, marked: bool) -> Result<Option<TemplateSource>, Error> {
        let prepare = |text: &str| {
            let source = jinja2_source(text);
            if marked {
                no_context::without_context(&source)
            } else {
                source
            }
        };
        match &self.root {
            TemplateRoot::Bundled => Ok(BUNDLED_SOURCES
                .iter()
                .find(|(file, _)| *file == name)
                .map(|(_, source)| TemplateSource::new(prepare(source)))),
            TemplateRoot::Dir(dir) => load_from_dir(dir, name, prepare),
        }
        .and_then(|loaded| match loaded {
            Some(source) if uses_do_tag(source.source()) => Err(Error::new(
                ErrorKind::SyntaxError,
                "Encountered unknown tag 'do'.",
            )),
            other => Ok(other),
        })
    }
}

/// Jinja2's `FileSystemLoader.get_source`: `/`-separated pieces, `..`
/// refused, the file read as UTF-8, up to date while its mtime is the same.
fn load_from_dir(
    dir: &Path,
    name: &str,
    prepare: impl Fn(&str) -> String,
) -> Result<Option<TemplateSource>, Error> {
    let mut path = dir.to_path_buf();
    for piece in name.split('/') {
        if piece == ".." {
            return Ok(None);
        }
        if piece.is_empty() || piece == "." {
            continue;
        }
        path.push(piece);
    }
    if !path.is_file() {
        return Ok(None);
    }
    let bytes = std::fs::read(&path)
        .map_err(|_| Error::new(ErrorKind::TemplateNotFound, name.to_string()))?;
    let text = String::from_utf8(bytes).map_err(|e| {
        Error::new(
            ErrorKind::InvalidOperation,
            format!(
                "\u{1}UnicodeDecodeError:'utf-8' codec can't decode byte 0x{:02x} in position {}: invalid start byte",
                e.as_bytes().get(e.utf8_error().valid_up_to()).copied().unwrap_or(0),
                e.utf8_error().valid_up_to()
            ),
        )
    })?;
    let mtime = modified(&path);
    let source = TemplateSource::new(prepare(&text))
        .with_uptodate_check(move || modified(&path) == mtime && mtime.is_some());
    Ok(Some(source))
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// The source as Jinja2's lexer sees it: every `\r\n`, `\r` and `\n` a
/// `\n`, and one trailing newline dropped (`keep_trailing_newline=False`).
pub(crate) fn jinja2_source(source: &str) -> String {
    let normalised = source.replace("\r\n", "\n").replace('\r', "\n");
    let normalised = match normalised.strip_suffix('\n') {
        Some(stripped) => stripped.to_string(),
        None => normalised,
    };
    no_context::mark_imports(&keep_newline_after_raw(&normalised))
}

/// Jinja2's `trim_blocks` does not remove the newline after `{% raw %}`;
/// the engine does, so the newline is doubled for it to remove one.
fn keep_newline_after_raw(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut rest = source;
    while let Some(start) = rest.find("{%") {
        let after = &rest[start + 2..];
        let Some(end) = after.find("%}") else { break };
        let body = &after[..end];
        let tag_end = start + 2 + end + 2;
        out.push_str(&rest[..tag_end]);
        let trimmed = body.trim_start_matches(['-', '+']);
        let right_strip = body.ends_with('-');
        if trimmed.trim() == "raw" && !right_strip && rest[tag_end..].starts_with('\n') {
            out.push('\n');
        }
        rest = &rest[tag_end..];
    }
    out.push_str(rest);
    out
}

/// A `{% do %}` tag: an extension of Jinja2 the reference does not load, so
/// a template using it fails to parse there; the engine knows the tag.
fn uses_do_tag(source: &str) -> bool {
    let mut rest = source;
    while let Some(start) = rest.find("{%") {
        let after = rest[start + 2..]
            .trim_start_matches(['-', '+'])
            .trim_start();
        if after
            .strip_prefix("do")
            .is_some_and(|r| r.starts_with(char::is_whitespace))
        {
            return true;
        }
        rest = &rest[start + 2..];
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_division_is_worded_as_each_interpreter_words_it() {
        let cases = [
            ("unable to calculate 1 / 0", ["division by zero"; 3]),
            (
                "unable to calculate 1 / 0.0",
                [
                    "float division by zero",
                    "float division by zero",
                    "division by zero",
                ],
            ),
            (
                "unable to calculate 1 // 0",
                [
                    "integer division or modulo by zero",
                    "integer division or modulo by zero",
                    "division by zero",
                ],
            ),
            (
                "unable to calculate 1.5 // 0",
                [
                    "float floor division by zero",
                    "float floor division by zero",
                    "division by zero",
                ],
            ),
            (
                "unable to calculate 1 % 0",
                [
                    "integer modulo by zero",
                    "integer modulo by zero",
                    "division by zero",
                ],
            ),
            (
                "unable to calculate 1 % -0.0",
                ["float modulo", "float modulo by zero", "division by zero"],
            ),
        ];
        for (detail, want) in cases {
            for (minor, want) in [12, 13, 14].into_iter().zip(want) {
                assert_eq!(
                    zero_division_on(detail, minor).as_deref(),
                    Some(want),
                    "{detail} on 3.{minor}"
                );
            }
        }
        assert_eq!(zero_division_on("unable to calculate 1 / 2", 14), None);
        // A bool divides as an int, NaN and a big int as what they are.
        assert_eq!(
            zero_division_on("unable to calculate True // 0", 12).as_deref(),
            Some("integer division or modulo by zero")
        );
        assert_eq!(
            zero_division_on("unable to calculate NaN % 0", 13).as_deref(),
            Some("float modulo by zero")
        );
        assert_eq!(
            zero_division_on(
                "unable to calculate 1000000000000000000000000000000 % false",
                12
            )
            .as_deref(),
            Some("integer modulo by zero")
        );
        assert_eq!(zero_division_on("unable to calculate 1 ** 0", 14), None);
        assert_eq!(zero_division_on("unable to calculate 2 ** -1", 14), None);
        for (minor, want) in [
            (12, "0.0 cannot be raised to a negative power"),
            (13, "0.0 cannot be raised to a negative power"),
            (14, "zero to a negative power"),
        ] {
            for detail in [
                "unable to calculate 0 ** -1",
                "unable to calculate -0.0 ** -1.5",
            ] {
                assert_eq!(zero_division_on(detail, minor).as_deref(), Some(want));
            }
        }
    }

    #[test]
    fn trailing_newline_and_line_ends_follow_jinja2() {
        assert_eq!(jinja2_source("a\r\nb\rc\n"), "a\nb\nc");
        assert_eq!(jinja2_source("a\n\n"), "a\n");
        assert_eq!(jinja2_source("a"), "a");
    }

    #[test]
    fn a_body_renders_in_the_providers_environment_and_raises_jinja2s_errors() {
        let provider = JinjaPromptTemplateProvider::new(ProviderOptions::default());
        let mut ctx = OrderedMap::new();
        ctx.insert("who", Value::from("World"));
        assert_eq!(
            provider.render_body(
                "{% from 'macros.j2' import section %}Hi {{ who }}\n",
                Some(ctx)
            ),
            Ok("Hi World".to_string())
        );
        let class_of = |body: &str| match provider.render_body(body, None) {
            Err(PromptTemplateError::Unwrapped { class, .. }) => class,
            other => panic!("{other:?}"),
        };
        assert_eq!(class_of("{{ nope }}"), "jinja2.exceptions.UndefinedError");
        assert_eq!(
            class_of("{{ ''.__class__ }}"),
            "jinja2.exceptions.SecurityError"
        );
        assert_eq!(
            class_of("{% include 'x.j2' %}"),
            "jinja2.exceptions.TemplateNotFound"
        );
        assert_eq!(
            class_of("{% if %}"),
            "jinja2.exceptions.TemplateSyntaxError"
        );
        assert!(provider.check_body("{% if %}").is_err());
    }

    #[test]
    fn unknown_name_lists_known_names_sorted() {
        let provider = JinjaPromptTemplateProvider::new(ProviderOptions {
            registry: Some(vec![
                ("b".into(), "b.j2".into()),
                ("a".into(), "a.j2".into()),
            ]),
            ..ProviderOptions::default()
        });
        assert_eq!(
            provider.render("zz", None),
            Err(PromptTemplateError::NotFound(
                "unknown prompt template: 'zz' — known: ['a', 'b']".into()
            ))
        );
    }
}
