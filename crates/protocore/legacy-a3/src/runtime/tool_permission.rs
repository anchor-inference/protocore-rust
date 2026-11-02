// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The permission pipeline behind one tool call.
//!
//! Four stages decide, in order: the tenant whitelist (and an optional
//! narrower subagent scope), the per-side-effect-class safety policies, a rate
//! limit a host composes in, and the pre-tool hook. The first stage that does
//! not allow wins, so a blocked name never reaches a deny pattern and a deny
//! pattern never reaches the hook.
//!
//! Everything here is a decision over data. Firing the hook is the caller's
//! job, because the hook is the host's.

use std::collections::HashSet;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::contracts::hooks::{HOOK_ACTION_DENY, HOOK_ACTION_MODIFY, HookResult};
use crate::contracts::tool_registry::ToolVisibilityPolicy;
use crate::runtime::tool_dispatch::quoted;
use crate::safety::shell::{DefaultShellSafetyPolicy, ShellPolicyVerdict};

/// Helper-bag key the session grants live under.
pub const HELPERS_METADATA_KEY: &str = "protocore.helpers";

/// Side-effect classes. Protocol values, not operator-tunable: a new tool
/// declares its class rather than an operator configuring one.
pub const SIDE_EFFECT_SANDBOX: &str = "sandbox";
pub const SIDE_EFFECT_HTTP: &str = "http";
pub const SIDE_EFFECT_WORKSPACE: &str = "workspace";
pub const SIDE_EFFECT_STATE_ONLY: &str = "state_only";

/// Tool name to side-effect class for the tools core knows about.
pub const DEFAULT_SIDE_EFFECT_MAP: &[(&str, &str)] = &[
    ("Bash", SIDE_EFFECT_SANDBOX),
    ("PythonExec", SIDE_EFFECT_SANDBOX),
    ("WebFetch", SIDE_EFFECT_HTTP),
    ("Write", SIDE_EFFECT_WORKSPACE),
    ("Edit", SIDE_EFFECT_WORKSPACE),
    ("Read", SIDE_EFFECT_STATE_ONLY),
    ("Grep", SIDE_EFFECT_STATE_ONLY),
    ("Glob", SIDE_EFFECT_STATE_ONLY),
    ("Skill", SIDE_EFFECT_STATE_ONLY),
    ("Agent", SIDE_EFFECT_STATE_ONLY),
    ("ToolSearch", SIDE_EFFECT_STATE_ONLY),
    ("TodoWrite", SIDE_EFFECT_STATE_ONLY),
];

/// The argument names that can carry a shell command.
///
/// The gate runs on raw arguments, before a tool's own input model resolves an
/// alias to its canonical field. Reading only the canonical name would let a
/// call spelled with an alias walk past every deny pattern.
pub const SHELL_COMMAND_ARG_ALIASES: &[&str] = &["command", "cmd", "shell"];

/// The argument names that can carry a workspace path, for the same reason.
pub const WORKSPACE_PATH_ARG_ALIASES: &[&str] = &["file_path", "path"];

/// What the gate decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolPermissionOutcome {
    Allow,
    Deny,
    RequireApproval,
}

impl ToolPermissionOutcome {
    pub const ALL: [Self; 3] = [Self::Allow, Self::Deny, Self::RequireApproval];

    /// Wire value, which upstream also uses as the member name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
            Self::RequireApproval => "require_approval",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.as_str() == value)
    }
}

/// Which stage reached the verdict, for telemetry and audit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionStage {
    Whitelist,
    SafetyPolicy,
    RateLimit,
    Hook,
    Default,
}

impl PermissionStage {
    pub const ALL: [Self; 5] = [
        Self::Whitelist,
        Self::SafetyPolicy,
        Self::RateLimit,
        Self::Hook,
        Self::Default,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Whitelist => "whitelist",
            Self::SafetyPolicy => "safety_policy",
            Self::RateLimit => "rate_limit",
            Self::Hook => "hook",
            Self::Default => "default",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.as_str() == value)
    }
}

/// The envelope one gate run produces.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolPermissionDecision {
    pub outcome: ToolPermissionOutcome,
    pub reason: String,
    pub stage: PermissionStage,
    /// The rewritten arguments a modifying hook produced, when it produced any.
    pub modified_input: Option<IndexMap<String, Value>>,
    /// The token an approval-requiring hook issued, carried back on resume.
    pub approval_token: Option<String>,
}

impl ToolPermissionDecision {
    /// Proceed, with nothing to say about it.
    pub fn allow() -> Self {
        Self {
            outcome: ToolPermissionOutcome::Allow,
            reason: String::new(),
            stage: PermissionStage::Default,
            modified_input: None,
            approval_token: None,
        }
    }

    /// Refuse, naming the stage that refused.
    pub fn deny(reason: impl Into<String>, stage: PermissionStage) -> Self {
        Self {
            outcome: ToolPermissionOutcome::Deny,
            reason: reason.into(),
            stage,
            modified_input: None,
            approval_token: None,
        }
    }

    pub fn allowed(&self) -> bool {
        self.outcome == ToolPermissionOutcome::Allow
    }

    pub fn denied(&self) -> bool {
        self.outcome == ToolPermissionOutcome::Deny
    }

    pub fn requires_approval(&self) -> bool {
        self.outcome == ToolPermissionOutcome::RequireApproval
    }
}

/// Read a string argument from the first alias that carries one.
fn first_string_alias<'a>(
    arguments: &'a IndexMap<String, Value>,
    aliases: &[&str],
) -> Option<&'a str> {
    for alias in aliases {
        if let Some(Value::String(value)) = arguments.get(*alias) {
            return Some(value);
        }
    }
    None
}

/// The shell deny list, for the sandbox class.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShellSafetyPolicyAdapter;

impl ShellSafetyPolicyAdapter {
    pub fn applies_to(side_effect_class: &str) -> bool {
        side_effect_class == SIDE_EFFECT_SANDBOX
    }

    /// The command this call carries, from the first alias that has one.
    pub fn resolve_command(arguments: &IndexMap<String, Value>) -> Option<&str> {
        first_string_alias(arguments, SHELL_COMMAND_ARG_ALIASES)
    }

    pub fn evaluate(&self, arguments: &IndexMap<String, Value>) -> ToolPermissionDecision {
        let Some(command) = Self::resolve_command(arguments) else {
            return ToolPermissionDecision::allow();
        };
        let verdict = DefaultShellSafetyPolicy.evaluate(command);
        if verdict.verdict == ShellPolicyVerdict::Deny {
            return ToolPermissionDecision::deny(verdict.reason, PermissionStage::SafetyPolicy);
        }
        ToolPermissionDecision::allow()
    }
}

/// A URL the reference implementation's parser refuses outright.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct InvalidUrl(pub String);

/// A character a scheme may be spelled with.
fn scheme_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.'
}

/// Refuse a bracketed host that is not an address, the way the parser does.
fn check_bracketed_host(host: &str) -> Result<(), InvalidUrl> {
    if let Some(rest) = host.strip_prefix('v') {
        let (version, remainder) = match rest.split_once('.') {
            Some(split) => split,
            None => return Err(InvalidUrl("IPvFuture address is invalid".to_string())),
        };
        if version.is_empty()
            || !version.chars().all(|c| c.is_ascii_hexdigit())
            || remainder.is_empty()
        {
            return Err(InvalidUrl("IPvFuture address is invalid".to_string()));
        }
        return Ok(());
    }
    match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(_)) => Err(InvalidUrl(
            "An IPv4 address cannot be in brackets".to_string(),
        )),
        Ok(std::net::IpAddr::V6(_)) => Ok(()),
        Err(_) => Err(InvalidUrl(format!(
            "'{host}' does not appear to be an IPv4 or IPv6 address"
        ))),
    }
}

/// The host of a URL, the way the reference implementation's parser reads it.
///
/// A scheme is taken only when what precedes the first colon really spells one;
/// the authority runs from `//` to the next `/`, `?` or `#`; any user info
/// before the last `@` is dropped; a bracketed literal keeps what is inside the
/// first pair of brackets and everything before them goes; otherwise a port is
/// cut at the first colon. The result is lowercased, which is what makes host
/// matching case-insensitive without the case-folding that would quietly widen
/// an allowlist to a different name.
///
/// Brackets that do not pair, and a bracketed host that is not an address, are
/// refused rather than read — the reference parser raises on both, and a caller
/// that sees a decision where the reference saw an exception has been told the
/// call was checked when it was not.
pub fn url_hostname(url: &str) -> Result<String, InvalidUrl> {
    let invalid = || InvalidUrl("Invalid IPv6 URL".to_string());
    let mut rest = url;
    if let Some(colon) = url.find(':') {
        let head = &url[..colon];
        if !head.is_empty()
            && head.starts_with(|c: char| c.is_ascii_alphabetic())
            && head.chars().all(scheme_char)
        {
            rest = &url[colon + 1..];
        }
    }
    let Some(after) = rest.strip_prefix("//") else {
        return Ok(String::new());
    };
    let end = after.find(['/', '?', '#']).unwrap_or(after.len());
    let authority = &after[..end];
    let opens = authority.contains('[');
    let closes = authority.contains(']');
    if opens != closes {
        return Err(invalid());
    }
    let host_and_port = match authority.rfind('@') {
        Some(at) => &authority[at + 1..],
        None => authority,
    };
    let host = match host_and_port.split_once('[') {
        Some((before, bracketed)) => {
            // Nothing may precede the bracket, and nothing may follow the
            // closing one except the port.
            if !before.is_empty() {
                return Err(invalid());
            }
            let (host, port) = bracketed.split_once(']').unwrap_or((bracketed, ""));
            if !port.is_empty() && !port.starts_with(':') {
                return Err(invalid());
            }
            host
        }
        None => host_and_port
            .split_once(':')
            .map(|(host, _)| host)
            .unwrap_or(host_and_port),
    };
    // A pair of brackets anywhere in the authority means the host is asserted
    // to be an address, even when the brackets turned out to be in the user
    // info and the host is an ordinary name.
    if opens {
        check_bracketed_host(host)?;
    }
    Ok(host.to_lowercase())
}

/// A host allowlist for the http class.
///
/// An empty allowlist admits any host; the blocklist always refuses. No name is
/// resolved here — core does no network, and a full guard against a name that
/// resolves somewhere private belongs to the host adapter that stacks on top.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HttpDnsAllowlistPolicy {
    pub allowed_hosts: HashSet<String>,
    pub blocked_hosts: HashSet<String>,
}

impl HttpDnsAllowlistPolicy {
    /// Both sets are lowercased once, so a mixed-case operator entry still
    /// matches the always-lowercase host a URL parses to.
    pub fn new(allowed_hosts: HashSet<String>, blocked_hosts: HashSet<String>) -> Self {
        Self {
            allowed_hosts: allowed_hosts.iter().map(|h| h.to_lowercase()).collect(),
            blocked_hosts: blocked_hosts.iter().map(|h| h.to_lowercase()).collect(),
        }
    }

    pub fn applies_to(side_effect_class: &str) -> bool {
        side_effect_class == SIDE_EFFECT_HTTP
    }

    /// Decide on one call, or refuse a URL the parser cannot read.
    pub fn evaluate(
        &self,
        arguments: &IndexMap<String, Value>,
    ) -> Result<ToolPermissionDecision, InvalidUrl> {
        let Some(Value::String(url)) = arguments.get("url") else {
            return Ok(ToolPermissionDecision::allow());
        };
        let host = url_hostname(url)?;
        if host.is_empty() {
            return Ok(ToolPermissionDecision::deny(
                "url missing host component",
                PermissionStage::SafetyPolicy,
            ));
        }
        if self.blocked_hosts.contains(&host) {
            return Ok(ToolPermissionDecision::deny(
                format!("host {} is on the blocklist", quoted(&host)),
                PermissionStage::SafetyPolicy,
            ));
        }
        if !self.allowed_hosts.is_empty() && !self.allowed_hosts.contains(&host) {
            return Ok(ToolPermissionDecision::deny(
                format!("host {} not in DNS allowlist", quoted(&host)),
                PermissionStage::SafetyPolicy,
            ));
        }
        Ok(ToolPermissionDecision::allow())
    }
}

/// A denied-prefix policy for the workspace class. An empty set allows all.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspacePathPolicy {
    pub denied_path_prefixes: HashSet<String>,
}

impl WorkspacePathPolicy {
    pub fn new(denied_path_prefixes: HashSet<String>) -> Self {
        Self {
            denied_path_prefixes,
        }
    }

    pub fn applies_to(side_effect_class: &str) -> bool {
        side_effect_class == SIDE_EFFECT_WORKSPACE
    }

    /// The path this call carries, from the first alias that has one.
    pub fn resolve_path(arguments: &IndexMap<String, Value>) -> Option<&str> {
        first_string_alias(arguments, WORKSPACE_PATH_ARG_ALIASES)
    }

    pub fn evaluate(&self, arguments: &IndexMap<String, Value>) -> ToolPermissionDecision {
        let Some(path) = Self::resolve_path(arguments) else {
            return ToolPermissionDecision::allow();
        };
        for prefix in &self.denied_path_prefixes {
            let under = format!("{}/", prefix.trim_end_matches('/'));
            if path == prefix || path.starts_with(&under) {
                return ToolPermissionDecision::deny(
                    format!("path {} is denied by tenant policy", quoted(path)),
                    PermissionStage::SafetyPolicy,
                );
            }
        }
        ToolPermissionDecision::allow()
    }
}

/// The side-effect class for a tool.
///
/// A class the tool declares itself wins; otherwise the catalogue decides, and
/// a name nothing knows about is state-only, the most permissive class.
pub fn classify(
    declared: Option<&str>,
    side_effect_map: &IndexMap<String, String>,
    tool_name: &str,
) -> String {
    if let Some(declared) = declared {
        return declared.to_string();
    }
    side_effect_map
        .get(tool_name)
        .cloned()
        .unwrap_or_else(|| SIDE_EFFECT_STATE_ONLY.to_string())
}

/// The default side-effect map, as a map.
pub fn default_side_effect_map() -> IndexMap<String, String> {
    DEFAULT_SIDE_EFFECT_MAP
        .iter()
        .map(|(name, class)| (name.to_string(), class.to_string()))
        .collect()
}

/// The whitelist stage: the tenant policy, then an optional subagent scope.
///
/// The allowed set under a non-empty `visible` whitelist is
/// `visible | pinned | forced_pinned`: both pin sets are advertised to the
/// model unconditionally, so dispatch has to permit them or the model is handed
/// a callable tool that always fails. `blocked` overrides all of it.
pub fn whitelist_stage(
    tool_name: &str,
    visibility_policy: &ToolVisibilityPolicy,
    subagent_whitelist: Option<&[String]>,
) -> Option<ToolPermissionDecision> {
    if !visibility_policy.blocked.is_empty() && visibility_policy.blocked.contains(tool_name) {
        return Some(ToolPermissionDecision::deny(
            format!("tool {} is on the tenant blocked list", quoted(tool_name)),
            PermissionStage::Whitelist,
        ));
    }
    if !visibility_policy.visible.is_empty() {
        let allowed = visibility_policy.visible.contains(tool_name)
            || visibility_policy.pinned.contains(tool_name)
            || visibility_policy.forced_pinned.contains(tool_name);
        if !allowed {
            return Some(ToolPermissionDecision::deny(
                format!(
                    "tool {} is not in the tenant visible set",
                    quoted(tool_name)
                ),
                PermissionStage::Whitelist,
            ));
        }
    }
    if let Some(allow) = subagent_whitelist {
        if !allow.is_empty() && !allow.iter().any(|name| name == tool_name) {
            return Some(ToolPermissionDecision::deny(
                format!("tool {} not in subagent whitelist", quoted(tool_name)),
                PermissionStage::Whitelist,
            ));
        }
    }
    None
}

/// Translate a hook verdict into a permission decision.
///
/// An approval request is read out of the modifications rather than the action,
/// because a hook may ask for one while still allowing.
pub fn project_hook_result(hook_result: &HookResult) -> ToolPermissionDecision {
    if hook_result
        .modifications
        .get("requires_approval")
        .map(is_truthy)
        .unwrap_or(false)
    {
        let token = match hook_result.modifications.get("approval_token") {
            Some(Value::String(token)) => Some(token.clone()),
            _ => None,
        };
        return ToolPermissionDecision {
            outcome: ToolPermissionOutcome::RequireApproval,
            reason: hook_result.reason.clone(),
            stage: PermissionStage::Hook,
            modified_input: None,
            approval_token: token,
        };
    }

    if hook_result.action == HOOK_ACTION_DENY {
        let reason = if hook_result.reason.is_empty() {
            "blocked by policy".to_string()
        } else {
            hook_result.reason.clone()
        };
        return ToolPermissionDecision::deny(reason, PermissionStage::Hook);
    }

    if hook_result.action == HOOK_ACTION_MODIFY {
        if let Some(Value::Object(modified)) = hook_result.modifications.get("tool_input") {
            let reason = if hook_result.reason.is_empty() {
                "modified by hook".to_string()
            } else {
                hook_result.reason.clone()
            };
            return ToolPermissionDecision {
                outcome: ToolPermissionOutcome::Allow,
                reason,
                stage: PermissionStage::Hook,
                modified_input: Some(modified.clone().into_iter().collect()),
                approval_token: None,
            };
        }
        return ToolPermissionDecision {
            outcome: ToolPermissionOutcome::Allow,
            reason: hook_result.reason.clone(),
            stage: PermissionStage::Hook,
            modified_input: None,
            approval_token: None,
        };
    }

    ToolPermissionDecision::allow()
}

/// Whether a JSON value reads as true the way the reference implementation reads one.
fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().map(|n| n != 0.0).unwrap_or(true),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(pairs: &[(&str, &str)]) -> IndexMap<String, Value> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), Value::from(*v)))
            .collect()
    }

    fn hosts(entries: &[&str]) -> HashSet<String> {
        entries.iter().map(|e| e.to_string()).collect()
    }

    #[test]
    fn outcome_and_stage_keep_their_wire_values() {
        assert_eq!(
            ToolPermissionOutcome::RequireApproval.as_str(),
            "require_approval"
        );
        assert_eq!(PermissionStage::SafetyPolicy.as_str(), "safety_policy");
        assert_eq!(
            ToolPermissionOutcome::parse("deny"),
            Some(ToolPermissionOutcome::Deny)
        );
        assert_eq!(PermissionStage::parse("hook"), Some(PermissionStage::Hook));
    }

    #[test]
    fn a_blocked_name_is_denied_at_the_whitelist() {
        let policy = ToolVisibilityPolicy {
            blocked: hosts(&["Banned"]),
            ..Default::default()
        };
        let decision = whitelist_stage("Banned", &policy, None).expect("denied");
        assert!(decision.denied());
        assert_eq!(decision.stage, PermissionStage::Whitelist);
    }

    #[test]
    fn a_whitelist_that_omits_the_tool_denies_it() {
        let policy = ToolVisibilityPolicy {
            visible: hosts(&["OnlyThis"]),
            ..Default::default()
        };
        assert!(whitelist_stage("Other", &policy, None).is_some());
    }

    #[test]
    fn a_pin_is_allowed_past_the_whitelist() {
        let forced = ToolVisibilityPolicy {
            visible: hosts(&["WebFetch"]),
            forced_pinned: hosts(&["Bash"]),
            ..Default::default()
        };
        assert!(whitelist_stage("Bash", &forced, None).is_none());
        let session = ToolVisibilityPolicy {
            visible: hosts(&["WebFetch"]),
            pinned: hosts(&["Bash"]),
            ..Default::default()
        };
        assert!(whitelist_stage("Bash", &session, None).is_none());
    }

    #[test]
    fn a_block_denies_even_a_pin() {
        let policy = ToolVisibilityPolicy {
            visible: hosts(&["WebFetch"]),
            blocked: hosts(&["Bash"]),
            forced_pinned: hosts(&["Bash"]),
            ..Default::default()
        };
        let decision = whitelist_stage("Bash", &policy, None).expect("denied");
        assert_eq!(decision.stage, PermissionStage::Whitelist);
    }

    #[test]
    fn an_empty_subagent_scope_narrows_nothing() {
        let policy = ToolVisibilityPolicy::default();
        assert!(whitelist_stage("Read", &policy, Some(&[])).is_none());
        assert!(whitelist_stage("Read", &policy, Some(&["Grep".to_string()])).is_some());
    }

    #[test]
    fn the_shell_policy_reads_every_command_alias() {
        let adapter = ShellSafetyPolicyAdapter;
        for alias in SHELL_COMMAND_ARG_ALIASES {
            let decision = adapter.evaluate(&args(&[(alias, "sudo rm -rf /")]));
            assert!(decision.denied(), "{alias} should be read");
            assert_eq!(decision.stage, PermissionStage::SafetyPolicy);
        }
        assert!(adapter.evaluate(&args(&[("cmd", "echo hello")])).allowed());
    }

    #[test]
    fn a_non_string_command_is_nothing_to_evaluate() {
        let adapter = ShellSafetyPolicyAdapter;
        let arguments: IndexMap<String, Value> = [("command".to_string(), Value::from(3))]
            .into_iter()
            .collect();
        assert!(adapter.evaluate(&arguments).allowed());
    }

    fn host(url: &str) -> String {
        url_hostname(url).expect("a readable url")
    }

    #[test]
    fn a_url_gives_up_its_host_the_way_the_reference_parser_does() {
        assert_eq!(host("https://api.openai.com/v1/models"), "api.openai.com");
        assert_eq!(host("https://EVIL.example.com/"), "evil.example.com");
        assert_eq!(host("https://user:pw@host.example:8443/x"), "host.example");
        assert_eq!(host("http://[::1]:8080/x"), "::1");
        assert_eq!(host("file:///etc/passwd"), "");
        assert_eq!(host("/just/a/path"), "");
        assert_eq!(host("://x"), "");
        assert_eq!(host("1a://x"), "");
        assert_eq!(host("a:b//c"), "");
        assert_eq!(host("//bare.host/x"), "bare.host");
        assert_eq!(host("https://host.example?q=1"), "host.example");
        assert_eq!(host("https://host.example#f"), "host.example");
    }

    #[test]
    fn an_unreadable_url_is_refused_rather_than_read() {
        assert!(url_hostname("https://[abc").is_err());
        assert!(url_hostname("https://abc]").is_err());
        assert!(url_hostname("https://[notanaddress]/x").is_err());
        assert!(url_hostname("https://[127.0.0.1]/x").is_err());
        assert!(url_hostname("https://[v7.what]/x").is_ok());
        assert!(url_hostname("https://[v.what]/x").is_err());
    }

    #[test]
    fn an_empty_allowlist_admits_any_host() {
        let policy = HttpDnsAllowlistPolicy::default();
        assert!(
            policy
                .evaluate(&args(&[("url", "https://random.example.com/")]))
                .expect("a readable url")
                .allowed()
        );
    }

    #[test]
    fn host_matching_ignores_case_on_both_sides() {
        let allow = HttpDnsAllowlistPolicy::new(hosts(&["Api.OpenAI.com"]), HashSet::new());
        assert!(
            allow
                .evaluate(&args(&[("url", "https://api.openai.com/v1")]))
                .expect("a readable url")
                .allowed()
        );
        let deny = allow
            .evaluate(&args(&[("url", "https://EVIL.example.com/")]))
            .expect("a readable url");
        assert!(deny.reason.contains("allowlist"));
        let blocked = HttpDnsAllowlistPolicy::new(HashSet::new(), hosts(&["Evil.COM"]));
        let decision = blocked
            .evaluate(&args(&[("url", "https://evil.com/x")]))
            .expect("a readable url");
        assert!(decision.reason.contains("blocklist"));
    }

    #[test]
    fn a_blocklist_entry_wins_over_the_allowlist() {
        let policy =
            HttpDnsAllowlistPolicy::new(hosts(&["evil.example.com"]), hosts(&["evil.example.com"]));
        let decision = policy
            .evaluate(&args(&[("url", "https://evil.example.com/")]))
            .expect("a readable url");
        assert!(decision.denied());
        assert!(decision.reason.contains("blocklist"));
    }

    #[test]
    fn a_url_with_no_host_is_refused() {
        let policy = HttpDnsAllowlistPolicy::default();
        let decision = policy
            .evaluate(&args(&[("url", "file:///etc/passwd")]))
            .expect("a readable url");
        assert!(decision.reason.contains("missing host"));
    }

    #[test]
    fn a_name_is_quoted_the_way_the_reference_quotes_one() {
        assert_eq!(quoted("Bash"), "'Bash'");
        assert_eq!(quoted("it's"), "\"it's\"");
        assert_eq!(quoted("say \"hi\""), "'say \"hi\"'");
        assert_eq!(quoted("both ' and \""), "'both \\' and \"'");
        assert_eq!(quoted("a\nb"), "'a\\nb'");
        assert_eq!(quoted("a\\b"), "'a\\\\b'");
    }

    #[test]
    fn a_denied_prefix_covers_the_directory_and_the_exact_path() {
        let policy = WorkspacePathPolicy::new(hosts(&["/etc/secrets"]));
        assert!(
            policy
                .evaluate(&args(&[("file_path", "/etc/secrets/db_password")]))
                .denied()
        );
        assert!(
            policy
                .evaluate(&args(&[("file_path", "/etc/secrets")]))
                .denied()
        );
        assert!(
            policy
                .evaluate(&args(&[("file_path", "/home/user/code.py")]))
                .allowed()
        );
    }

    #[test]
    fn the_first_present_path_alias_decides() {
        let policy = WorkspacePathPolicy::new(hosts(&["/etc"]));
        assert!(policy.evaluate(&args(&[("path", "/etc/passwd")])).denied());
        // Both present: the first alias in the declared order wins.
        assert!(
            policy
                .evaluate(&args(&[
                    ("file_path", "/home/user/x.py"),
                    ("path", "/etc/passwd")
                ]))
                .allowed()
        );
    }

    #[test]
    fn a_class_the_tool_declares_wins_over_the_catalogue() {
        let map = default_side_effect_map();
        assert_eq!(classify(None, &map, "Bash"), SIDE_EFFECT_SANDBOX);
        assert_eq!(classify(None, &map, "ZeroDayTool"), SIDE_EFFECT_STATE_ONLY);
        assert_eq!(
            classify(Some(SIDE_EFFECT_SANDBOX), &map, "WhoKnows"),
            SIDE_EFFECT_SANDBOX
        );
    }

    fn hook(action: &str, reason: &str, modifications: Value) -> HookResult {
        HookResult {
            action: action.to_string(),
            reason: reason.to_string(),
            modifications: match modifications {
                Value::Object(map) => map.into_iter().collect(),
                _ => IndexMap::new(),
            },
            raw_results: Vec::new(),
        }
    }

    #[test]
    fn a_denying_hook_denies_at_the_hook_stage() {
        let decision = project_hook_result(&hook("deny", "policy says no", Value::Null));
        assert!(decision.denied());
        assert_eq!(decision.stage, PermissionStage::Hook);
        assert_eq!(decision.reason, "policy says no");
    }

    #[test]
    fn a_denying_hook_without_a_reason_still_says_something() {
        let decision = project_hook_result(&hook("deny", "", Value::Null));
        assert_eq!(decision.reason, "blocked by policy");
    }

    #[test]
    fn a_modifying_hook_hands_back_the_rewritten_arguments() {
        let decision = project_hook_result(&hook(
            "modify",
            "",
            serde_json::json!({"tool_input": {"v": "redacted"}}),
        ));
        assert!(decision.allowed());
        assert_eq!(
            decision.modified_input.expect("rewritten arguments")["v"],
            Value::from("redacted")
        );
    }

    #[test]
    fn a_modifying_hook_with_nothing_to_modify_just_allows() {
        let decision = project_hook_result(&hook(
            "modify",
            "",
            serde_json::json!({"some_other_field": "x"}),
        ));
        assert!(decision.allowed());
        assert!(decision.modified_input.is_none());
    }

    #[test]
    fn an_approval_request_is_read_out_of_the_modifications() {
        let decision = project_hook_result(&hook(
            "allow",
            "awaiting user",
            serde_json::json!({"requires_approval": true, "approval_token": "tok-abc"}),
        ));
        assert!(decision.requires_approval());
        assert_eq!(decision.approval_token.as_deref(), Some("tok-abc"));
        assert_eq!(decision.reason, "awaiting user");
    }

    #[test]
    fn an_approval_request_without_a_token_carries_none() {
        let decision = project_hook_result(&hook(
            "allow",
            "",
            serde_json::json!({"requires_approval": true, "approval_token": 7}),
        ));
        assert!(decision.requires_approval());
        assert!(decision.approval_token.is_none());
    }
}
