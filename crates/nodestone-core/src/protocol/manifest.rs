//! `latest.json` (NSCL) and entry-index parsing for NCP v0.12.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::error::{Error, ErrorCode, ErrorPhase, Result};
use crate::protocol::mirrors::{expand_url_template, valid_delivery_url, UrlVars, WebSeedMirrors};
use crate::util::base64_decode;

const FILETYPE_V012: &str = "nscl/v0.12";
const FILETYPE_LEGACY: &str = "nscl";

fn reject(why: impl Into<String>) -> Error {
    Error::new(
        ErrorCode::ManifestRejected,
        format!("manifest rejected: {}", why.into()),
    )
    .with_phase(ErrorPhase::Parse)
}

fn parse_json(json_text: &str, where_: &str) -> Result<Value> {
    serde_json::from_str(json_text)
        .map_err(|error| reject(format!("{where_} is not valid JSON ({error})")))
}

fn is_lower_hex_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn require_string(object: &Map<String, Value>, key: &str, where_: &str) -> Result<String> {
    let value = object
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| reject(format!("{where_} is missing the string field '{key}'")))?;
    Ok(value.to_string())
}

fn read_integer(object: &Map<String, Value>, key: &str, where_: &str) -> Result<Option<i64>> {
    let Some(value) = object.get(key) else {
        return Ok(None);
    };
    let Some(number) = value.as_number() else {
        return Err(reject(format!("{where_} field '{key}' is not an integer")));
    };
    if !number.is_i64() && !number.is_u64() {
        return Err(reject(format!("{where_} field '{key}' is not an integer")));
    }
    match number.as_i64() {
        Some(value) => Ok(Some(value)),
        None => Err(reject(format!("{where_} field '{key}' is out of range"))),
    }
}

/// The variant a delivery advertises.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryKind {
    Integrated,
    Url,
    Magnetic,
}

/// One `assets.*[hash].delivery` variant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delivery {
    pub kind: DeliveryKind,
    /// Derived from the container, never read from the JSON.
    pub integrated_type: String,
    pub payload: Vec<u8>,
    pub urls: Vec<String>,
    pub magnet: String,
}

/// One entry of `assets.torrents`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TorrentEntry {
    pub torrenthash: String,
    pub delivery: Delivery,
}

/// One entry of `assets.direct_file`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectFileEntry {
    pub sha256: String,
    /// `-1` when the manifest does not publish a size.
    pub size: i64,
    pub delivery: Delivery,
}

/// The parsed content of a `latest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Manifest {
    pub filetype: String,
    pub namespace_id: String,
    pub revision: i64,
    pub generated_by: String,
    pub generate_date: String,
    /// True for NCP v0.12 (split containers and an `nsci` reference).
    pub v012: bool,
    /// `sha256:<digest>` for v0.12; empty for a legacy manifest.
    pub nsci: String,
    /// Legacy inline NSFID mapping; empty for v0.12 until the entry-index
    /// document is fetched and verified separately.
    pub raw_kv: BTreeMap<String, String>,
    pub torrents: BTreeMap<String, TorrentEntry>,
    pub direct_files: BTreeMap<String, DirectFileEntry>,
    /// Parsed top-level `web_seed_mirrors` table (empty when absent).
    pub web_seed_mirrors: WebSeedMirrors,
    pub source_url: String,
}

/// The entry-index document a v0.12 `nsci` names.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NsciDocument {
    /// Left empty by the parser; the caller fills it after verifying bytes.
    pub sha256: String,
    pub revision: i64,
    pub raw_kv: BTreeMap<String, String>,
}

#[derive(Clone, Copy)]
enum Container {
    Torrents,
    DirectFile,
}

fn container_path(container: Container) -> &'static str {
    match container {
        Container::Torrents => "assets.torrents",
        Container::DirectFile => "assets.direct_file",
    }
}

fn container_payload_type(container: Container) -> &'static str {
    match container {
        Container::Torrents => "torrent",
        Container::DirectFile => "raw_file",
    }
}

fn parse_delivery(node: &Value, hash: &str, container: Container) -> Result<Delivery> {
    let Some(object) = node.as_object() else {
        return Err(reject(format!("delivery of {hash} is not an object")));
    };
    for key in object.keys() {
        if key != "integrated" && key != "url" && key != "magnetic" {
            return Err(reject(format!(
                "delivery of {hash} carries the unknown field '{key}', expected one of integrated, url, or magnetic"
            )));
        }
    }

    let has_integrated = object.contains_key("integrated");
    let has_url = object.contains_key("url");
    let has_magnetic = object.contains_key("magnetic");
    if !has_integrated && !has_url && !has_magnetic {
        return Err(reject(format!(
            "delivery of {hash} carries none of integrated, url, or magnetic"
        )));
    }
    if has_integrated && (has_url || has_magnetic) {
        let reference = if has_url { "url" } else { "magnetic" };
        return Err(reject(format!(
            "delivery of {hash} combines 'integrated' with '{reference}'; an embedded payload cannot also be referenced"
        )));
    }

    let mut delivery = Delivery {
        kind: DeliveryKind::Integrated,
        integrated_type: container_payload_type(container).to_string(),
        payload: Vec::new(),
        urls: Vec::new(),
        magnet: String::new(),
    };

    if has_integrated {
        let integrated = object
            .get("integrated")
            .and_then(Value::as_object)
            .ok_or_else(|| reject(format!("delivery.integrated of {hash} is not an object")))?;

        if let Some(type_value) = integrated.get("type") {
            let Some(claimed) = type_value.as_str() else {
                return Err(reject(format!(
                    "delivery.integrated.type of {hash} is not a string"
                )));
            };
            let claimed = claimed.trim();
            if claimed != delivery.integrated_type {
                return Err(reject(format!(
                    "delivery.integrated.type of {hash} is '{claimed}', but {} publishes '{}' payloads",
                    container_path(container),
                    delivery.integrated_type
                )));
            }
        }

        let payload = require_string(
            integrated,
            "payload",
            &format!("delivery.integrated of {hash}"),
        )?;
        let Some(decoded) = base64_decode(&payload) else {
            return Err(reject(format!(
                "delivery.integrated.payload of {hash} is not valid base64"
            )));
        };
        if decoded.is_empty() {
            return Err(reject(format!(
                "delivery.integrated.payload of {hash} is empty"
            )));
        }
        delivery.payload = decoded;
        return Ok(delivery);
    }

    if has_url {
        let urls = object.get("url").expect("checked presence");
        delivery.kind = DeliveryKind::Url;
        let add = |entry: &Value, out: &mut Vec<String>| -> Result<()> {
            let Some(text) = entry.as_str() else {
                return Err(reject(format!(
                    "delivery.url of {hash} contains a non-string entry"
                )));
            };
            let text = text.trim();
            if text.is_empty() {
                return Err(reject(format!(
                    "delivery.url of {hash} contains an empty URL"
                )));
            }
            out.push(text.to_string());
            Ok(())
        };
        match urls {
            Value::String(_) => add(urls, &mut delivery.urls)?,
            Value::Array(entries) => {
                for entry in entries {
                    add(entry, &mut delivery.urls)?;
                }
                if delivery.urls.is_empty() {
                    return Err(reject(format!("delivery.url of {hash} is an empty list")));
                }
            }
            _ => {
                return Err(reject(format!(
                    "delivery.url of {hash} is neither a string nor a list of URLs"
                )));
            }
        }
    }

    if has_magnetic {
        if matches!(container, Container::DirectFile) {
            return Err(reject(format!(
                "delivery.magnetic of {hash} is not allowed in assets.direct_file; a raw file has no swarm"
            )));
        }
        let magnetic = object
            .get("magnetic")
            .and_then(Value::as_str)
            .ok_or_else(|| reject(format!("delivery.magnetic of {hash} is not a string")))?;
        delivery.magnet = magnetic.trim().to_string();
        if !delivery.magnet.starts_with("magnet:?") {
            return Err(reject(format!(
                "delivery.magnetic of {hash} is not a magnet link (expected a 'magnet:?' prefix)"
            )));
        }
        if !has_url {
            delivery.kind = DeliveryKind::Magnetic;
        }
    }

    Ok(delivery)
}

fn parse_raw_kv(node: &Value, where_: &str) -> Result<BTreeMap<String, String>> {
    let Some(object) = node.as_object() else {
        return Err(reject(format!("{where_} is not an object")));
    };
    let mut out = BTreeMap::new();
    for (key, value) in object {
        let url_key = key.starts_with("url:") && key.len() > 4;
        let hash_key = key.starts_with("sha256:") && key.len() > 7;
        if !url_key && !hash_key {
            return Err(reject(format!(
                "{where_} contains the key '{key}', which is neither a url: nor a sha256: identifier"
            )));
        }
        let Some(hash) = value.as_str() else {
            return Err(reject(format!("{where_}['{key}'] is not a string")));
        };
        if !is_lower_hex_hash(hash) {
            return Err(reject(format!(
                "{where_}['{key}'] is not a 64 character lowercase hex hash"
            )));
        }
        out.insert(key.clone(), hash.to_string());
    }
    Ok(out)
}

fn parse_torrents_container(node: &Value, manifest: &mut Manifest) -> Result<()> {
    let Some(object) = node.as_object() else {
        return Err(reject("assets.torrents is not an object"));
    };
    for (hash, entry) in object {
        if !is_lower_hex_hash(hash) {
            return Err(reject(format!(
                "assets.torrents contains '{hash}', which is not a 64 character lowercase hex hash"
            )));
        }
        let Some(entry) = entry.as_object() else {
            return Err(reject(format!(
                "assets.torrents['{hash}'] is not an object"
            )));
        };
        let Some(delivery) = entry.get("delivery") else {
            return Err(reject(format!("assets.torrents['{hash}'] has no delivery")));
        };
        manifest.torrents.insert(
            hash.clone(),
            TorrentEntry {
                torrenthash: hash.clone(),
                delivery: parse_delivery(delivery, hash, Container::Torrents)?,
            },
        );
    }
    Ok(())
}

fn parse_direct_file_container(node: &Value, manifest: &mut Manifest) -> Result<()> {
    let Some(object) = node.as_object() else {
        return Err(reject("assets.direct_file is not an object"));
    };
    for (hash, entry) in object {
        if !is_lower_hex_hash(hash) {
            return Err(reject(format!(
                "assets.direct_file contains '{hash}', which is not a 64 character lowercase hex SHA-256"
            )));
        }
        let Some(entry) = entry.as_object() else {
            return Err(reject(format!(
                "assets.direct_file['{hash}'] is not an object"
            )));
        };
        let mut size = -1;
        // §2: an omitted or invalid `size` is treated as unknown. It is a
        // display hint only and never participates in integrity checks.
        if let Some(value) = entry.get("size").and_then(Value::as_i64) {
            if value >= 0 {
                size = value;
            }
        }
        let Some(delivery) = entry.get("delivery") else {
            return Err(reject(format!(
                "assets.direct_file['{hash}'] has no delivery"
            )));
        };
        manifest.direct_files.insert(
            hash.clone(),
            DirectFileEntry {
                sha256: hash.clone(),
                size,
                delivery: parse_delivery(delivery, hash, Container::DirectFile)?,
            },
        );
    }
    Ok(())
}

fn reject_ambiguous_hashes(manifest: &Manifest) -> Result<()> {
    for hash in manifest.torrents.keys() {
        if manifest.direct_files.contains_key(hash) {
            return Err(reject(format!(
                "the hash '{hash}' is published in both assets.torrents and assets.direct_file"
            )));
        }
    }
    Ok(())
}

fn parse_nsci_reference(doc: &Map<String, Value>) -> Result<String> {
    let Some(value) = doc.get("nsci") else {
        return Err(reject(
            "the v0.12 manifest is missing the string field 'nsci'",
        ));
    };
    let Some(value) = value.as_str() else {
        return Err(reject(
            "the v0.12 manifest field 'nsci' is not a string (expected 'sha256:<64 hex>')",
        ));
    };
    if !value.starts_with("sha256:") {
        return Err(reject(format!(
            "nsci is '{value}', expected the prefix 'sha256:'"
        )));
    }
    let digest = &value[7..];
    if !is_lower_hex_hash(digest) {
        return Err(reject(format!(
            "nsci is '{value}', expected 'sha256:' followed by 64 lowercase hex characters"
        )));
    }
    Ok(value.to_string())
}

fn parse_v012_assets(doc: &Map<String, Value>, manifest: &mut Manifest) -> Result<()> {
    let Some(assets) = doc.get("assets").and_then(Value::as_object) else {
        return Err(reject(
            "the v0.12 manifest is missing the object field 'assets'",
        ));
    };
    let Some(torrents) = assets.get("torrents") else {
        return Err(reject(
            "the v0.12 manifest is missing the object field 'assets.torrents' (publish {} when it carries no torrents)",
        ));
    };
    parse_torrents_container(torrents, manifest)?;
    let Some(direct) = assets.get("direct_file") else {
        return Err(reject(
            "the v0.12 manifest is missing the object field 'assets.direct_file' (publish {} when it carries no raw files)",
        ));
    };
    parse_direct_file_container(direct, manifest)?;
    reject_ambiguous_hashes(manifest)?;
    Ok(())
}

fn parse_legacy_assets(doc: &Map<String, Value>, manifest: &mut Manifest) -> Result<()> {
    let Some(nsci) = doc.get("nsci") else {
        return Err(reject(
            "the legacy 'nscl' manifest is missing the object field 'nsci' (it publishes the NSFID mapping inline as nsci.raw_kv)",
        ));
    };
    let Some(nsci) = nsci.as_object() else {
        return Err(reject(
            "the legacy 'nscl' manifest field 'nsci' is not an object (a pre-v0.11 document publishes the mapping inline as nsci.raw_kv)",
        ));
    };
    let Some(raw_kv) = nsci.get("raw_kv") else {
        return Err(reject(
            "the legacy 'nscl' manifest is missing the object field 'nsci.raw_kv'",
        ));
    };
    manifest.raw_kv = parse_raw_kv(raw_kv, "nsci.raw_kv")?;

    if let Some(assets) = doc.get("assets") {
        let Some(assets) = assets.as_object() else {
            return Err(reject("the manifest field 'assets' is not an object"));
        };
        if let Some(torrents) = assets.get("torrents") {
            parse_torrents_container(torrents, manifest)?;
        }
        if let Some(direct) = assets.get("direct_file") {
            parse_direct_file_container(direct, manifest)?;
        }
        reject_ambiguous_hashes(manifest)?;
    }

    for (identifier, target) in &manifest.raw_kv {
        if !manifest.torrents.contains_key(target) && !manifest.direct_files.contains_key(target) {
            return Err(reject(format!(
                "nsci.raw_kv maps '{identifier}' to a hash that assets does not describe"
            )));
        }
    }
    Ok(())
}

impl Manifest {
    /// Expands `delivery.url` templates after the manifest has been verified.
    ///
    /// `provider_url` must be the original configured provider root, not a
    /// redirect target. A URL with an unknown/invalid placeholder or an
    /// expansion that is not an absolute `http(s)` URL without userinfo is
    /// dropped; the rest of the delivery is kept.
    pub fn expand_delivery_urls(&mut self, provider_url: &str) {
        let vars = UrlVars::new(provider_url, self.namespace_id.clone(), self.revision);
        for entry in self.torrents.values_mut() {
            expand_delivery(&mut entry.delivery, &vars);
        }
        for entry in self.direct_files.values_mut() {
            expand_delivery(&mut entry.delivery, &vars);
        }
    }
}

fn expand_delivery(delivery: &mut Delivery, vars: &UrlVars) {
    delivery.urls.retain_mut(|raw| {
        let Some(expanded) = expand_url_template(raw, vars) else {
            return false;
        };
        if !valid_delivery_url(&expanded) {
            return false;
        }
        *raw = expanded;
        true
    });
}

/// The v0.12 signature URL for a manifest: `<manifest_url>.<revision>.minisig`.
pub fn signature_url(manifest_url: &str, revision: i64) -> String {
    format!("{manifest_url}.{revision}.minisig")
}

fn skip_ws(bytes: &[u8], mut index: usize) -> usize {
    while index < bytes.len() && matches!(bytes[index], b' ' | b'\n' | b'\r' | b'\t') {
        index += 1;
    }
    index
}

/// Scans one JSON string token starting at `start` and returns its decoded
/// value and the index just past the closing quote.
fn scan_json_string(text: &str, start: usize) -> Result<(String, usize)> {
    let bytes = text.as_bytes();
    if bytes.get(start) != Some(&b'"') {
        return Err(reject("the manifest is not valid JSON"));
    }
    let mut index = start + 1;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => {
                index += 2;
            }
            b'"' => {
                let raw = &text[start..=index];
                let decoded: String = serde_json::from_str(raw)
                    .map_err(|error| reject(format!("the manifest is not valid JSON ({error})")))?;
                return Ok((decoded, index + 1));
            }
            _ => {
                index += 1;
            }
        }
    }
    Err(reject(
        "the manifest is not valid JSON (unterminated string)",
    ))
}

/// Skips one complete JSON value and returns the index just past it.
fn scan_json_value(text: &str, start: usize) -> Result<usize> {
    let bytes = text.as_bytes();
    let index = skip_ws(bytes, start);
    match bytes.get(index) {
        Some(b'"') => Ok(scan_json_string(text, index)?.1),
        Some(b'{') => {
            let mut index = skip_ws(bytes, index + 1);
            if bytes.get(index) == Some(&b'}') {
                return Ok(index + 1);
            }
            loop {
                index = skip_ws(bytes, index);
                let (_, next) = scan_json_string(text, index)?;
                index = skip_ws(bytes, next);
                if bytes.get(index) != Some(&b':') {
                    return Err(reject("the manifest is not valid JSON"));
                }
                index = skip_ws(bytes, scan_json_value(text, index + 1)?);
                match bytes.get(index) {
                    Some(b',') => {
                        index += 1;
                    }
                    Some(b'}') => return Ok(index + 1),
                    _ => return Err(reject("the manifest is not valid JSON")),
                }
            }
        }
        Some(b'[') => {
            let mut index = skip_ws(bytes, index + 1);
            if bytes.get(index) == Some(&b']') {
                return Ok(index + 1);
            }
            loop {
                index = skip_ws(bytes, scan_json_value(text, index)?);
                match bytes.get(index) {
                    Some(b',') => {
                        index += 1;
                    }
                    Some(b']') => return Ok(index + 1),
                    _ => return Err(reject("the manifest is not valid JSON")),
                }
            }
        }
        Some(_) => {
            let value_start = index;
            let mut end = index;
            while end < bytes.len()
                && !matches!(
                    bytes[end],
                    b' ' | b'\n' | b'\r' | b'\t' | b',' | b'}' | b']'
                )
            {
                end += 1;
            }
            if end == value_start {
                return Err(reject("the manifest is not valid JSON"));
            }
            Ok(end)
        }
        None => Err(reject("the manifest is not valid JSON")),
    }
}

/// Scans the top-level `revision` token, enforcing the v0.12 JSON integer
/// lexical form (non-negative, shortest decimal, no fraction/exponent).
fn scan_revision(text: &str, start: usize) -> Result<(i64, usize)> {
    let bytes = text.as_bytes();
    let index = skip_ws(bytes, start);
    match bytes.get(index) {
        Some(b'-') => {
            return Err(reject(
                "the manifest top-level 'revision' must be a non-negative JSON integer",
            ));
        }
        Some(byte) if byte.is_ascii_digit() => {}
        _ => {
            return Err(reject(
                "the manifest top-level 'revision' must be a JSON integer (no quotes, fraction or exponent)",
            ));
        }
    }
    let mut end = index;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    if end > index + 1 && bytes[index] == b'0' {
        return Err(reject(
            "the manifest top-level 'revision' must use the shortest decimal form (no leading zeros)",
        ));
    }
    if matches!(bytes.get(end), Some(b'.') | Some(b'e') | Some(b'E')) {
        return Err(reject(
            "the manifest top-level 'revision' must be a JSON integer (no fraction or exponent)",
        ));
    }
    let value: i64 = text[index..end]
        .parse()
        .map_err(|_| reject("the manifest top-level 'revision' is out of range"))?;
    Ok((value, end))
}

/// Reads the top-level `revision` from unverified manifest bytes without
/// trusting or fully parsing the document.
///
/// This is what lets a v0.12 client locate `latest.json.<revision>.minisig`
/// before signature verification. Missing, negative, quoted, fractional,
/// exponent or leading-zero revisions are rejected.
pub fn unverified_revision(json_text: &str) -> Result<i64> {
    let bytes = json_text.as_bytes();
    let mut index = skip_ws(bytes, 0);
    if bytes.get(index) != Some(&b'{') {
        return Err(reject("the manifest top level is not an object"));
    }
    index += 1;
    let mut revision = None;
    loop {
        index = skip_ws(bytes, index);
        match bytes.get(index) {
            Some(b'}') => break,
            Some(b'"') => {
                let (key, next) = scan_json_string(json_text, index)?;
                index = skip_ws(bytes, next);
                if bytes.get(index) != Some(&b':') {
                    return Err(reject("the manifest is not valid JSON"));
                }
                index += 1;
                if key == "revision" {
                    let (value, next) = scan_revision(json_text, index)?;
                    revision = Some(value);
                    index = next;
                } else {
                    index = scan_json_value(json_text, index)?;
                }
            }
            _ => return Err(reject("the manifest is not valid JSON")),
        }
        index = skip_ws(bytes, index);
        match bytes.get(index) {
            Some(b',') => index += 1,
            Some(b'}') => break,
            _ => return Err(reject("the manifest is not valid JSON")),
        }
    }
    revision.ok_or_else(|| reject("the manifest is missing the integer field 'revision'"))
}

/// Parses and validates a `latest.json` document.
pub fn parse_manifest(json_text: &str) -> Result<Manifest> {
    let lexical_revision = unverified_revision(json_text)?;
    let value = parse_json(json_text, "the manifest")?;
    let Some(doc) = value.as_object() else {
        return Err(reject("the top level is not an object"));
    };

    let mut manifest = Manifest::default();
    manifest.filetype = require_string(doc, "filetype", "the manifest")?;
    manifest.filetype = manifest.filetype.trim().to_string();
    match manifest.filetype.as_str() {
        FILETYPE_V012 => manifest.v012 = true,
        FILETYPE_LEGACY => manifest.v012 = false,
        other => {
            return Err(reject(format!(
                "filetype is '{other}', expected '{FILETYPE_V012}' or the legacy '{FILETYPE_LEGACY}'"
            )));
        }
    }

    manifest.namespace_id = require_string(doc, "namespace", "the manifest")?;
    manifest.namespace_id = manifest.namespace_id.trim().to_string();
    if manifest.namespace_id.is_empty() {
        return Err(reject("the 'namespace' field is empty"));
    }
    manifest.generated_by = require_string(doc, "generatedBy", "the manifest")?;
    manifest.generate_date = require_string(doc, "generateDate", "the manifest")?;

    let revision = read_integer(doc, "revision", "the manifest")?
        .ok_or_else(|| reject("the manifest is missing the integer field 'revision'"))?;
    if revision != lexical_revision {
        return Err(reject(
            "the manifest top-level 'revision' is inconsistent with its JSON value",
        ));
    }
    manifest.revision = revision;
    manifest.web_seed_mirrors = WebSeedMirrors::parse(doc.get("web_seed_mirrors"));

    if manifest.v012 {
        manifest.nsci = parse_nsci_reference(doc)?;
        parse_v012_assets(doc, &mut manifest)?;
    } else {
        parse_legacy_assets(doc, &mut manifest)?;
    }
    Ok(manifest)
}

/// Parses an `nsci` entry-index document. Its `sha256` is left empty so the
/// caller must fill it from the verified bytes.
pub fn parse_nsci_document(json_text: &str) -> Result<NsciDocument> {
    let value = parse_json(json_text, "the entry-index document")?;
    let Some(doc) = value.as_object() else {
        return Err(reject("the entry-index document is not an object"));
    };

    if let Some(filetype) = doc.get("filetype") {
        if !filetype.is_string() {
            return Err(reject(
                "the entry-index document field 'filetype' is not a string",
            ));
        }
    }

    let mut result = NsciDocument {
        sha256: String::new(),
        revision: -1,
        raw_kv: BTreeMap::new(),
    };
    if let Some(revision) = read_integer(doc, "revision", "the entry-index document")? {
        if revision < 0 {
            return Err(reject(
                "the entry-index document field 'revision' is negative",
            ));
        }
        result.revision = revision;
    }

    let Some(raw_kv) = doc.get("raw_kv") else {
        return Err(reject(
            "the entry-index document is missing the object field 'raw_kv'",
        ));
    };
    result.raw_kv = parse_raw_kv(raw_kv, "raw_kv")?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_hash(byte: char) -> String {
        std::iter::repeat_n(byte, 64).collect()
    }

    fn sample_manifest() -> String {
        let torrent = fixture_hash('a');
        let index = fixture_hash('b');
        format!(
            r#"{{
  "filetype": "nscl/v0.12",
  "namespace": "minecraft",
  "revision": 7,
  "generatedBy": "nodestone-test",
  "generateDate": "2026-01-01T00:00:00Z",
  "nsci": "sha256:{index}",
  "assets": {{
    "torrents": {{ "{torrent}": {{ "delivery": {{ "integrated": {{ "payload": "AAAA" }} }} }} }},
    "direct_file": {{ "{index}": {{ "size": 3, "delivery": {{ "integrated": {{ "payload": "AAAA" }} }} }} }}
  }}
}}"#
        )
    }

    fn v012_manifest(nsci: &str, torrents: &str, direct: &str) -> String {
        format!(
            r#"{{
  "filetype": "nscl/v0.12",
  "namespace": "minecraft",
  "revision": 7,
  "generatedBy": "nodestone-test",
  "generateDate": "2026-01-01T00:00:00Z",
  "nsci": "sha256:{nsci}",
  "assets": {{ "torrents": {torrents}, "direct_file": {direct} }}
}}"#
        )
    }

    #[test]
    fn parses_a_well_formed_document() {
        let manifest = parse_manifest(&sample_manifest()).unwrap();
        assert_eq!(manifest.filetype, "nscl/v0.12");
        assert!(manifest.v012);
        assert_eq!(manifest.namespace_id, "minecraft");
        assert_eq!(manifest.revision, 7);
        assert!(manifest.raw_kv.is_empty());
        assert_eq!(manifest.nsci, "sha256:".to_string() + &fixture_hash('b'));
        assert_eq!(manifest.torrents.len(), 1);
        let torrent = manifest.torrents.values().next().unwrap();
        assert_eq!(torrent.delivery.kind, DeliveryKind::Integrated);
        assert_eq!(torrent.delivery.integrated_type, "torrent");
        assert_eq!(torrent.delivery.payload, vec![0, 0, 0]);
        let direct = manifest.direct_files.values().next().unwrap();
        assert_eq!(direct.sha256, fixture_hash('b'));
        assert_eq!(direct.size, 3);
        assert_eq!(direct.delivery.integrated_type, "raw_file");
    }

    #[test]
    fn rejects_an_unknown_filetype_tag() {
        let text = sample_manifest().replace("nscl/v0.12", "nscl/v0.10");
        let error = parse_manifest(&text).unwrap_err();
        assert!(error
            .message
            .contains("expected 'nscl/v0.12' or the legacy 'nscl'"));
    }

    #[test]
    fn parses_a_legacy_document_with_inline_raw_kv() {
        let hash = fixture_hash('a');
        let text = format!(
            r#"{{
  "filetype": "nscl", "namespace": "minecraft", "revision": 4,
  "generatedBy": "nodestone-test", "generateDate": "2026-01-01T00:00:00Z",
  "nsci": {{ "raw_kv": {{ "url:AAAA": "{hash}" }} }},
  "assets": {{ "torrents": {{ "{hash}": {{ "delivery": {{ "url": ["https://example.com/a.torrent"] }} }} }} }}
}}"#
        );
        let manifest = parse_manifest(&text).unwrap();
        assert!(!manifest.v012);
        assert_eq!(manifest.filetype, "nscl");
        assert!(manifest.nsci.is_empty());
        assert_eq!(manifest.raw_kv.len(), 1);
        assert_eq!(manifest.torrents.len(), 1);
    }

    #[test]
    fn rejects_an_uppercase_hash() {
        let text = sample_manifest().replace(&fixture_hash('a'), &fixture_hash('A'));
        let error = parse_manifest(&text).unwrap_err();
        assert!(error.message.contains("lowercase hex"));
    }

    #[test]
    fn rejects_a_delivery_with_no_variant() {
        let hash = fixture_hash('c');
        let text = v012_manifest(
            &fixture_hash('b'),
            &format!(r#"{{ "{hash}": {{ "delivery": {{}} }} }}"#),
            "{}",
        );
        let error = parse_manifest(&text).unwrap_err();
        assert!(error.message.contains("none of integrated"));
    }

    #[test]
    fn rejects_an_integrated_delivery_combined_with_a_url() {
        let hash = fixture_hash('c');
        let text = v012_manifest(
            &fixture_hash('b'),
            &format!(
                r#"{{ "{hash}": {{ "delivery": {{ "integrated": {{ "payload": "AAAA" }}, "url": ["https://example.com/a.torrent"] }} }} }}"#
            ),
            "{}",
        );
        let error = parse_manifest(&text).unwrap_err();
        assert!(error.message.contains("combines 'integrated' with 'url'"));
    }

    #[test]
    fn rejects_an_integrated_type_that_disagrees_with_its_container() {
        let hash = fixture_hash('c');
        let text = v012_manifest(
            &fixture_hash('b'),
            "{}",
            &format!(
                r#"{{ "{hash}": {{ "delivery": {{ "integrated": {{ "type": "torrent", "payload": "AAAA" }} }} }} }}"#
            ),
        );
        let error = parse_manifest(&text).unwrap_err();
        assert!(error
            .message
            .contains("assets.direct_file publishes 'raw_file' payloads"));
    }

    #[test]
    fn prefers_url_over_magnetic_when_both_are_published() {
        let hash = fixture_hash('e');
        let text = v012_manifest(
            &fixture_hash('b'),
            &format!(
                r#"{{ "{hash}": {{ "delivery": {{ "url": ["https://example.com/a.torrent"], "magnetic": "magnet:?xt=urn:btmh:1220aa" }} }} }}"#
            ),
            "{}",
        );
        let manifest = parse_manifest(&text).unwrap();
        let delivery = &manifest.torrents.values().next().unwrap().delivery;
        assert_eq!(delivery.kind, DeliveryKind::Url);
        assert_eq!(delivery.urls.len(), 1);
        assert_eq!(delivery.magnet, "magnet:?xt=urn:btmh:1220aa");
    }

    #[test]
    fn rejects_a_missing_direct_file_container() {
        let text = format!(
            r#"{{
  "filetype": "nscl/v0.12", "namespace": "minecraft", "revision": 1,
  "generatedBy": "x", "generateDate": "2026-01-01T00:00:00Z",
  "nsci": "sha256:{}", "assets": {{ "torrents": {{}} }}
}}"#,
            fixture_hash('b')
        );
        let error = parse_manifest(&text).unwrap_err();
        assert!(error.message.contains("assets.direct_file"));
    }

    #[test]
    fn rejects_a_hash_published_in_both_containers() {
        let hash = fixture_hash('f');
        let text = v012_manifest(
            &fixture_hash('b'),
            &format!(
                r#"{{ "{hash}": {{ "delivery": {{ "integrated": {{ "payload": "AAAA" }} }} }} }}"#
            ),
            &format!(
                r#"{{ "{hash}": {{ "delivery": {{ "integrated": {{ "payload": "AAAA" }} }} }} }}"#
            ),
        );
        let error = parse_manifest(&text).unwrap_err();
        assert!(error.message.contains("published in both"));
    }

    #[test]
    fn rejects_an_nsci_without_the_algorithm_prefix() {
        let text = v012_manifest(&fixture_hash('b'), "{}", "{}").replace("sha256:", "");
        let error = parse_manifest(&text).unwrap_err();
        assert!(error.message.contains("expected the prefix 'sha256:'"));
    }

    #[test]
    fn rejects_a_dangling_raw_kv_entry() {
        let orphan = fixture_hash('b');
        let text = format!(
            r#"{{
  "filetype": "nscl", "namespace": "minecraft", "revision": 1,
  "generatedBy": "x", "generateDate": "2026-01-01T00:00:00Z",
  "nsci": {{ "raw_kv": {{ "url:AAAA": "{orphan}" }} }},
  "assets": {{ "torrents": {{}} }}
}}"#
        );
        let error = parse_manifest(&text).unwrap_err();
        assert!(error.message.contains("does not describe"));
    }

    #[test]
    fn parses_and_rejects_entry_index_documents() {
        let target = fixture_hash('a');
        let text = format!(r#"{{ "raw_kv": {{ "url:AAAA": "{target}" }} }}"#);
        let document = parse_nsci_document(&text).unwrap();
        assert_eq!(document.raw_kv.len(), 1);
        assert!(document.sha256.is_empty());
        assert_eq!(document.revision, -1);

        let text = format!(
            r#"{{ "filetype": "nscl/v0.12", "revision": 9, "raw_kv": {{ "sha256:{target}": "{target}" }} }}"#
        );
        let document = parse_nsci_document(&text).unwrap();
        assert_eq!(document.revision, 9);
        let error = parse_nsci_document("{}").unwrap_err();
        assert!(error.message.contains("missing the object field 'raw_kv'"));
        let error = parse_nsci_document(r#"{ "raw_kv": [] }"#).unwrap_err();
        assert!(error.message.contains("raw_kv is not an object"));
    }

    #[test]
    fn unverified_revision_enforces_the_integer_lexical_form() {
        assert_eq!(unverified_revision(r#"{"revision":0}"#).unwrap(), 0);
        assert_eq!(
            unverified_revision(r#"{ "x": {"revision": "nested"}, "revision" : 7 }"#).unwrap(),
            7
        );
        assert_eq!(
            unverified_revision(r#"{"revision": 1, "revision": 2}"#).unwrap(),
            2
        );
        for text in [
            r#"{"revision": -1}"#,
            r#"{"revision": 1.0}"#,
            r#"{"revision": 1e2}"#,
            r#"{"revision": 1E2}"#,
            r#"{"revision": "1"}"#,
            r#"{"revision": 01}"#,
            r#"{"revision": true}"#,
            r#"{"revision": null}"#,
            r#"{"revision": 18446744073709551616}"#,
            r#"{"x": 1}"#,
            r#"[]"#,
            r#"not json"#,
        ] {
            assert!(unverified_revision(text).is_err(), "{text}");
            assert!(parse_manifest(text).is_err(), "{text}");
        }
    }

    #[test]
    fn rejects_the_old_v011_filetype() {
        let text = sample_manifest().replace("nscl/v0.12", "nscl/v0.11");
        let error = parse_manifest(&text).unwrap_err();
        assert!(error.message.contains("expected 'nscl/v0.12'"));
    }

    #[test]
    fn requires_the_torrents_container_in_v012() {
        let index = fixture_hash('b');
        let text = format!(
            r#"{{
  "filetype": "nscl/v0.12", "namespace": "minecraft", "revision": 1,
  "generatedBy": "x", "generateDate": "2026-01-01T00:00:00Z",
  "nsci": "sha256:{index}", "assets": {{ "direct_file": {{}} }}
}}"#
        );
        let error = parse_manifest(&text).unwrap_err();
        assert!(error.message.contains("assets.torrents"));
    }

    #[test]
    fn ignores_invalid_direct_file_sizes() {
        for (bad, expected) in [
            ("-3", -1),
            ("\"3\"", -1),
            ("3.5", -1),
            ("null", -1),
            ("true", -1),
            ("0", 0),
        ] {
            let text = sample_manifest().replace("\"size\": 3", &format!("\"size\": {bad}"));
            let manifest = parse_manifest(&text).unwrap();
            assert_eq!(
                manifest.direct_files.values().next().unwrap().size,
                expected
            );
        }
    }

    #[test]
    fn parses_top_level_web_seed_mirrors() {
        let text = sample_manifest().replace(
            r#""assets": {"#,
            r#""web_seed_mirrors": {
    "libraries.minecraft.net": [{ "from": "com/", "to": ["https://mirror.example/maven"] }]
  },
  "assets": {"#,
        );
        let manifest = parse_manifest(&text).unwrap();
        let mounts = manifest
            .web_seed_mirrors
            .mounts("libraries.minecraft.net")
            .unwrap();
        assert_eq!(mounts[0].from, "com/");
        assert_eq!(mounts[0].to, vec!["https://mirror.example/maven"]);

        let text =
            sample_manifest().replace(r#""assets": {"#, r#""web_seed_mirrors": [], "assets": {"#);
        let manifest = parse_manifest(&text).unwrap();
        assert!(manifest.web_seed_mirrors.is_empty());
    }

    #[test]
    fn expands_delivery_urls_and_drops_unusable_entries() {
        let index = fixture_hash('b');
        let text = format!(
            r#"{{
  "filetype": "nscl/v0.12", "namespace": "minecraft", "revision": 7,
  "generatedBy": "x", "generateDate": "2026-01-01T00:00:00Z",
  "nsci": "sha256:{index}",
  "assets": {{
    "torrents": {{}},
    "direct_file": {{
      "{index}": {{
        "delivery": {{
          "url": [
            "${{PROVIDER_URL}}/t/${{NAMESPACE}}/${{REVISION}}",
            "${{MANIFEST_URL}}/m",
            "https://example.com/s?x=${{NAMESPACE}}&y=1",
            "https://example.com/${{NOPE}}",
            "https://example.com/${{lower}}",
            "https://example.com/$${{LITERAL}}",
            "https://user@example.com/x"
          ]
        }}
      }}
    }}
  }}
}}"#
        );
        let mut manifest = parse_manifest(&text).unwrap();
        manifest.expand_delivery_urls("https://compass.example/");
        let entry = manifest.direct_files.get(&index).unwrap();
        assert_eq!(
            entry.delivery.urls,
            vec![
                "https://compass.example/t/minecraft/7",
                "https://compass.example/v012/minecraft/m",
                "https://example.com/s?x=minecraft&y=1"
            ]
        );
    }

    #[test]
    fn derives_the_revision_signature_url() {
        assert_eq!(
            signature_url("https://compass.example/v012/minecraft/latest.json", 7),
            "https://compass.example/v012/minecraft/latest.json.7.minisig"
        );
    }
}
