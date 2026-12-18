//! Minecraft version metadata parsing for `seedVersion` and extra verification.
//!
//! The document is the launcher's `versions/<id>/<id>.json` plus optionally the
//! asset index `assets/indexes/<id>.json`. Nothing here touches the network or
//! the store: it turns JSON into the file list a version consists of.

use serde_json::Value;

use crate::error::{Error, ErrorCode, ErrorPhase, Result};

const LIBRARIES_HOST: &str = "libraries.minecraft.net";
const RESOURCES_HOST: &str = "resources.download.minecraft.net";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetadataKind {
    Client,
    AssetIndex,
    Library,
    Native,
    Asset,
}

impl MetadataKind {
    pub fn as_str(self) -> &'static str {
        match self {
            MetadataKind::Client => "client",
            MetadataKind::AssetIndex => "asset_index",
            MetadataKind::Library => "library",
            MetadataKind::Native => "native",
            MetadataKind::Asset => "asset",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataFile {
    pub kind: MetadataKind,
    pub url: String,
    /// Posix path below the game directory; `assets/...` or `libraries/...`.
    pub path: String,
    pub sha1: Option<String>,
    pub sha256: Option<String>,
    pub size: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionMetadata {
    pub id: String,
    pub asset_index_url: String,
    pub files: Vec<MetadataFile>,
}

fn invalid(message: impl Into<String>) -> Error {
    Error::new(
        ErrorCode::InvalidArgument,
        format!("version metadata: {}", message.into()),
    )
    .with_phase(ErrorPhase::Parse)
}

fn host_os_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "osx"
    } else {
        "linux"
    }
}

fn host_os_arch() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "arm64"
    } else if cfg!(target_arch = "x86_64") {
        "x86_64"
    } else {
        "x86"
    }
}

fn ascii_lower(text: &str) -> String {
    text.to_ascii_lowercase()
}

fn is_hex_sha1(text: &str) -> bool {
    text.len() == 40 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn is_hex_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn read_download(node: &Value) -> Option<MetadataFile> {
    let object = node.as_object()?;
    let url = object.get("url").and_then(Value::as_str)?;
    if url.is_empty() {
        return None;
    }
    let sha1 = object
        .get("sha1")
        .and_then(Value::as_str)
        .map(ascii_lower)
        .filter(|text| is_hex_sha1(text));
    let sha256 = object
        .get("sha256")
        .and_then(Value::as_str)
        .map(ascii_lower)
        .filter(|text| is_hex_sha256(text));
    let size = object
        .get("size")
        .and_then(Value::as_i64)
        .filter(|value| *value >= 0)
        .unwrap_or(-1);
    Some(MetadataFile {
        kind: MetadataKind::Library,
        url: url.to_string(),
        path: String::new(),
        sha1,
        sha256,
        size,
    })
}

fn rules_allow(entry: &Value, os_name: &str, os_arch: &str) -> bool {
    let Some(rules) = entry.get("rules") else {
        return true;
    };
    let Some(rules) = rules.as_array() else {
        return true;
    };
    if rules.is_empty() {
        return true;
    }
    let mut allowed = false;
    for rule in rules {
        let Some(object) = rule.as_object() else {
            continue;
        };
        let mut matches = true;
        if let Some(os) = object.get("os").and_then(Value::as_object) {
            if let Some(name) = os.get("name").and_then(Value::as_str) {
                if ascii_lower(name) != os_name {
                    matches = false;
                }
            }
            if let Some(arch) = os.get("arch").and_then(Value::as_str) {
                let pattern = ascii_lower(arch);
                let expected_dollar = format!("^{os_arch}$");
                let expected = os_arch.to_string();
                if pattern != expected && pattern != expected_dollar {
                    matches = false;
                }
            }
            if os.get("version").and_then(Value::as_str).is_some() {
                // Java regex over os.version: not evaluated; the old SDK never
                // matched these either.
                matches = false;
            }
        }
        if let Some(features) = object.get("features").and_then(Value::as_object) {
            for wanted in features.values() {
                if wanted.as_bool() == Some(true) {
                    matches = false;
                }
            }
        }
        if !matches {
            continue;
        }
        let action = object
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("allow")
            .to_ascii_lowercase();
        allowed = action != "disallow" && action != "deny";
    }
    allowed
}

fn library_path(name: &str) -> Option<String> {
    let parts: Vec<&str> = name.split(':').collect();
    if parts.len() < 3 {
        return None;
    }
    let group = parts[0];
    let artifact = parts[1];
    let version = parts[2];
    let classifier = parts.get(3).copied().unwrap_or("");
    let mut path = String::new();
    for (index, segment) in group.split('.').enumerate() {
        if index > 0 {
            path.push('/');
        }
        path.push_str(segment);
    }
    path.push('/');
    path.push_str(artifact);
    path.push('/');
    path.push_str(version);
    path.push('/');
    path.push_str(artifact);
    path.push('-');
    path.push_str(version);
    if !classifier.is_empty() {
        path.push('-');
        path.push_str(classifier);
    }
    path.push_str(".jar");
    Some(path)
}

fn native_classifier(entry: &Value, os_name: &str, os_arch: &str) -> String {
    let Some(natives) = entry.get("natives").and_then(Value::as_object) else {
        return String::new();
    };
    let Some(classifier) = natives.get(os_name).and_then(Value::as_str) else {
        return String::new();
    };
    let mut out = classifier.to_string();
    for placeholder in ["${arch}", "${arch64}"] {
        if out.contains(placeholder) {
            out = out.replace(placeholder, os_arch);
        }
    }
    out
}

fn parse_for(text: &str, os_name: &str, os_arch: &str) -> Result<VersionMetadata> {
    let doc: Value =
        serde_json::from_str(text).map_err(|error| invalid(format!("not valid JSON ({error})")))?;
    let object = doc
        .as_object()
        .ok_or_else(|| invalid("the version document is not a JSON object"))?;
    let id = object
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if id.is_empty() {
        return Err(invalid("the version document has no \"id\""));
    }

    let mut metadata = VersionMetadata {
        id: id.clone(),
        asset_index_url: String::new(),
        files: Vec::new(),
    };

    if let Some(downloads) = object.get("downloads").and_then(Value::as_object) {
        if let Some(mut client) = read_download(downloads.get("client").unwrap_or(&Value::Null)) {
            client.kind = MetadataKind::Client;
            client.path = format!("versions/{id}/{id}.jar");
            metadata.files.push(client);
        }
        if let Some(mut assets) = read_download(downloads.get("assetIndex").unwrap_or(&Value::Null))
        {
            let index_id = downloads
                .get("assetIndex")
                .and_then(|value| value.get("id"))
                .and_then(Value::as_str)
                .unwrap_or(&id);
            metadata.asset_index_url = assets.url.clone();
            assets.kind = MetadataKind::AssetIndex;
            assets.path = format!("assets/indexes/{index_id}.json");
            metadata.files.push(assets);
        }
    }

    if let Some(libraries) = object.get("libraries").and_then(Value::as_array) {
        for entry in libraries {
            if !entry.is_object() || !rules_allow(entry, os_name, os_arch) {
                continue;
            }
            let name = entry.get("name").and_then(Value::as_str).unwrap_or("");
            let base = entry
                .get("url")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("https://{LIBRARIES_HOST}/"));
            let downloads = entry.get("downloads").and_then(Value::as_object);

            let mut have_artifact = false;
            if let Some(artifact_download) = downloads.and_then(|object| object.get("artifact")) {
                if let Some(mut artifact) = read_download(artifact_download) {
                    have_artifact = true;
                    let declared = artifact_download
                        .get("path")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let relative = if declared.is_empty() {
                        library_path(name).unwrap_or_default()
                    } else {
                        declared.to_string()
                    };
                    artifact.kind = MetadataKind::Library;
                    artifact.path = format!("libraries/{relative}");
                    if artifact.sha1.is_some() || artifact.sha256.is_some() || artifact.size >= 0 {
                        metadata.files.push(artifact);
                    }
                }
            }
            if !have_artifact {
                let Some(path) = library_path(name) else {
                    continue;
                };
                let mut base = base;
                if !base.is_empty() && !base.ends_with('/') {
                    base.push('/');
                }
                metadata.files.push(MetadataFile {
                    kind: MetadataKind::Library,
                    url: format!("{base}{path}"),
                    path: format!("libraries/{path}"),
                    sha1: None,
                    sha256: None,
                    size: -1,
                });
            }

            let classifier = native_classifier(entry, os_name, os_arch);
            if classifier.is_empty() {
                continue;
            }
            if let Some(native_download) = downloads
                .and_then(|object| object.get("classifiers"))
                .and_then(|value| value.get(&classifier))
            {
                if let Some(mut native) = read_download(native_download) {
                    let declared = native_download
                        .get("path")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let relative = if declared.is_empty() {
                        library_path(&format!("{name}:{classifier}")).unwrap_or_default()
                    } else {
                        declared.to_string()
                    };
                    native.kind = MetadataKind::Native;
                    native.path = format!("natives/{relative}");
                    metadata.files.push(native);
                }
            }
        }
    }

    Ok(metadata)
}

/// Parses a Minecraft version JSON for the platform this crate was built for.
pub fn parse_version_document(text: &str) -> Result<VersionMetadata> {
    parse_for(text, host_os_name(), host_os_arch())
}

/// Parses a version document selecting libraries and natives for an explicit
/// platform (used by tests to cover Windows, macOS and Linux deterministically).
pub fn parse_version_document_for(
    text: &str,
    os_name: &str,
    os_arch: &str,
) -> Result<VersionMetadata> {
    parse_for(text, os_name, os_arch)
}

/// Adds every asset object named by a Minecraft asset index. A malformed
/// index is returned as an error; callers that want to keep seeding with the
/// other files may ignore it (as `seedVersion` does).
pub fn apply_asset_index(metadata: &mut VersionMetadata, text: &str) -> Result<()> {
    let doc: Value = serde_json::from_str(text)
        .map_err(|error| invalid(format!("asset index is not valid JSON ({error})")))?;
    let object = doc
        .as_object()
        .ok_or_else(|| invalid("the asset index is not a JSON object"))?;
    let Some(objects) = object.get("objects") else {
        return Ok(());
    };
    let objects = objects
        .as_object()
        .ok_or_else(|| invalid("\"objects\" is not an object"))?;
    for value in objects.values() {
        let Some(entry) = value.as_object() else {
            continue;
        };
        let Some(hash) = entry.get("hash").and_then(Value::as_str).map(ascii_lower) else {
            continue;
        };
        if !is_hex_sha1(&hash) {
            continue;
        }
        let size = entry.get("size").and_then(Value::as_i64).unwrap_or(-1);
        metadata.files.push(MetadataFile {
            kind: MetadataKind::Asset,
            url: format!("https://{RESOURCES_HOST}/{}/{hash}", &hash[..2]),
            path: format!("assets/objects/{}/{hash}", &hash[..2]),
            sha1: Some(hash),
            sha256: None,
            size,
        });
    }
    Ok(())
}

/// The `host[:port]/path` spelling the torrent file tree uses for an origin
/// URL. Returns an empty string when the URL has no path.
pub fn url_relative_path(url: &str) -> String {
    let Ok(normalized) = crate::protocol::url::normalize_url(url) else {
        return String::new();
    };
    let Some(after_scheme) = normalized.split_once("://").map(|(_, rest)| rest) else {
        return String::new();
    };
    let (authority, path) = after_scheme.split_once('/').unwrap_or((after_scheme, ""));
    if path.is_empty() || authority.is_empty() {
        return String::new();
    }
    format!("{}/{}", authority.to_ascii_lowercase(), path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_client_libraries_and_natives_for_platform() {
        let text = r#"{
            "id":"1.20.4",
            "downloads":{
                "client":{"url":"https://piston-data.mojang.com/v1/objects/abc/client.jar","sha1":"0000000000000000000000000000000000000000","size":10},
                "assetIndex":{"id":"17","url":"https://piston-meta.mojang.com/v1/packages/idx.json","sha1":"1111111111111111111111111111111111111111","size":5}
            },
            "libraries":[
                {"name":"org.lwjgl:lwjgl:3.3.1","downloads":{"artifact":{"path":"org/lwjgl/lwjgl/3.3.1/lwjgl-3.3.1.jar","url":"https://libraries.minecraft.net/org/lwjgl/lwjgl/3.3.1/lwjgl-3.3.1.jar","sha1":"2222222222222222222222222222222222222222","size":100}}},
                {"name":"only.windows:thing:1.0","rules":[{"action":"allow","os":{"name":"windows"}}],"downloads":{"artifact":{"url":"https://libraries.minecraft.net/only/windows/thing/1.0/thing-1.0.jar","sha1":"3333333333333333333333333333333333333333"}}},
                {"name":"with.native:core:1.0","natives":{"windows":"natives-windows"},"downloads":{"classifiers":{"natives-windows":{"url":"https://libraries.minecraft.net/with/native/core/1.0/core-1.0-natives-windows.jar","sha1":"4444444444444444444444444444444444444444","size":7}}}},
                {"name":"old.lib:lib:0.1"}
            ]
        }"#;
        let metadata = parse_version_document_for(text, "windows", "x86_64").unwrap();
        assert_eq!(metadata.id, "1.20.4");
        assert_eq!(
            metadata.asset_index_url,
            "https://piston-meta.mojang.com/v1/packages/idx.json"
        );
        assert_eq!(metadata.files.len(), 7);
        let client = &metadata.files[0];
        assert_eq!(client.kind, MetadataKind::Client);
        assert_eq!(client.path, "versions/1.20.4/1.20.4.jar");
        assert_eq!(metadata.files[1].kind, MetadataKind::AssetIndex);
        assert_eq!(metadata.files[1].path, "assets/indexes/17.json");
        assert!(metadata.files.iter().any(|file| file.path
            == "natives/with/native/core/1.0/core-1.0-natives-windows.jar"
            && file.kind == MetadataKind::Native));
        assert!(metadata
            .files
            .iter()
            .any(|file| file.path == "libraries/old/lib/lib/0.1/lib-0.1.jar"
                && file.url == "https://libraries.minecraft.net/old/lib/lib/0.1/lib-0.1.jar"));

        let linux = parse_version_document_for(text, "linux", "x86_64").unwrap();
        assert!(!linux
            .files
            .iter()
            .any(|file| file.path.contains("only/windows") || file.kind == MetadataKind::Native));
    }

    #[test]
    fn applies_asset_index_and_skips_bad_hashes() {
        let mut metadata = VersionMetadata {
            id: "x".into(),
            asset_index_url: String::new(),
            files: Vec::new(),
        };
        apply_asset_index(&mut metadata, r#"{"objects":{"ab":{"hash":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA","size":12},"bad":{"hash":"nope"}}}"#).unwrap();
        assert_eq!(metadata.files.len(), 1);
        assert_eq!(
            metadata.files[0].path,
            "assets/objects/aa/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        );
        assert_eq!(metadata.files[0].kind, MetadataKind::Asset);
    }

    #[test]
    fn rejects_bad_documents() {
        assert_eq!(
            parse_version_document("{").unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        assert_eq!(
            parse_version_document("[]").unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        assert_eq!(
            parse_version_document("{}").unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        let mut metadata = VersionMetadata {
            id: "x".into(),
            asset_index_url: String::new(),
            files: Vec::new(),
        };
        assert!(apply_asset_index(&mut metadata, r#"{"objects":[]}"#).is_err());
    }

    #[test]
    fn derives_relative_path_from_url() {
        assert_eq!(
            url_relative_path("https://Libraries.Minecraft.Net:443/a/b.jar"),
            "libraries.minecraft.net/a/b.jar"
        );
        assert_eq!(url_relative_path("https://host:8443/x"), "host:8443/x");
        assert_eq!(url_relative_path("https://host/"), "");
    }
}
