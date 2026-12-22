//! BitTorrent v2 `.torrent` parsing for torrent inspection.
//!
//! This follows the semantics the old `TorrentEngine::inspect()` got from
//! libtorrent: the v2 info-hash is SHA-256 over the raw bencoded `info`
//! dictionary, file order matches libtorrent's `file_storage` including the
//! synthesised pad files, origin URLs are rebuilt from the raw `file tree`
//! paths, and NSFIDs are derived from those URLs.

use std::cmp::Ordering;

use sha2::{Digest, Sha256};

use crate::error::{Error, ErrorCode, ErrorPhase, Result};
use crate::protocol::url::{encode_path_segment, is_portable_segment, nsfid_from_url};
use crate::util::to_hex;

const MAX_DECODE_DEPTH: usize = 100;
const MAX_BENCODE_ITEMS: usize = 1_000_000;
const MAX_TORRENT_FILES: usize = 100_000;
const MAX_DIRECTORY_DEPTH: usize = 100;
const MIN_PIECE_LENGTH: i64 = 16 * 1024;
const MAX_PIECE_LENGTH: i64 = ((1 << 15) - 1) * 0x4000;
const MAX_NUM_PIECES: u64 = (1 << 30) - 1;
const MAX_FILE_SIZE: u64 = (1 << 44) - 0x4000;
const MAX_FILE_OFFSET: u64 = (1 << 48) - 1;
const DEFAULT_SCHEME: &str = "https";

fn invalid(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::TorrentInvalid, message).with_phase(ErrorPhase::Parse)
}

#[derive(Debug)]
enum Bencode<'a> {
    Int(i64),
    Bytes(&'a [u8]),
    List(Vec<Bencode<'a>>),
    Dict(Vec<DictEntry<'a>>),
}

#[derive(Debug)]
struct DictEntry<'a> {
    key: &'a [u8],
    value: Bencode<'a>,
    raw_value: &'a [u8],
}

impl<'a> Bencode<'a> {
    fn as_int(&self) -> Option<i64> {
        match self {
            Bencode::Int(value) => Some(*value),
            _ => None,
        }
    }

    fn as_dict(&self) -> Option<&[DictEntry<'a>]> {
        match self {
            Bencode::Dict(entries) => Some(entries),
            _ => None,
        }
    }
}

fn dict_get<'a, 'b>(entries: &'b [DictEntry<'a>], key: &[u8]) -> Option<&'b DictEntry<'a>> {
    entries
        .binary_search_by(|entry| entry.key.cmp(key))
        .ok()
        .map(|index| &entries[index])
}

struct Parser<'a> {
    input: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(input: &'a [u8]) -> Self {
        Self { input, pos: 0 }
    }

    fn parse_root(mut self) -> Result<Bencode<'a>> {
        let value = self.parse_value(0)?;
        if self.pos != self.input.len() {
            return Err(invalid("trailing bytes after the bencoded value"));
        }
        Ok(value)
    }

    fn parse_value(&mut self, depth: usize) -> Result<Bencode<'a>> {
        if depth > MAX_DECODE_DEPTH {
            return Err(invalid("bencoded data is nested too deeply"));
        }
        let Some(&tag) = self.input.get(self.pos) else {
            return Err(invalid("unexpected end of bencoded data"));
        };
        match tag {
            b'i' => self.parse_int(),
            b'l' => self.parse_list(depth),
            b'd' => self.parse_dict(depth),
            b'0'..=b'9' => self.parse_bytes().map(Bencode::Bytes),
            _ => Err(invalid(format!(
                "invalid bencode tag 0x{tag:02x} at byte {}",
                self.pos
            ))),
        }
    }

    fn parse_int(&mut self) -> Result<Bencode<'a>> {
        self.pos += 1;
        let start = self.pos;
        let relative_end = self.input[start..]
            .iter()
            .position(|&byte| byte == b'e')
            .ok_or_else(|| invalid("unterminated bencoded integer"))?;
        let text = std::str::from_utf8(&self.input[start..start + relative_end])
            .map_err(|_| invalid("bencoded integer is not ASCII"))?;
        let digits = text.strip_prefix('-').unwrap_or(text);
        if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(invalid("malformed bencoded integer"));
        }
        if digits.len() > 1 && digits.starts_with('0') {
            return Err(invalid("bencoded integer has a leading zero"));
        }
        if text == "-0" {
            return Err(invalid("bencoded integer negative zero"));
        }
        let value = text
            .parse::<i64>()
            .map_err(|_| invalid("bencoded integer is out of range"))?;
        self.pos = start + relative_end + 1;
        Ok(Bencode::Int(value))
    }

    fn parse_bytes(&mut self) -> Result<&'a [u8]> {
        let start = self.pos;
        let relative_end = self.input[start..]
            .iter()
            .position(|&byte| byte == b':')
            .ok_or_else(|| invalid("byte string has no length delimiter"))?;
        let length_text = std::str::from_utf8(&self.input[start..start + relative_end])
            .map_err(|_| invalid("byte string length is not ASCII"))?;
        if length_text.is_empty() || !length_text.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(invalid("malformed byte string length"));
        }
        if length_text.len() > 1 && length_text.starts_with('0') {
            return Err(invalid("byte string length has a leading zero"));
        }
        let length = length_text
            .parse::<usize>()
            .map_err(|_| invalid("byte string length is out of range"))?;
        let data_start = start + relative_end + 1;
        let end = data_start
            .checked_add(length)
            .ok_or_else(|| invalid("byte string length is out of range"))?;
        if end > self.input.len() {
            return Err(invalid("byte string extends past the end of the data"));
        }
        self.pos = end;
        Ok(&self.input[data_start..end])
    }

    fn parse_list(&mut self, depth: usize) -> Result<Bencode<'a>> {
        self.pos += 1;
        let mut items = Vec::new();
        loop {
            match self.input.get(self.pos) {
                None => return Err(invalid("unterminated bencoded list")),
                Some(b'e') => {
                    self.pos += 1;
                    return Ok(Bencode::List(items));
                }
                Some(_) => {
                    if items.len() >= MAX_BENCODE_ITEMS {
                        return Err(invalid("bencoded list has too many items"));
                    }
                    items.push(self.parse_value(depth + 1)?)
                }
            }
        }
    }

    fn parse_dict(&mut self, depth: usize) -> Result<Bencode<'a>> {
        self.pos += 1;
        let mut entries: Vec<DictEntry<'a>> = Vec::new();
        loop {
            match self.input.get(self.pos) {
                None => return Err(invalid("unterminated bencoded dictionary")),
                Some(b'e') => {
                    self.pos += 1;
                    return Ok(Bencode::Dict(entries));
                }
                Some(byte) if byte.is_ascii_digit() => {}
                Some(_) => return Err(invalid("bencoded dictionary key is not a byte string")),
            }
            let key = self.parse_bytes()?;
            if let Some(previous) = entries.last() {
                match previous.key.cmp(key) {
                    Ordering::Greater => {
                        return Err(invalid("bencoded dictionary keys are not sorted"))
                    }
                    Ordering::Equal => {
                        return Err(invalid("bencoded dictionary has a duplicate key"))
                    }
                    Ordering::Less => {}
                }
            }
            if entries.len() >= MAX_BENCODE_ITEMS {
                return Err(invalid("bencoded dictionary has too many entries"));
            }
            let raw_start = self.pos;
            let value = self.parse_value(depth + 1)?;
            let raw_value = &self.input[raw_start..self.pos];
            entries.push(DictEntry {
                key,
                value,
                raw_value,
            });
        }
    }
}

/// One file entry in libtorrent `file_storage` order.
///
/// Pad files synthesised by BitTorrent v2 appear as entries with `pad_file`
/// set, an empty `rel_path`, and no URLs; their `index` and `size` still count
/// towards `ParsedTorrent::total_size`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TorrentFileInfo {
    /// Index in libtorrent's `file_storage` (pad files consume an index).
    pub index: usize,
    /// Raw `<host>/<sub/path>` joined from the `file tree` segments.
    pub rel_path: String,
    pub size: u64,
    pub pad_file: bool,
    pub orig_urls: Vec<String>,
    pub nsfids: Vec<String>,
}

/// The subset of torrent metadata needed to inspect and seed a v2 torrent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedTorrent {
    pub name: String,
    /// Lowercase hex SHA-256 of the raw bencoded `info` dictionary.
    pub torrenthash: String,
    /// Total size of all entries, including synthesised pad files.
    pub total_size: u64,
    pub piece_length: u64,
    pub files: Vec<TorrentFileInfo>,
}

/// Parses a BitTorrent v2 `.torrent` file.
///
/// v1-only and hybrid torrents are rejected because only the v2 info-hash is
/// exposed; v1 hashing would require SHA-1, which this crate does not depend on.
pub fn parse_torrent(bytes: &[u8]) -> Result<ParsedTorrent> {
    let root = Parser::new(bytes).parse_root()?;
    let root_dict = root
        .as_dict()
        .ok_or_else(|| invalid("torrent root is not a dictionary"))?;
    let info_entry =
        dict_get(root_dict, b"info").ok_or_else(|| invalid("torrent has no info dictionary"))?;
    let info = info_entry
        .value
        .as_dict()
        .ok_or_else(|| invalid("torrent info entry is not a dictionary"))?;
    let torrenthash = to_hex(&Sha256::digest(info_entry.raw_value));

    let meta_version = match dict_get(info, b"meta version") {
        Some(entry) => entry
            .value
            .as_int()
            .ok_or_else(|| invalid("info meta version is not an integer"))?,
        None => 0,
    };
    if meta_version < 2 {
        return Err(invalid(format!(
            "torrent is not BitTorrent v2 (meta version {meta_version}); no v2 info-hash"
        )));
    }
    if meta_version > 2 {
        return Err(invalid(format!(
            "unsupported torrent meta version {meta_version}"
        )));
    }

    let piece_length = dict_get(info, b"piece length")
        .and_then(|entry| entry.value.as_int())
        .ok_or_else(|| invalid("info piece length is missing or not an integer"))?;
    if !(MIN_PIECE_LENGTH..=MAX_PIECE_LENGTH).contains(&piece_length)
        || (piece_length & (piece_length - 1)) != 0
    {
        return Err(invalid(format!(
            "unsupported torrent piece length {piece_length}"
        )));
    }
    let piece_length = piece_length as u64;

    let name = parse_name(info)?;
    let tree_entry = dict_get(info, b"file tree")
        .ok_or_else(|| invalid("v2 torrent is missing its file tree"))?;
    let tree = tree_entry
        .value
        .as_dict()
        .ok_or_else(|| invalid("info file tree is not a dictionary"))?;
    if tree.is_empty() {
        return Err(invalid("info file tree is empty"));
    }

    let mut raw_files: Vec<(Vec<Vec<u8>>, u64)> = Vec::new();
    let mut path: Vec<Vec<u8>> = Vec::new();
    collect_file_tree(tree, &mut path, piece_length, &mut raw_files)?;

    let schemes = parse_ns_schemes(info);
    let mut files: Vec<TorrentFileInfo> = Vec::new();
    let mut total_size: u64 = 0;

    for (raw_segments, size) in raw_files {
        if total_size > MAX_FILE_OFFSET - size {
            return Err(invalid("torrent content exceeds the maximum file offset"));
        }
        let index = files.len();
        let mut rel_path = String::new();
        let mut orig_urls = Vec::new();
        let mut nsfids = Vec::new();

        if raw_segments.len() >= 2 {
            let segments = raw_segments
                .iter()
                .map(|segment| {
                    String::from_utf8(segment.clone()).map_err(|_| {
                        invalid("file tree path contains bytes that are not valid UTF-8")
                    })
                })
                .collect::<Result<Vec<String>>>()?;
            rel_path = segments.join("/");
            let host = trim_ascii_whitespace(&segments[0]).to_ascii_lowercase();
            if !host.is_empty() {
                for scheme in &schemes {
                    let url = build_origin_url(scheme, &host, &segments);
                    let nsfid = nsfid_from_url(&url).map_err(|error| {
                        invalid(format!(
                            "torrent file path does not form a valid origin URL: {} ({url})",
                            error.message
                        ))
                    })?;
                    orig_urls.push(url);
                    nsfids.push(nsfid);
                }
            }
        }

        total_size += size;
        files.push(TorrentFileInfo {
            index,
            rel_path,
            size,
            pad_file: false,
            orig_urls,
            nsfids,
        });

        let remainder = total_size % piece_length;
        if remainder != 0 {
            let pad_size = piece_length - remainder;
            if total_size > MAX_FILE_OFFSET - pad_size {
                return Err(invalid("torrent content exceeds the maximum file offset"));
            }
            let pad_index = files.len();
            files.push(TorrentFileInfo {
                index: pad_index,
                rel_path: String::new(),
                size: pad_size,
                pad_file: true,
                orig_urls: Vec::new(),
                nsfids: Vec::new(),
            });
            total_size += pad_size;
        }
    }

    validate_file_paths(&files)?;

    Ok(ParsedTorrent {
        name,
        torrenthash,
        total_size,
        piece_length,
        files,
    })
}

fn parse_name(info: &[DictEntry<'_>]) -> Result<String> {
    for key in [&b"name.utf-8"[..], &b"name"[..]] {
        if let Some(entry) = dict_get(info, key) {
            if let Bencode::Bytes(raw) = &entry.value {
                if !raw.is_empty() {
                    let text = std::str::from_utf8(raw)
                        .map_err(|_| invalid("torrent name is not valid UTF-8"))?;
                    return Ok(text.to_string());
                }
            }
        }
    }
    Err(invalid("torrent has no name"))
}

fn collect_file_tree(
    entries: &[DictEntry<'_>],
    path: &mut Vec<Vec<u8>>,
    piece_length: u64,
    out: &mut Vec<(Vec<Vec<u8>>, u64)>,
) -> Result<()> {
    for entry in entries {
        if entry.key.is_empty() {
            return Err(invalid("file tree has an empty key outside a file leaf"));
        }
        let child = entry.value.as_dict().ok_or_else(|| {
            invalid(format!(
                "file tree entry {:?} is not a dictionary",
                String::from_utf8_lossy(entry.key)
            ))
        })?;
        path.push(entry.key.to_vec());
        if path.len() > MAX_DIRECTORY_DEPTH {
            return Err(invalid("file tree is nested too deeply"));
        }
        if child.len() == 1 && child[0].key.is_empty() {
            let attributes = child[0]
                .value
                .as_dict()
                .ok_or_else(|| invalid("file tree leaf metadata is not a dictionary"))?;
            let size = parse_leaf_size(attributes, piece_length)?;
            if out.len() >= MAX_TORRENT_FILES {
                return Err(invalid("torrent file count exceeds the limit"));
            }
            out.push((path.clone(), size));
        } else {
            collect_file_tree(child, path, piece_length, out)?;
        }
        path.pop();
    }
    Ok(())
}

fn parse_leaf_size(attributes: &[DictEntry<'_>], piece_length: u64) -> Result<u64> {
    let mut symlink = false;
    if let Some(attr) = dict_get(attributes, b"attr") {
        let Bencode::Bytes(bytes) = &attr.value else {
            return Err(invalid("file attr is not a byte string"));
        };
        if bytes.contains(&b'p') {
            return Err(invalid("file tree contains a pad file entry"));
        }
        symlink = bytes.contains(&b'l');
    }
    if symlink {
        return Ok(0);
    }

    let length = match dict_get(attributes, b"length") {
        Some(entry) => entry
            .value
            .as_int()
            .ok_or_else(|| invalid("file length is not an integer"))?,
        None => -1,
    };
    if length < 0 {
        return Err(invalid("file length is missing or negative"));
    }
    let size = length as u64;
    if size > MAX_FILE_SIZE || size / piece_length >= MAX_NUM_PIECES {
        return Err(invalid(format!(
            "file size {size} exceeds the torrent limits"
        )));
    }
    if size > 0 {
        let Some(root_entry) = dict_get(attributes, b"pieces root") else {
            return Err(invalid("v2 file has no pieces root"));
        };
        let Bencode::Bytes(root) = &root_entry.value else {
            return Err(invalid("pieces root is not a byte string"));
        };
        if root.len() != 32 {
            return Err(invalid("pieces root is not 32 bytes"));
        }
        if root.iter().all(|&byte| byte == 0) {
            return Err(invalid("pieces root is all zeroes"));
        }
    }
    Ok(size)
}

fn parse_ns_schemes(info: &[DictEntry<'_>]) -> Vec<String> {
    let mut schemes = Vec::new();
    if let Some(entry) = dict_get(info, b"ns-schemes") {
        if let Bencode::List(items) = &entry.value {
            for item in items {
                if let Bencode::Bytes(raw) = item {
                    let scheme = normalize_ns_scheme(raw);
                    if !schemes.iter().any(|existing| existing == &scheme) {
                        schemes.push(scheme);
                    }
                }
            }
        }
    }
    if schemes.is_empty() {
        schemes.push(DEFAULT_SCHEME.to_string());
    }
    schemes
}

fn normalize_ns_scheme(raw: &[u8]) -> String {
    let trim_byte = |byte: u8| matches!(byte, b' ' | b'\t' | b'\r' | b'\n' | 0x0b | 0x0c);
    let start = raw
        .iter()
        .position(|&byte| !trim_byte(byte))
        .unwrap_or(raw.len());
    let end = raw
        .iter()
        .rposition(|&byte| !trim_byte(byte))
        .map(|index| index + 1)
        .unwrap_or(start);
    let mut bytes = raw[start..end].to_ascii_lowercase();
    while matches!(bytes.last(), Some(b':' | b'/')) {
        bytes.pop();
    }
    if bytes == b"http" {
        "http".to_string()
    } else {
        DEFAULT_SCHEME.to_string()
    }
}

fn trim_ascii_whitespace(text: &str) -> &str {
    text.trim_matches(|character: char| {
        matches!(
            character,
            ' ' | '\t' | '\r' | '\n' | '\u{000b}' | '\u{000c}'
        )
    })
}

fn build_origin_url(scheme: &str, host: &str, segments: &[String]) -> String {
    let mut url = String::new();
    url.push_str(scheme);
    url.push_str("://");
    url.push_str(host);
    url.push('/');
    for (position, segment) in segments.iter().enumerate().skip(1) {
        if position > 1 {
            url.push('/');
        }
        url.push_str(&encode_path_segment(segment.as_bytes()));
    }
    url
}

fn validate_file_paths(files: &[TorrentFileInfo]) -> Result<()> {
    let mut seen = std::collections::BTreeMap::new();
    for file in files {
        if file.pad_file || file.rel_path.is_empty() {
            continue;
        }
        for segment in file.rel_path.split('/') {
            if !is_portable_segment(segment.as_bytes()) {
                return Err(invalid(format!(
                    "torrent contains a non-portable file path: {}",
                    file.rel_path
                )));
            }
        }
        let folded = file.rel_path.to_ascii_lowercase();
        if let Some(previous) = seen.get(&folded) {
            return Err(invalid(format!(
                "torrent contains case-colliding file paths: {previous} and {}",
                file.rel_path
            )));
        }
        seen.insert(folded, file.rel_path.as_str());
    }
    Ok(())
}
