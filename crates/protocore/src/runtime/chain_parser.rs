// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shell-grammar parser: a quote and escape state machine, not a regex.
//!
//! Splits a command line into sub-commands on `|`, `&&`, `||` and `;`, and
//! surfaces `$()` and backtick substitution bodies so a policy can be applied
//! to each of them separately.
//!
//! Translation of protocore/runtime/chain_parser.py @ 5e0f073.

use serde::{Deserialize, Serialize};

/// Inter-command operator surfaced by [`parse_chain`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub enum ChainOperator {
    /// `|`.
    #[serde(rename = "|")]
    Pipe,
    /// `&&`.
    #[serde(rename = "&&")]
    And,
    /// `||`.
    #[serde(rename = "||")]
    Or,
    /// `;`.
    #[serde(rename = ";")]
    Semi,
}

impl ChainOperator {
    /// Every operator, in declaration order.
    pub const ALL: [Self; 4] = [Self::Pipe, Self::And, Self::Or, Self::Semi];

    /// The operator text, which upstream also uses as the wire value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pipe => "|",
            Self::And => "&&",
            Self::Or => "||",
            Self::Semi => ";",
        }
    }

    /// Upstream member name, for a host that reads `.name` rather than `.value`.
    pub fn member_name(self) -> &'static str {
        match self {
            Self::Pipe => "PIPE",
            Self::And => "AND",
            Self::Or => "OR",
            Self::Semi => "SEMI",
        }
    }

    /// Resolve an operator from its text.
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|op| op.as_str() == value)
    }
}

/// The two-character operators, checked before the single-character ones.
pub const TWO_CHAR_OPS: [&str; 2] = ["&&", "||"];

/// The single-character operators.
pub const ONE_CHAR_OPS: [&str; 2] = ["|", ";"];

/// A single sub-command in a chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct CommandSegment {
    /// Verbatim sub-command text, unescaped.
    pub raw: String,
    /// `$()` and backtick substitution bodies found inside this segment.
    pub substitutions: Vec<String>,
    /// Operator that connected this segment to its predecessor; the first
    /// segment has none.
    pub leading_op: Option<ChainOperator>,
}

/// Parse a shell command line into a chain of [`CommandSegment`].
///
/// A single-quoted span keeps everything literal. A double-quoted span keeps
/// operators literal but still executes `$()` and backticks, so those are
/// collected there too and the quoting state is restored on the closing
/// delimiter. Empty or whitespace-only input yields no segments.
pub fn parse_chain(command: &str) -> Vec<CommandSegment> {
    if py_strip(command).is_empty() {
        return Vec::new();
    }

    let chars: Vec<char> = command.chars().collect();
    let n = chars.len();

    let mut segments: Vec<CommandSegment> = Vec::new();
    let mut buf = String::new();
    let mut subs: Vec<String> = Vec::new();
    let mut leading: Option<ChainOperator> = None;

    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut escape = false;

    let mut paren_depth = 0i64;
    let mut paren_buf: Vec<char> = Vec::new();
    let mut in_paren_sub = false;

    let mut backtick = false;
    let mut backtick_buf: Vec<char> = Vec::new();

    while i < n {
        let ch = chars[i];
        if escape {
            buf.push(ch);
            escape = false;
            i += 1;
            continue;
        }
        if ch == '\\' && !in_single {
            buf.push(ch);
            escape = true;
            i += 1;
            continue;
        }

        // Inside `$(` — collect until the matching `)`.
        if in_paren_sub {
            paren_buf.push(ch);
            if ch == '(' {
                paren_depth += 1;
            } else if ch == ')' {
                paren_depth -= 1;
                if paren_depth == 0 {
                    in_paren_sub = false;
                    // `$(` was consumed already; `)` is part of paren_buf.
                    let sub_text: String = paren_buf.iter().collect();
                    let body: String = sub_text
                        .chars()
                        .skip(2)
                        .take(sub_text.chars().count().saturating_sub(3))
                        .collect();
                    subs.push(body);
                    buf.push_str(&sub_text);
                    paren_buf.clear();
                }
            }
            i += 1;
            continue;
        }

        // Inside a backtick span — collect until the closing backtick.
        if backtick {
            backtick_buf.push(ch);
            if ch == '`' {
                backtick = false;
                let sub_text: String = backtick_buf.iter().collect();
                let body: String = sub_text
                    .chars()
                    .skip(1)
                    .take(sub_text.chars().count().saturating_sub(2))
                    .collect();
                subs.push(body);
                buf.push_str(&sub_text);
                backtick_buf.clear();
            }
            i += 1;
            continue;
        }

        // Quote tracking.
        if ch == '\'' && !in_double {
            in_single = !in_single;
            buf.push(ch);
            i += 1;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            buf.push(ch);
            i += 1;
            continue;
        }
        // A single-quoted span is literal: nothing inside it is a substitution
        // or an operator, because the shell does not expand `$()` there.
        if in_single {
            buf.push(ch);
            i += 1;
            continue;
        }

        // `$(` opens a substitution even inside a double-quoted span, because
        // the shell does run it there. The substitution keeps its own buffer
        // and depth counter, so the surrounding quoting state survives the
        // body and is restored on the closing `)`; the policy re-arms every
        // per-substitution deny pattern on the collected body.
        if ch == '$' && i + 1 < n && chars[i + 1] == '(' {
            in_paren_sub = true;
            paren_depth = 1;
            paren_buf.push('$');
            paren_buf.push('(');
            i += 2;
            continue;
        }

        // A backtick substitution is likewise live inside double quotes.
        if ch == '`' {
            backtick = true;
            backtick_buf.push('`');
            i += 1;
            continue;
        }

        // Any other character inside a double-quoted span is literal, so a
        // `|` there is part of the word and does not split the chain.
        if in_double {
            buf.push(ch);
            i += 1;
            continue;
        }

        // Two-character operators, checked before the single-character ones.
        if i + 1 < n {
            let two: String = chars[i..i + 2].iter().collect();
            if TWO_CHAR_OPS.contains(&two.as_str()) {
                let op = ChainOperator::parse(&two).expect("two-character operator");
                flush_segment(&mut segments, &mut buf, &mut subs, leading);
                leading = Some(op);
                i += 2;
                continue;
            }
        }

        // Single-character operators.
        if ONE_CHAR_OPS
            .iter()
            .any(|op| op.chars().eq(std::iter::once(ch)))
        {
            let op = ChainOperator::parse(&ch.to_string()).expect("single-character operator");
            flush_segment(&mut segments, &mut buf, &mut subs, leading);
            leading = Some(op);
            i += 1;
            continue;
        }

        buf.push(ch);
        i += 1;
    }

    flush_segment(&mut segments, &mut buf, &mut subs, leading);
    segments
}

/// Whether Python's `str.isspace` holds for `ch`: Unicode white space plus
/// the four information separators U+001C..U+001F, which `str.strip` also
/// removes.
fn is_py_space(ch: char) -> bool {
    ch.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&ch)
}

/// `str.strip()` with no argument.
fn py_strip(text: &str) -> &str {
    text.trim_matches(is_py_space)
}

/// Close the segment under construction, dropping it when it holds no text.
fn flush_segment(
    segments: &mut Vec<CommandSegment>,
    buf: &mut String,
    subs: &mut Vec<String>,
    leading: Option<ChainOperator>,
) {
    let text = py_strip(buf).to_string();
    if !text.is_empty() {
        segments.push(CommandSegment {
            raw: text,
            substitutions: subs.clone(),
            leading_op: leading,
        });
    }
    buf.clear();
    subs.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bare_command_is_one_segment() {
        let chain = parse_chain("ls -la");
        assert_eq!(chain.len(), 1);
        assert_eq!(chain[0].raw, "ls -la");
        assert_eq!(chain[0].leading_op, None);
    }

    #[test]
    fn operators_split_and_are_recorded() {
        let chain = parse_chain("ls | grep foo");
        assert_eq!(chain.len(), 2);
        assert_eq!(chain[0].raw, "ls");
        assert_eq!(chain[1].raw, "grep foo");
        assert_eq!(chain[1].leading_op, Some(ChainOperator::Pipe));

        let chain = parse_chain("foo && bar || baz");
        assert_eq!(chain.len(), 3);
        assert_eq!(chain[1].leading_op, Some(ChainOperator::And));
        assert_eq!(chain[2].leading_op, Some(ChainOperator::Or));

        let chain = parse_chain("a; b; c");
        assert_eq!(chain.len(), 3);
        assert_eq!(chain[1].leading_op, Some(ChainOperator::Semi));
    }

    #[test]
    fn substitutions_are_collected() {
        assert_eq!(parse_chain("echo $(id)")[0].substitutions, vec!["id"]);
        assert_eq!(
            parse_chain("echo `whoami`")[0].substitutions,
            vec!["whoami"]
        );
        assert_eq!(
            parse_chain("echo $(a $(b) c)")[0].substitutions,
            vec!["a $(b) c"]
        );
    }

    #[test]
    fn quoting_decides_whether_a_substitution_is_live() {
        let chain = parse_chain(r#"cat "$(rm -rf /)""#);
        assert_eq!(chain.len(), 1);
        assert_eq!(chain[0].substitutions, vec!["rm -rf /"]);

        let chain = parse_chain(r#"echo "`whoami`""#);
        assert_eq!(chain[0].substitutions, vec!["whoami"]);

        let chain = parse_chain("echo '$(rm -rf /)'");
        assert_eq!(chain.len(), 1);
        assert!(chain[0].substitutions.is_empty());
    }

    #[test]
    fn a_quoted_operator_does_not_split() {
        let chain = parse_chain(r#"echo "a | b""#);
        assert_eq!(chain.len(), 1);
        assert_eq!(chain[0].raw, r#"echo "a | b""#);
        assert_eq!(parse_chain("echo 'a | b'").len(), 1);
    }

    #[test]
    fn quoting_state_survives_an_inner_substitution() {
        let chain = parse_chain(r#"echo "$(id) | x""#);
        assert_eq!(chain.len(), 1);
        assert_eq!(chain[0].substitutions, vec!["id"]);
    }

    #[test]
    fn blank_input_yields_no_segments() {
        assert!(parse_chain("").is_empty());
        assert!(parse_chain("   ").is_empty());
    }

    #[test]
    fn stripping_follows_python() {
        assert!(parse_chain("\u{1c}\u{1f} ").is_empty());
        assert_eq!(parse_chain("\u{1d}ls\u{1e}")[0].raw, "ls");
        assert_eq!(parse_chain("ls\u{200b}")[0].raw, "ls\u{200b}");
    }

    #[test]
    fn an_escape_keeps_the_next_character_literal() {
        let chain = parse_chain(r"echo a\|b");
        assert_eq!(chain.len(), 1);
        assert_eq!(chain[0].raw, r"echo a\|b");
    }
}
