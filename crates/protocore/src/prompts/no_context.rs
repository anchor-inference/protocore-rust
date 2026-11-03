// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `{% import %}` and `{% from ... import %}` without `with context`.
//!
//! In Jinja2 a template imported without context is evaluated without the
//! render's context: its top-level code and its macros see the globals
//! only, and any other free name is undefined. MiniJinja reads the context
//! marker and ignores it: an import always sees the render's context. So the
//! loader marks such an import (the template name it loads gets the
//! [`MARKER`] suffix) and serves the marked name as the template with each
//! of its free names bound, first thing, to an undefined value - which the
//! macros close over, as they would see nothing in Jinja2. The undefined
//! comes from a name nothing defines ([`UNDEFINED_PREFIX`] and the free
//! name); messages give the free name, as Jinja2's do.

use std::collections::BTreeSet;

/// The suffix of a template name imported without context.
pub(crate) const MARKER: &str = "\u{1}without-context";

/// The prefix of the name each free name of a template imported without
/// context is bound to (nothing defines it, so its value is undefined).
pub(crate) const UNDEFINED_PREFIX: &str = "__protocore_without_context__";

/// Names a template imported without context still sees: Jinja2's globals,
/// the engine's, and the names a macro or a loop has of its own.
const SEEN_WITHOUT_CONTEXT: &[&str] = &[
    "range",
    "dict",
    "lipsum",
    "cycler",
    "joiner",
    "namespace",
    "loop",
    "caller",
    "varargs",
    "kwargs",
    "self",
    "super",
];

/// A template name without its [`MARKER`].
pub(crate) fn unmarked(name: &str) -> &str {
    name.strip_suffix(MARKER).unwrap_or(name)
}

/// Every [`MARKER`] and [`UNDEFINED_PREFIX`] taken out of a message.
pub(crate) fn clean(message: &str) -> String {
    message.replace(MARKER, "").replace(UNDEFINED_PREFIX, "")
}

/// `source` with each import that has no `with context` marked: its
/// template expression `E` becomes `(E) ~ "<MARKER>"`. Comments and raw
/// blocks are left as they are; no line is added or removed.
pub(crate) fn mark_imports(source: &str) -> String {
    if !source.contains("import") {
        return source.to_string();
    }
    let mut out = String::with_capacity(source.len() + 32);
    let mut rest = source;
    let mut raw = false;
    loop {
        let tag = rest.find("{%");
        let comment = rest.find("{#");
        let (start, is_comment) = match (tag, comment) {
            (Some(t), Some(c)) if c < t => (c, true),
            (Some(t), _) => (t, false),
            (None, Some(c)) => (c, true),
            (None, None) => break,
        };
        let close = if is_comment { "#}" } else { "%}" };
        let Some(end) = rest[start + 2..].find(close).map(|e| start + 2 + e) else {
            break;
        };
        let body = &rest[start + 2..end];
        out.push_str(&rest[..start + 2]);
        let core = body.trim_matches(['-', '+']).trim();
        let word = core.split_whitespace().next().unwrap_or_default();
        if !is_comment && raw {
            raw = word != "endraw";
            out.push_str(body);
        } else if !is_comment && word == "raw" {
            raw = true;
            out.push_str(body);
        } else if !is_comment && !raw && (word == "import" || word == "from") {
            out.push_str(&mark_tag(body, core, word));
        } else {
            out.push_str(body);
        }
        out.push_str(close);
        rest = &rest[end + 2..];
    }
    out.push_str(rest);
    out
}

/// The body of an import tag, marked unless it imports `with context`.
fn mark_tag(body: &str, core: &str, word: &str) -> String {
    let words: Vec<&str> = core.split_whitespace().collect();
    if words.len() >= 2 && words[words.len() - 2..] == ["with", "context"] {
        return body.to_string();
    }
    let after = &core[word.len()..];
    let split = if word == "import" {
        after.rfind(" as ")
    } else {
        after.find(" import ")
    };
    let Some(split) = split else {
        return body.to_string();
    };
    let expr = after[..split].trim();
    if expr.is_empty() {
        return body.to_string();
    }
    let at = body.find(core).unwrap_or(0);
    format!(
        "{}{word} ({expr}) ~ \"{MARKER}\"{}{}",
        &body[..at],
        &after[split..],
        &body[at + core.len()..]
    )
}

/// `source` (a template imported without context) with each of its free
/// names bound first to an undefined value, on its first line.
pub(crate) fn without_context(source: &str) -> String {
    let free = free_names(source);
    if free.is_empty() {
        return source.to_string();
    }
    let mut out = String::with_capacity(source.len() + free.len() * 48);
    for name in &free {
        out.push_str(&format!("{{% set {name} = {UNDEFINED_PREFIX}{name} %}}"));
    }
    out.push_str(source);
    out
}

/// The names `source` reads and does not define (MiniJinja's own reading),
/// less the ones a template imported without context still sees.
fn free_names(source: &str) -> BTreeSet<String> {
    let env = minijinja::Environment::new();
    let Ok(template) = env.template_from_str(source) else {
        // It does not parse: the render reports it.
        return BTreeSet::new();
    };
    template
        .undeclared_variables(false)
        .into_iter()
        .filter(|name| !SEEN_WITHOUT_CONTEXT.contains(&name.as_str()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_without_context_are_marked_and_nothing_else() {
        let source = "{% from 'm.j2' import f %}{% import \"m.j2\" as m %}\
                      {% from 'm.j2' import f with context %}{% import 'm.j2' as m without context %}\
                      {# {% import 'x' as y %} #}{% raw %}{% import 'r' as r %}{% endraw %}\n{%- import n as k -%}";
        let marked = mark_imports(source);
        assert_eq!(
            marked,
            format!(
                "{{% from ('m.j2') ~ \"{MARKER}\" import f %}}{{% import (\"m.j2\") ~ \"{MARKER}\" as m %}}\
                 {{% from 'm.j2' import f with context %}}{{% import ('m.j2') ~ \"{MARKER}\" as m without context %}}\
                 {{# {{% import 'x' as y %}} #}}{{% raw %}}{{% import 'r' as r %}}{{% endraw %}}\n{{%- import (n) ~ \"{MARKER}\" as k -%}}"
            )
        );
        assert_eq!(marked.lines().count(), source.lines().count());
    }

    #[test]
    fn free_names_are_bound_to_an_undefined_first() {
        let source =
            "{% macro f(a) %}{{ who }}{{ a }}{{ range(2)|list }}{% endmacro %}{% set top = x %}";
        assert_eq!(
            without_context(source),
            format!(
                "{{% set who = {UNDEFINED_PREFIX}who %}}{{% set x = {UNDEFINED_PREFIX}x %}}{source}"
            )
        );
        assert_eq!(without_context("{{ 1 }}"), "{{ 1 }}");
    }
}
