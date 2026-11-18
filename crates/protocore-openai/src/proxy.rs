// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The proxy `httpx.AsyncClient()` picks from the environment, which is what
//! the reference's provider builds its client with (`trust_env=True` is
//! `httpx`'s default and the provider never passes the argument).
//!
//! Three steps, each of them the reference's, in order:
//!
//! 1. `urllib.request.getproxies_environment()`: every variable named
//!    `<name>_proxy` in any case; where both spellings are set the lowercase
//!    one wins, and an empty lowercase one cancels the other; under CGI
//!    (`REQUEST_METHOD` set) an `HTTP_PROXY` that is not all lowercase is
//!    dropped;
//! 2. `httpx._utils.get_environment_proxies()`: `http`, `https` and `all`
//!    become the patterns `http://`, `https://` and `all://`; `no` is split on
//!    `,` and each entry becomes a pattern with no proxy (`*` anywhere turns
//!    every proxy off; an entry with `://` is a pattern as it stands; an IP
//!    address or `localhost` matches exactly; any other name matches itself and
//!    its subdomains, `.name` its subdomains only);
//! 3. `httpx.URLPattern`: the patterns are sorted (a port first, then the
//!    longer host, then the longer scheme; equal ones keep their order) and
//!    the first one that matches the URL of the request decides - `None` for a
//!    direct connection.
//!
//! All the provider's requests (the chat route and the counting routes) go to
//! one scheme, host and port, so the decision is made once, for `base_url`.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, Ipv6Addr};

/// Why the environment's proxies cannot be used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ProxyError {
    /// `Proxy(url=...)` of `httpx`: `ValueError` at construction.
    #[error("Unknown scheme for proxy URL URL('{0}')")]
    Scheme(String),
    /// `URLPattern(key)`: a key that is not a URL.
    #[error(
        "Proxy keys should use proper URL forms rather than plain scheme strings. Instead of \"{0}\", use \"{0}://\""
    )]
    Pattern(String),
}

/// A URL as far as the matching reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Url {
    scheme: String,
    host: String,
    port: Option<u16>,
}

fn default_port(scheme: &str) -> Option<u16> {
    match scheme {
        "http" | "ws" => Some(80),
        "https" | "wss" => Some(443),
        _ => None,
    }
}

impl Url {
    /// `httpx.URL(text)`'s scheme, host (lowercase, no brackets) and port
    /// (`None` for the scheme's default).
    fn parse(text: &str) -> Url {
        let (scheme, rest) = match text.split_once("://") {
            Some((scheme, rest)) => (scheme.to_ascii_lowercase(), rest),
            None => (String::new(), text),
        };
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let authority = &rest[..end];
        let hostport = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        let (host, port) = if let Some(inner) = hostport.strip_prefix('[') {
            match inner.split_once(']') {
                Some((host, tail)) => (host, tail.strip_prefix(':')),
                None => (inner, None),
            }
        } else {
            match hostport.rsplit_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (hostport, None),
            }
        };
        let port = port
            .and_then(|p| p.parse::<u16>().ok())
            .filter(|p| Some(*p) != default_port(&scheme));
        Url {
            scheme,
            host: host.to_ascii_lowercase(),
            port,
        }
    }
}

/// `httpx.URLPattern`.
#[derive(Debug, Clone)]
struct Pattern {
    scheme: String,
    host: String,
    port: Option<u16>,
    kind: HostMatch,
}

#[derive(Debug, Clone)]
enum HostMatch {
    /// No host, or `*`: any.
    Any,
    /// `*.example.com`: a subdomain, not the domain.
    Subdomain(String),
    /// `*example.com`: the domain or a subdomain.
    Suffix(String),
    /// `example.com`: that host.
    Exact(String),
}

impl Pattern {
    fn new(key: &str) -> Result<Self, ProxyError> {
        if !key.is_empty() && !key.contains(':') {
            return Err(ProxyError::Pattern(key.to_owned()));
        }
        let url = Url::parse(key);
        let scheme = if url.scheme == "all" {
            String::new()
        } else {
            url.scheme
        };
        let host = if url.host == "*" {
            String::new()
        } else {
            url.host.clone()
        };
        let kind = if url.host.is_empty() || url.host == "*" {
            HostMatch::Any
        } else if let Some(domain) = url.host.strip_prefix("*.") {
            HostMatch::Subdomain(domain.to_owned())
        } else if let Some(domain) = url.host.strip_prefix('*') {
            HostMatch::Suffix(domain.to_owned())
        } else {
            HostMatch::Exact(url.host.clone())
        };
        Ok(Pattern {
            scheme,
            host,
            port: url.port,
            kind,
        })
    }

    fn matches(&self, other: &Url) -> bool {
        if !self.scheme.is_empty() && self.scheme != other.scheme {
            return false;
        }
        if !self.host.is_empty() {
            let ok = match &self.kind {
                HostMatch::Any => true,
                HostMatch::Subdomain(domain) => {
                    other.host.len() > domain.len() + 1
                        && other.host.ends_with(&format!(".{domain}"))
                }
                HostMatch::Suffix(domain) => {
                    other.host == *domain || other.host.ends_with(&format!(".{domain}"))
                }
                HostMatch::Exact(host) => other.host == *host,
            };
            if !ok {
                return false;
            }
        }
        if self.port.is_some() && self.port != other.port {
            return false;
        }
        true
    }

    /// `URLPattern.priority`: smaller sorts first.
    fn priority(&self) -> (i64, i64, i64) {
        (
            i64::from(self.port.is_none()),
            -(self.host.chars().count() as i64),
            -(self.scheme.chars().count() as i64),
        )
    }
}

/// `urllib.request.getproxies_environment()` over `vars` (the environment, in
/// the order it is iterated in).
pub fn getproxies_environment(vars: &[(String, String)]) -> BTreeMap<String, String> {
    let mut proxies = BTreeMap::new();
    let mut seen = Vec::new();
    for (name, value) in vars {
        let chars: Vec<char> = name.chars().collect();
        if chars.len() > 5
            && chars[chars.len() - 6] == '_'
            && chars[chars.len() - 5..]
                .iter()
                .collect::<String>()
                .eq_ignore_ascii_case("proxy")
        {
            let proxy_name: String = chars[..chars.len() - 6]
                .iter()
                .collect::<String>()
                .to_lowercase();
            seen.push((name.as_str(), value.as_str(), proxy_name.clone()));
            if !value.is_empty() {
                proxies.insert(proxy_name, value.clone());
            }
        }
    }
    if vars.iter().any(|(name, _)| name == "REQUEST_METHOD") {
        proxies.remove("http");
    }
    for (name, value, proxy_name) in seen {
        if name.ends_with("_proxy") {
            if value.is_empty() {
                proxies.remove(&proxy_name);
            } else {
                proxies.insert(proxy_name, value.to_owned());
            }
        }
    }
    proxies
}

fn is_ipv4(host: &str) -> bool {
    host.split('/')
        .next()
        .is_some_and(|h| h.parse::<Ipv4Addr>().is_ok())
}

fn is_ipv6(host: &str) -> bool {
    host.split('/')
        .next()
        .is_some_and(|h| h.parse::<Ipv6Addr>().is_ok())
}

/// `httpx._utils.get_environment_proxies()`: the pattern and its proxy
/// (`None` for none), in the order of the dict it returns.
pub fn environment_proxies(proxy_info: &BTreeMap<String, String>) -> Vec<(String, Option<String>)> {
    let mut mounts: Vec<(String, Option<String>)> = Vec::new();
    let mut put = |key: String, value: Option<String>| match mounts
        .iter_mut()
        .find(|(known, _)| *known == key)
    {
        Some(slot) => slot.1 = value,
        None => mounts.push((key, value)),
    };
    for scheme in ["http", "https", "all"] {
        if let Some(hostname) = proxy_info.get(scheme).filter(|h| !h.is_empty()) {
            let url = if hostname.contains("://") {
                hostname.clone()
            } else {
                format!("http://{hostname}")
            };
            put(format!("{scheme}://"), Some(url));
        }
    }
    let no_proxy = proxy_info.get("no").map_or("", String::as_str);
    for entry in no_proxy.split(',') {
        let hostname = entry.trim();
        if hostname == "*" {
            // Everything bypasses every proxy.
            return Vec::new();
        }
        if hostname.is_empty() {
            continue;
        }
        if hostname.contains("://") {
            put(hostname.to_owned(), None);
        } else if is_ipv4(hostname) {
            put(format!("all://{hostname}"), None);
        } else if is_ipv6(hostname) {
            put(format!("all://[{hostname}]"), None);
        } else if hostname.eq_ignore_ascii_case("localhost") {
            put(format!("all://{hostname}"), None);
        } else {
            put(format!("all://*{hostname}"), None);
        }
    }
    mounts
}

/// The proxies a client built from this environment holds, matched from the
/// most to the least specific.
#[derive(Debug, Clone)]
pub struct EnvProxies {
    mounts: Vec<(Pattern, Option<String>)>,
}

impl EnvProxies {
    /// What `httpx.AsyncClient()` builds at construction: a bad pattern or a
    /// proxy with a scheme `httpx` does not take is its `ValueError`.
    pub fn new(vars: &[(String, String)]) -> Result<Self, ProxyError> {
        let info = getproxies_environment(vars);
        let mut mounts = Vec::new();
        for (key, url) in environment_proxies(&info) {
            if let Some(url) = &url {
                let scheme = Url::parse(url).scheme;
                if !matches!(scheme.as_str(), "http" | "https" | "socks5" | "socks5h") {
                    return Err(ProxyError::Scheme(url.clone()));
                }
            }
            mounts.push((Pattern::new(&key)?, url));
        }
        mounts.sort_by_key(|(pattern, _)| pattern.priority());
        Ok(Self { mounts })
    }

    /// `_transport_for_url`: the proxy for `url`, `None` for a direct connection.
    pub fn for_url(&self, url: &str) -> Option<&str> {
        let url = Url::parse(url);
        self.mounts
            .iter()
            .find(|(pattern, _)| pattern.matches(&url))
            .and_then(|(_, proxy)| proxy.as_deref())
    }
}

/// The proxy for requests to `base_url` under the process environment.
pub fn proxy_for(base_url: &str, vars: &[(String, String)]) -> Result<Option<String>, ProxyError> {
    Ok(EnvProxies::new(vars)?.for_url(base_url).map(str::to_owned))
}

/// The process environment, as `os.environ` is iterated.
pub fn process_env() -> Vec<(String, String)> {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    fn proxy(base: &str, pairs: &[(&str, &str)]) -> Option<String> {
        proxy_for(base, &env(pairs)).expect("a usable environment")
    }

    #[test]
    fn nothing_set_is_direct() {
        assert_eq!(proxy("http://llm.local:8000/v1", &[]), None);
    }

    #[test]
    fn a_scheme_proxy_applies_to_its_scheme_only() {
        let vars = [("HTTP_PROXY", "proxy:3128")];
        assert_eq!(
            proxy("http://llm.local/v1", &vars).as_deref(),
            Some("http://proxy:3128")
        );
        assert_eq!(proxy("https://llm.local/v1", &vars), None);
    }

    #[test]
    fn the_more_specific_scheme_beats_all_proxy() {
        let vars = [
            ("ALL_PROXY", "http://all:1"),
            ("HTTPS_PROXY", "https://secure:2"),
        ];
        assert_eq!(
            proxy("https://a.example/v1", &vars).as_deref(),
            Some("https://secure:2")
        );
        assert_eq!(
            proxy("http://a.example/v1", &vars).as_deref(),
            Some("http://all:1")
        );
    }

    #[test]
    fn lowercase_wins_and_an_empty_lowercase_cancels() {
        let both = [
            ("HTTP_PROXY", "http://upper:1"),
            ("http_proxy", "http://lower:2"),
        ];
        assert_eq!(
            proxy("http://a.example", &both).as_deref(),
            Some("http://lower:2")
        );
        let reversed = [
            ("http_proxy", "http://lower:2"),
            ("HTTP_PROXY", "http://upper:1"),
        ];
        assert_eq!(
            proxy("http://a.example", &reversed).as_deref(),
            Some("http://lower:2")
        );
        let cancelled = [("HTTP_PROXY", "http://upper:1"), ("http_proxy", "")];
        assert_eq!(proxy("http://a.example", &cancelled), None);
    }

    #[test]
    fn under_cgi_an_uppercase_http_proxy_is_ignored_but_https_is_not() {
        let vars = [
            ("REQUEST_METHOD", "GET"),
            ("HTTP_PROXY", "http://upper:1"),
            ("HTTPS_PROXY", "http://upper:2"),
        ];
        assert_eq!(proxy("http://a.example", &vars), None);
        assert_eq!(
            proxy("https://a.example", &vars).as_deref(),
            Some("http://upper:2")
        );
        let lower = [("REQUEST_METHOD", "GET"), ("http_proxy", "http://lower:1")];
        assert_eq!(
            proxy("http://a.example", &lower).as_deref(),
            Some("http://lower:1")
        );
    }

    #[test]
    fn no_proxy_names_match_themselves_and_their_subdomains() {
        let vars = [("ALL_PROXY", "http://p:1"), ("NO_PROXY", "example.com")];
        assert_eq!(proxy("http://example.com/v1", &vars), None);
        assert_eq!(proxy("http://www.example.com/v1", &vars), None);
        // Not a subdomain: the dot is part of the rule.
        assert_eq!(
            proxy("http://wwwexample.com/v1", &vars).as_deref(),
            Some("http://p:1")
        );
        assert_eq!(
            proxy("http://example.org/v1", &vars).as_deref(),
            Some("http://p:1")
        );
    }

    #[test]
    fn a_leading_dot_means_subdomains_only() {
        let vars = [("ALL_PROXY", "http://p:1"), ("NO_PROXY", ".example.com")];
        assert_eq!(proxy("http://www.example.com", &vars), None);
        assert_eq!(
            proxy("http://example.com", &vars).as_deref(),
            Some("http://p:1")
        );
    }

    #[test]
    fn no_proxy_takes_ips_localhost_ports_and_urls() {
        let vars = [
            ("ALL_PROXY", "http://p:1"),
            (
                "NO_PROXY",
                " 10.0.0.5 , ::1,localhost,svc.internal:8443,https://secure.lan",
            ),
        ];
        assert_eq!(proxy("http://10.0.0.5:8000", &vars), None);
        assert_eq!(
            proxy("http://10.0.0.6:8000", &vars).as_deref(),
            Some("http://p:1")
        );
        assert_eq!(proxy("http://[::1]:8000", &vars), None);
        assert_eq!(proxy("http://localhost:8000", &vars), None);
        // A CIDR range is the address before the slash, as in `httpx`.
        let cidr = [("ALL_PROXY", "http://p:1"), ("NO_PROXY", "192.168.0.0/16")];
        assert_eq!(
            proxy("http://192.168.1.1", &cidr).as_deref(),
            Some("http://p:1")
        );
        assert_eq!(proxy("http://192.168.0.0", &cidr), None);
        // A port in the rule limits the rule to it.
        assert_eq!(proxy("https://svc.internal:8443", &vars), None);
        assert_eq!(
            proxy("https://svc.internal:9000", &vars).as_deref(),
            Some("http://p:1")
        );
        // A URL in the rule limits it to the scheme.
        assert_eq!(proxy("https://secure.lan", &vars), None);
        assert_eq!(
            proxy("http://secure.lan", &vars).as_deref(),
            Some("http://p:1")
        );
    }

    #[test]
    fn a_star_anywhere_in_no_proxy_turns_every_proxy_off() {
        let vars = [("ALL_PROXY", "http://p:1"), ("NO_PROXY", "example.com, *")];
        assert_eq!(proxy("http://a.example", &vars), None);
    }

    #[test]
    fn a_port_in_the_rule_beats_a_longer_host_and_a_longer_host_beats_a_scheme() {
        // `http://` has the longer scheme, `all://*.lan` the longer host: the
        // host decides.
        let vars = [("HTTP_PROXY", "http://p:1"), ("NO_PROXY", ".lan")];
        assert_eq!(proxy("http://box.lan", &vars), None);
        // A rule with a port is matched before one without.
        let vars = [
            ("ALL_PROXY", "http://p:1"),
            ("NO_PROXY", "a.example:81"),
            ("no_proxy", "a.example:81,b.example"),
        ];
        assert_eq!(proxy("http://a.example:81", &vars), None);
        assert_eq!(proxy("http://b.example", &vars), None);
    }

    #[test]
    fn a_default_port_in_a_url_is_no_port_but_in_a_rule_it_is_a_port() {
        // The rule's scheme is `all`, which has no default port: `:80` stays a
        // port that no `http://host` (port 80 read as none) has.
        let vars = [("ALL_PROXY", "http://p:1"), ("NO_PROXY", "a.example:80")];
        assert_eq!(
            proxy("http://a.example", &vars).as_deref(),
            Some("http://p:1")
        );
        assert_eq!(
            proxy("http://a.example:80", &vars).as_deref(),
            Some("http://p:1")
        );
        assert_eq!(
            proxy("http://a.example:8080", &vars).as_deref(),
            Some("http://p:1")
        );
        // The same rule written as a URL takes its scheme's default.
        let vars = [
            ("ALL_PROXY", "http://p:1"),
            ("NO_PROXY", "http://a.example:80"),
        ];
        assert_eq!(proxy("http://a.example", &vars), None);
    }

    #[test]
    fn a_proxy_with_a_scheme_httpx_does_not_take_is_an_error() {
        let error =
            proxy_for("http://a.example", &env(&[("ALL_PROXY", "ftp://p:1")])).expect_err("ftp");
        assert_eq!(error, ProxyError::Scheme("ftp://p:1".into()));
        assert!(proxy_for("http://a.example", &env(&[("ALL_PROXY", "socks5://p:1")])).is_ok());
    }

    #[test]
    fn variables_that_are_not_proxies_are_ignored() {
        let vars = [
            ("FTP_PROXY", "http://p:1"),
            ("PROXY", "http://p:2"),
            ("X_PROXYZ", "y"),
        ];
        assert_eq!(proxy("http://a.example", &vars), None);
    }
}
