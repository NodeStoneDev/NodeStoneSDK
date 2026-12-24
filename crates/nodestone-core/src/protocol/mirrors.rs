//! NCP v0.12 WebSeed mirror mounts (`web_seed_mirrors`) and URL variables.
//!
//! The mirror table lives in the NSCL and maps an official WebSeed host (the
//! first path segment of the torrent file tree, `host` or `host:port`) to a
//! list of `{ from, to, note? }` mounts. Matching is a longest-`from` prefix
//! match on the official URL's normalized subpath; each matching base in `to`
//! is expanded and validated independently. An invalid per-host list never
//! falls back to the legacy `info["ns-mirrors"]` map, while a missing host key
//! may.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::protocol::url::normalize_url;

/// One `web_seed_mirrors.<host>[]` mount object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MirrorMount {
    /// Literal prefix applied to the normalized subpath; `""` matches all.
    pub from: String,
    /// Mirror base URL or template; may be empty to explicitly disable
    /// mirroring for the matched subtree.
    pub to: Vec<String>,
    /// Human-readable note; the client ignores its content.
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum HostEntry {
    Mounts(Vec<MirrorMount>),
    /// The key exists but its list does not satisfy the §3.5 type rules.
    Invalid,
}

/// Strictly parsed `web_seed_mirrors` table.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WebSeedMirrors {
    hosts: BTreeMap<String, HostEntry>,
}

impl WebSeedMirrors {
    /// Parses the top-level `web_seed_mirrors` value.
    ///
    /// A non-object top-level value is treated as if the field were absent
    /// (every host key is missing, so legacy fallback still applies). A host
    /// that fails validation is retained as a present-but-invalid key so the
    /// consumer can suppress legacy fallback for it.
    pub fn parse(value: Option<&Value>) -> Self {
        let Some(object) = value.and_then(Value::as_object) else {
            return Self::default();
        };
        let mut hosts = BTreeMap::new();
        for (host, value) in object {
            let entry = parse_host(value);
            hosts.insert(host.clone(), entry);
        }
        WebSeedMirrors { hosts }
    }

    /// Whether the table names this host at all, including invalid lists.
    pub fn contains_host(&self, host: &str) -> bool {
        self.hosts.contains_key(host)
    }

    /// The valid mounts for this host, or `None` when the key is absent or
    /// its value is an invalid list.
    pub fn mounts(&self, host: &str) -> Option<&[MirrorMount]> {
        match self.hosts.get(host) {
            Some(HostEntry::Mounts(mounts)) => Some(mounts.as_slice()),
            _ => None,
        }
    }

    /// Whether the host key exists but its list is invalid.
    pub fn is_host_invalid(&self, host: &str) -> bool {
        matches!(self.hosts.get(host), Some(HostEntry::Invalid))
    }

    /// Iterates every present host key in sorted order.
    ///
    /// The value is `Some(mounts)` for a host with a valid list (possibly an
    /// empty list) and `None` for a present-but-invalid list. Presence is
    /// preserved either way so engine integration can suppress the legacy
    /// fallback for the host.
    pub fn host_entries(&self) -> impl Iterator<Item = (&str, Option<&[MirrorMount]>)> {
        self.hosts.iter().map(|(host, entry)| match entry {
            HostEntry::Mounts(mounts) => (host.as_str(), Some(mounts.as_slice())),
            HostEntry::Invalid => (host.as_str(), None),
        })
    }

    /// Number of host keys, valid or invalid.
    pub fn len(&self) -> usize {
        self.hosts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.hosts.is_empty()
    }

    /// Merges another table for provider unions: host keys already present in
    /// `self` win, missing keys are copied from `other`.
    pub fn merge_first_wins(&mut self, other: &WebSeedMirrors) {
        for (host, entry) in &other.hosts {
            self.hosts
                .entry(host.clone())
                .or_insert_with(|| entry.clone());
        }
    }

    /// Ordered mirror URLs derived from an original WebSeed URL.
    ///
    /// The official URL itself is not included; use [`Self::webseed_urls`]
    /// for the de-duplicated official-plus-mirrors candidate list.
    pub fn mirror_urls(
        &self,
        original_url: &str,
        legacy: Option<&LegacyMirrors>,
        vars: &UrlVars,
    ) -> Vec<String> {
        let Some(target) = WebSeedTarget::parse(original_url) else {
            return Vec::new();
        };
        let mut urls = Vec::new();
        if self.contains_host(&target.host) {
            if let Some(mounts) = self.mounts(&target.host) {
                if let Some(mount) = longest_mount(mounts, &target.subpath) {
                    let tail = &target.subpath[mount.from.len()..];
                    for raw in &mount.to {
                        let Some(base) = expand_url_template(raw, vars) else {
                            continue;
                        };
                        if !valid_mirror_base(&base) {
                            continue;
                        }
                        let mut url = base;
                        if !tail.is_empty() {
                            url.push('/');
                            url.push_str(tail);
                        }
                        push_unique(&mut urls, url);
                    }
                }
            }
        } else if let Some(legacy) = legacy {
            for prefix in legacy.prefixes(&target.host) {
                if !is_absolute_http_url(prefix) {
                    continue;
                }
                let mut url = prefix.trim_end_matches('/').to_string();
                url.push('/');
                url.push_str(&target.subpath);
                push_unique(&mut urls, url);
            }
        }
        urls.retain(|url| url != original_url);
        urls
    }

    /// Official URL followed by mirror URLs, de-duplicated in order.
    pub fn webseed_urls(
        &self,
        original_url: &str,
        legacy: Option<&LegacyMirrors>,
        vars: &UrlVars,
    ) -> Vec<String> {
        let mut urls = vec![original_url.to_string()];
        for url in self.mirror_urls(original_url, legacy, vars) {
            push_unique(&mut urls, url);
        }
        urls
    }
}

fn parse_host(value: &Value) -> HostEntry {
    let Some(items) = value.as_array() else {
        return HostEntry::Invalid;
    };
    let mut mounts = Vec::with_capacity(items.len());
    let mut seen = std::collections::BTreeSet::new();
    for item in items {
        let Some(object) = item.as_object() else {
            return HostEntry::Invalid;
        };
        let from = match object.get("from") {
            Some(value) => match value.as_str() {
                Some(text) => text.to_string(),
                None => return HostEntry::Invalid,
            },
            None => String::new(),
        };
        if !seen.insert(from.clone()) {
            return HostEntry::Invalid;
        }
        let Some(to_values) = object.get("to").and_then(Value::as_array) else {
            return HostEntry::Invalid;
        };
        let mut to = Vec::with_capacity(to_values.len());
        for value in to_values {
            let Some(text) = value.as_str() else {
                return HostEntry::Invalid;
            };
            to.push(text.to_string());
        }
        let note = match object.get("note") {
            Some(value) => match value.as_str() {
                Some(text) => Some(text.to_string()),
                None => return HostEntry::Invalid,
            },
            None => None,
        };
        mounts.push(MirrorMount { from, to, note });
    }
    HostEntry::Mounts(mounts)
}

fn longest_mount<'a>(mounts: &'a [MirrorMount], subpath: &str) -> Option<&'a MirrorMount> {
    mounts
        .iter()
        .filter(|mount| from_matches(&mount.from, subpath))
        .max_by_key(|mount| mount.from.len())
}

/// §3.5 `from` matching: empty matches all; a non-empty prefix matches when it
/// equals the whole subpath or ends in `/` and is a complete leading segment.
/// A `from` that starts with `/`, has an empty segment, or has `.`/`..`
/// segments never matches (it does not invalidate the list).
pub fn from_matches(from: &str, subpath: &str) -> bool {
    if from.is_empty() {
        return true;
    }
    if from.starts_with('/') {
        return false;
    }
    let trimmed = from.strip_suffix('/').unwrap_or(from);
    if trimmed.is_empty()
        || trimmed
            .split('/')
            .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return false;
    }
    if from.ends_with('/') {
        subpath.starts_with(from)
    } else {
        subpath == from
    }
}

/// The legacy `info["ns-mirrors"]` fallback map (`host -> [prefix, ...]`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LegacyMirrors {
    hosts: BTreeMap<String, Vec<String>>,
}

impl LegacyMirrors {
    /// Parses an `info["ns-mirrors"]` value. Non-object values yield an empty
    /// map; non-string or non-array entries are ignored individually.
    pub fn parse(value: Option<&Value>) -> Self {
        let Some(object) = value.and_then(Value::as_object) else {
            return Self::default();
        };
        let mut hosts = BTreeMap::new();
        for (host, value) in object {
            let Some(items) = value.as_array() else {
                continue;
            };
            let prefixes: Vec<String> = items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect();
            if !prefixes.is_empty() {
                hosts.insert(host.clone(), prefixes);
            }
        }
        LegacyMirrors { hosts }
    }

    /// Raw string prefixes recorded for a host.
    pub fn prefixes(&self, host: &str) -> &[String] {
        self.hosts.get(host).map(Vec::as_slice).unwrap_or(&[])
    }
}

fn push_unique(urls: &mut Vec<String>, url: String) {
    if !urls.iter().any(|existing| existing == &url) {
        urls.push(url);
    }
}

/// Values for the four built-in URL variables.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UrlVars {
    provider_url: String,
    namespace: String,
    revision: i64,
}

impl UrlVars {
    /// `provider_url` is the configured original provider root (trailing `/`
    /// removed); `namespace` and `revision` come from the verified manifest.
    pub fn new(provider_url: impl AsRef<str>, namespace: impl Into<String>, revision: i64) -> Self {
        UrlVars {
            provider_url: provider_url.as_ref().trim_end_matches('/').to_string(),
            namespace: namespace.into(),
            revision,
        }
    }

    pub fn provider_url(&self) -> &str {
        &self.provider_url
    }

    pub fn manifest_url(&self) -> String {
        format!("{}/v012/{}", self.provider_url, self.namespace)
    }

    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    pub fn revision(&self) -> i64 {
        self.revision
    }
}

/// One verified provider manifest's mirror table together with the URL
/// variables that expand its `to` bases. Engine integration can read these
/// sources through `Client::web_seed_mirror_sources`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebSeedMirrorSource {
    pub namespace: String,
    pub vars: UrlVars,
    pub mirrors: WebSeedMirrors,
}

impl WebSeedMirrorSource {
    /// Official URL followed by this table's mirror URLs, de-duplicated.
    pub fn candidates(&self, original_url: &str, legacy: Option<&LegacyMirrors>) -> Vec<String> {
        self.mirrors.webseed_urls(original_url, legacy, &self.vars)
    }
}

/// Expands a URL template per NCP §2.1.
///
/// Returns `None` for an unknown or syntactically invalid variable, an
/// unterminated placeholder, or when the result still contains `${` (for
/// example after `$${NAME}` escaping). A lone `$` is left literal.
pub fn expand_url_template(template: &str, vars: &UrlVars) -> Option<String> {
    let mut out = String::with_capacity(template.len());
    let mut chars = template.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '$' {
            out.push(ch);
            continue;
        }
        match chars.peek().copied() {
            Some('$') => {
                chars.next();
                out.push('$');
            }
            Some('{') => {
                chars.next();
                let mut name = String::new();
                let mut closed = false;
                for inner in chars.by_ref() {
                    if inner == '}' {
                        closed = true;
                        break;
                    }
                    name.push(inner);
                }
                if !closed || !valid_variable_name(&name) {
                    return None;
                }
                let value = match name.as_str() {
                    "PROVIDER_URL" => vars.provider_url.clone(),
                    "MANIFEST_URL" => vars.manifest_url(),
                    "NAMESPACE" => vars.namespace.clone(),
                    "REVISION" => vars.revision.to_string(),
                    _ => return None,
                };
                out.push_str(&value);
            }
            _ => out.push('$'),
        }
    }
    if out.contains("${") {
        return None;
    }
    Some(out)
}

fn valid_variable_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_uppercase()
        && bytes.all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}

/// Parses a generic absolute `http(s)` URL: scheme `http`/`https`, a host
/// present, and no userinfo. This deliberately uses a real URL parser rather
/// than NCP-URL normalization, so IPv6 literals, IDNA hosts and percent-
/// encoded path bytes are accepted. Query and Fragment are left to callers.
fn parsed_http_url(url: &str) -> Option<reqwest::Url> {
    let lowercase = url.to_ascii_lowercase();
    let after_scheme = lowercase
        .strip_prefix("https://")
        .or_else(|| lowercase.strip_prefix("http://"))?;
    let parsed = reqwest::Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str()?;
    if host.is_empty() {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    // `Url` exposes an empty username for `http://@host`, so also check that
    // the raw authority exists and contains no userinfo delimiter.
    let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    Some(parsed)
}

/// Validates a mirror base: absolute `http(s)`, a host, no userinfo, Query or
/// Fragment, and no trailing `/`.
pub fn valid_mirror_base(url: &str) -> bool {
    if url.ends_with('/') {
        return false;
    }
    let Some(parsed) = parsed_http_url(url) else {
        return false;
    };
    parsed.query().is_none() && parsed.fragment().is_none()
}

/// Checks for an absolute `http(s)` URL with a host and no userinfo. Query
/// and Fragment are allowed; callers that must reject them use
/// [`valid_mirror_base`] or check the parsed URL directly.
pub fn is_absolute_http_url(url: &str) -> bool {
    parsed_http_url(url).is_some()
}

/// Validates a `delivery.url` after variable expansion: absolute `http(s)`
/// without userinfo. Query and Fragment are allowed for signed direct links.
pub fn valid_delivery_url(url: &str) -> bool {
    parsed_http_url(url).is_some()
}

struct WebSeedTarget {
    host: String,
    subpath: String,
}

impl WebSeedTarget {
    fn parse(original_url: &str) -> Option<Self> {
        let normalized = normalize_url(original_url).ok()?;
        let rest = normalized.split_once("://")?.1;
        let (authority, path) = match rest.find('/') {
            Some(index) => (&rest[..index], &rest[index + 1..]),
            None => (rest, ""),
        };
        Some(WebSeedTarget {
            host: authority.to_ascii_lowercase(),
            subpath: path.to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn vars() -> UrlVars {
        UrlVars::new("https://compass.example", "minecraft", 7)
    }

    fn table(value: Value) -> WebSeedMirrors {
        WebSeedMirrors::parse(Some(&value))
    }

    #[test]
    fn top_level_non_object_is_ignored() {
        for value in [json!(null), json!([]), json!("x"), json!(1)] {
            let mirrors = WebSeedMirrors::parse(Some(&value));
            assert!(mirrors.is_empty());
            assert!(!mirrors.contains_host("libraries.minecraft.net"));
        }
        assert!(!WebSeedMirrors::parse(None).contains_host("a"));
    }

    #[test]
    fn parses_mounts_and_preserves_note_content() {
        let mirrors = table(json!({
            "libraries.minecraft.net": [
                {"from": "com/", "to": ["https://mirror.example/maven"], "note": "primary", "extra": 1},
                {"to": []}
            ]
        }));
        assert!(mirrors.contains_host("libraries.minecraft.net"));
        let mounts = mirrors.mounts("libraries.minecraft.net").unwrap();
        assert_eq!(mounts.len(), 2);
        assert_eq!(mounts[0].from, "com/");
        assert_eq!(mounts[0].to, vec!["https://mirror.example/maven"]);
        assert_eq!(mounts[0].note.as_deref(), Some("primary"));
        assert_eq!(mounts[1].from, "");
        assert!(mounts[1].to.is_empty());
    }

    #[test]
    fn invalid_host_lists_are_sticky_but_other_hosts_survive() {
        let mirrors = table(json!({
            "a.example": null,
            "b.example": {},
            "c.example": [{"to": "https://x.example"}],
            "d.example": [{"to": [1]}],
            "e.example": [{"to": ["https://x.example"], "note": 1}],
            "f.example": [{"from": 1, "to": ["https://x.example"]}],
            "g.example": [{"to": ["https://x.example"]}, {"to": ["https://y.example"]}],
            "h.example": [{"from": "", "to": ["https://x.example"]}, {"to": ["https://y.example"]}],
            "i.example": ["not an object"],
            "ok.example": [{"to": ["https://ok.example"]}]
        }));
        for host in [
            "a.example",
            "b.example",
            "c.example",
            "d.example",
            "e.example",
            "f.example",
            "g.example",
            "h.example",
            "i.example",
        ] {
            assert!(mirrors.contains_host(host), "{host}");
            assert!(mirrors.mounts(host).is_none(), "{host}");
            assert!(mirrors.is_host_invalid(host), "{host}");
        }
        assert_eq!(mirrors.mounts("ok.example").unwrap().len(), 1);
        assert!(!mirrors.is_host_invalid("absent.example"));
        assert!(!mirrors.contains_host("absent.example"));
    }

    #[test]
    fn longest_from_wins_and_invalid_from_never_matches() {
        let mirrors = table(json!({
            "libraries.minecraft.net": [
                {"from": "", "to": ["https://all.example/m"]},
                {"from": "com/mojang/", "to": []},
                {"from": "org/slf4j/", "to": ["https://slf4j.example/m"]}
            ]
        }));
        let legacy = LegacyMirrors::parse(Some(&json!({
            "libraries.minecraft.net": ["https://legacy.example/m"]
        })));
        let maven = |path: &str| format!("https://libraries.minecraft.net/{path}");
        assert!(mirrors
            .mirror_urls(
                &maven("com/mojang/logging/1.1.1/logging-1.1.1.jar"),
                Some(&legacy),
                &vars()
            )
            .is_empty());
        assert_eq!(
            mirrors.mirror_urls(
                &maven("org/slf4j/slf4j-api/2.0.16/slf4j-api-2.0.16.jar"),
                Some(&legacy),
                &vars()
            ),
            vec!["https://slf4j.example/m/slf4j-api/2.0.16/slf4j-api-2.0.16.jar"]
        );
        assert_eq!(
            mirrors.mirror_urls(&maven("a/b.jar"), Some(&legacy), &vars()),
            vec!["https://all.example/m/a/b.jar"]
        );
        assert_eq!(
            mirrors.mirror_urls(&maven("com/mojang/x.jar"), Some(&legacy), &vars()),
            Vec::<String>::new()
        );
    }

    #[test]
    fn from_matching_respects_segment_boundaries() {
        assert!(from_matches("", "a/b"));
        assert!(from_matches("a/", "a/b"));
        assert!(!from_matches("a/", "ab/c"));
        assert!(!from_matches("a", "a/b"));
        assert!(from_matches("a", "a"));
        assert!(!from_matches("a/b/", "a/b"));
        assert!(!from_matches("a/b/", "a/bc"));
        assert!(from_matches("releases/", "releases/x/y"));
        assert!(!from_matches("/a", "a/b"));
        assert!(!from_matches("a//b", "a//b"));
        assert!(!from_matches("a/./b", "a/./b"));
        assert!(!from_matches("a/../b", "a/../b"));
        assert!(!from_matches("a//", "a"));
        assert!(!from_matches("..", ".."));
        assert!(!from_matches(".", "."));
    }

    #[test]
    fn mirrors_expand_variables_and_drop_only_bad_bases() {
        let mirrors = table(json!({
            "libraries.minecraft.net": [{
                "from": "com/",
                "to": [
                    "${PROVIDER_URL}/mirror",
                    "${MANIFEST_URL}/files",
                    "https://host/${NAMESPACE}/${REVISION}",
                    "https://bad/${NOPE}",
                    "https://bad/${lower}",
                    "https://bad/${UNTERMINATED",
                    "https://bad/$${ESCAPED}",
                    "https://user@host/x",
                    "https://bad/query?x=1",
                    "https://bad/fragment#x",
                    "https://bad/trailing/"
                ]
            }]
        }));
        let urls =
            mirrors.mirror_urls("https://libraries.minecraft.net/com/x/y.jar", None, &vars());
        assert_eq!(
            urls,
            vec![
                "https://compass.example/mirror/x/y.jar",
                "https://compass.example/v012/minecraft/files/x/y.jar",
                "https://host/minecraft/7/x/y.jar",
            ]
        );
    }

    #[test]
    fn tail_empty_yields_base_and_duplicates_are_removed() {
        let mirrors = table(json!({
            "libraries.minecraft.net": [{
                "from": "a/b.jar",
                "to": [
                    "https://mirror.example/maven",
                    "https://mirror.example/maven",
                    "http://libraries.minecraft.net/a/b.jar"
                ]
            }]
        }));
        let urls = mirrors.webseed_urls("http://libraries.minecraft.net/a/b.jar", None, &vars());
        assert_eq!(
            urls,
            vec![
                "http://libraries.minecraft.net/a/b.jar",
                "https://mirror.example/maven"
            ]
        );
        assert_eq!(
            mirrors.mirror_urls("http://libraries.minecraft.net/a/b.jar", None, &vars()),
            vec!["https://mirror.example/maven"]
        );
    }

    #[test]
    fn host_keys_are_default_port_stripped_and_custom_ports_kept() {
        let mirrors = table(json!({
            "custom.example:8443": [{"to": ["https://m.example/c"]}],
            "default.example": [{"to": ["https://m.example/d"]}]
        }));
        assert_eq!(
            mirrors.mirror_urls("https://default.example:443/x/y", None, &vars()),
            vec!["https://m.example/d/x/y"]
        );
        assert_eq!(
            mirrors.mirror_urls("https://custom.example:8443/x/y", None, &vars()),
            vec!["https://m.example/c/x/y"]
        );
        assert!(mirrors
            .mirror_urls("https://default.example:8443/x/y", None, &vars())
            .is_empty());
    }

    #[test]
    fn subpaths_use_ncp_url_reencoding() {
        let mirrors = table(json!({
            "libraries.minecraft.net": [{"to": ["https://m.example/m"]}]
        }));
        let urls = mirrors.mirror_urls(
            "https://libraries.minecraft.net/a%20b/c(1)%21.jar",
            None,
            &vars(),
        );
        assert_eq!(urls, vec!["https://m.example/m/a%20b/c(1)!.jar"]);
    }

    #[test]
    fn legacy_fallback_only_when_host_key_is_missing() {
        let legacy = LegacyMirrors::parse(Some(&json!({
            "libraries.minecraft.net": [
                "https://legacy.example/maven/",
                7,
                "not-a-url",
                "https://legacy.example/other"
            ]
        })));
        let empty = WebSeedMirrors::default();
        let urls = empty.mirror_urls(
            "https://libraries.minecraft.net/a/b.jar",
            Some(&legacy),
            &vars(),
        );
        assert_eq!(
            urls,
            vec![
                "https://legacy.example/maven/a/b.jar",
                "https://legacy.example/other/a/b.jar"
            ]
        );

        let present = table(json!({"libraries.minecraft.net": [{"to": []}]}));
        assert!(present
            .mirror_urls(
                "https://libraries.minecraft.net/a/b.jar",
                Some(&legacy),
                &vars()
            )
            .is_empty());

        let invalid = table(json!({"libraries.minecraft.net": null}));
        assert!(invalid
            .mirror_urls(
                "https://libraries.minecraft.net/a/b.jar",
                Some(&legacy),
                &vars()
            )
            .is_empty());

        let other_host_table = table(json!({"other.example": [{"to": ["https://x.example"]}]}));
        assert_eq!(
            other_host_table.mirror_urls(
                "https://libraries.minecraft.net/a/b.jar",
                Some(&legacy),
                &vars()
            ),
            vec![
                "https://legacy.example/maven/a/b.jar",
                "https://legacy.example/other/a/b.jar"
            ]
        );
    }

    #[test]
    fn top_level_non_object_keeps_legacy_fallback() {
        let mirrors = WebSeedMirrors::parse(Some(&json!([])));
        let legacy = LegacyMirrors::parse(Some(&json!({
            "libraries.minecraft.net": ["https://legacy.example/m"]
        })));
        assert_eq!(
            mirrors.mirror_urls(
                "https://libraries.minecraft.net/a.jar",
                Some(&legacy),
                &vars()
            ),
            vec!["https://legacy.example/m/a.jar"]
        );
    }

    #[test]
    fn invalid_original_url_or_unknown_host_produces_no_mirrors() {
        let mirrors = table(json!({"libraries.minecraft.net": [{"to": ["https://m.example"]}]}));
        assert!(mirrors.mirror_urls("not a url", None, &vars()).is_empty());
        assert!(mirrors
            .mirror_urls("https://unknown.example/a", None, &vars())
            .is_empty());
    }

    #[test]
    fn expands_url_variables_per_spec() {
        let vars = vars();
        assert_eq!(
            expand_url_template("${PROVIDER_URL}/a/${NAMESPACE}/${REVISION}", &vars).as_deref(),
            Some("https://compass.example/a/minecraft/7")
        );
        assert_eq!(
            expand_url_template("${MANIFEST_URL}/torrents/x.torrent", &vars).as_deref(),
            Some("https://compass.example/v012/minecraft/torrents/x.torrent")
        );
        assert_eq!(expand_url_template("$$", &vars).as_deref(), Some("$"));
        assert_eq!(expand_url_template("$${X}", &vars), None);
        assert_eq!(expand_url_template("${X}", &vars), None);
        assert_eq!(expand_url_template("${lower}", &vars), None);
        assert_eq!(expand_url_template("${UNTERMINATED", &vars), None);
        assert_eq!(expand_url_template("a${}b", &vars), None);
        assert_eq!(
            expand_url_template("price $5", &vars).as_deref(),
            Some("price $5")
        );
    }

    #[test]
    fn provider_url_trailing_slash_is_removed() {
        let vars = UrlVars::new("https://compass.example///", "ns", 3);
        assert_eq!(vars.manifest_url(), "https://compass.example/v012/ns");
    }

    #[test]
    fn mirror_base_validation_is_strict() {
        assert!(valid_mirror_base("https://m.example/maven"));
        assert!(valid_mirror_base("http://m.example:8080"));
        assert!(valid_mirror_base("https://[2001:db8::1]/maven"));
        assert!(valid_mirror_base("https://[2001:db8::1]:8443/maven"));
        assert!(valid_mirror_base("https://cdn.例子.test/mirror"));
        assert!(valid_mirror_base("https://m.example/a%2Fb/%2e%2e/c"));
        assert!(!valid_mirror_base("https://m.example/maven/"));
        assert!(!valid_mirror_base("https://user@m.example/maven"));
        assert!(!valid_mirror_base("https://user:pass@m.example/maven"));
        assert!(!valid_mirror_base("https://@m.example/maven"));
        assert!(!valid_mirror_base("https://m.example/maven?x=1"));
        assert!(!valid_mirror_base("https://m.example/maven#x"));
        assert!(!valid_mirror_base("ftp://m.example/maven"));
        assert!(!valid_mirror_base("maven"));
        assert!(!valid_mirror_base("https:///maven"));
    }

    #[test]
    fn generic_http_url_accepts_ipv6_and_idn_but_rejects_userinfo() {
        assert!(is_absolute_http_url("https://[2001:db8::1]:8443/x"));
        assert!(is_absolute_http_url("https://cdn.例子.test/x"));
        assert!(is_absolute_http_url("https://m.example/x?q=1#frag"));
        assert!(valid_delivery_url("https://[2001:db8::1]:8443/x"));
        assert!(valid_delivery_url("https://m.example/x?q=1#frag"));
        assert!(valid_delivery_url("https://m.example/a%2Fb"));
        assert!(!valid_delivery_url("https://user@m.example/x"));
        assert!(!valid_delivery_url("https://@m.example/x"));
        assert!(!is_absolute_http_url("http:///x"));
        assert!(!is_absolute_http_url("//m.example/x"));
    }

    #[test]
    fn mirror_candidates_keep_spec_valid_ipv6_idn_and_encoded_bases() {
        let table = WebSeedMirrors::parse(Some(&serde_json::json!({
            "libraries.minecraft.net": [{
                "to": [
                    "https://[2001:db8::1]/maven",
                    "https://[2001:db8::1]:8443/maven",
                    "https://cdn.例子.test/mirror",
                    "https://mirror.example/a%2Fb/%2e%2e/c",
                    "https://user@mirror.example/drop",
                    "https://mirror.example/drop/"
                ]
            }]
        })));
        let vars = UrlVars::new("https://provider.example", "ns", 1);
        let original = "https://libraries.minecraft.net/com/mojang/a.jar";
        assert_eq!(
            table.mirror_urls(original, None, &vars),
            vec![
                "https://[2001:db8::1]/maven/com/mojang/a.jar",
                "https://[2001:db8::1]:8443/maven/com/mojang/a.jar",
                "https://cdn.例子.test/mirror/com/mojang/a.jar",
                "https://mirror.example/a%2Fb/%2e%2e/c/com/mojang/a.jar",
            ]
        );

        let legacy = LegacyMirrors::parse(Some(&serde_json::json!({
            "other.example": ["https://[2001:db8::1]:8443/legacy"]
        })));
        assert_eq!(
            table.mirror_urls("https://other.example/a.jar", Some(&legacy), &vars),
            vec!["https://[2001:db8::1]:8443/legacy/a.jar"]
        );
    }
}
