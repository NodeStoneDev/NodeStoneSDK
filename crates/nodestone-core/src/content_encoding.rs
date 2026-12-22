//! Streaming `Content-Encoding` decoder for HTTP responses.
//!
//! Mirrors the legacy SDK's decoder semantics: `gzip`, `x-gzip` and
//! `deflate` are accepted, the latter sniffing between zlib-wrapped and raw
//! DEFLATE streams. Unknown encodings and malformed streams are rejected
//! before or while the body is consumed.

use flate2::{Decompress, FlushDecompress, Status};
use reqwest::header::{HeaderMap, CONTENT_ENCODING};

const GZIP_FEXTRA: u8 = 0x04;
const GZIP_FNAME: u8 = 0x08;
const GZIP_FCOMMENT: u8 = 0x10;
const GZIP_FHCRC: u8 = 0x02;
const GZIP_RESERVED: u8 = 0xE0;

pub(crate) struct ContentDecoder {
    stages: Vec<DecodeStage>,
    decoded_bytes: u64,
}

impl ContentDecoder {
    pub(crate) fn from_headers(headers: &HeaderMap) -> std::result::Result<Self, String> {
        let mut encodings = Vec::new();
        for value in headers.get_all(CONTENT_ENCODING) {
            let text = value.to_str().map_err(|_| {
                "the response carried an invalid Content-Encoding header".to_string()
            })?;
            encodings.extend(parse_content_encodings(text));
        }
        Self::from_encodings(&encodings)
    }

    pub(crate) fn from_encodings(encodings: &[String]) -> std::result::Result<Self, String> {
        let mut stages = Vec::new();
        for encoding in encodings {
            if encoding != "gzip" && encoding != "x-gzip" && encoding != "deflate" {
                return Err(format!(
                    "the server sent a {encoding}-encoded body, which this client never offered to decode"
                ));
            }
            stages.push(DecodeStage::new(encoding.clone()));
        }
        Ok(Self {
            stages,
            decoded_bytes: 0,
        })
    }

    pub(crate) fn active(&self) -> bool {
        !self.stages.is_empty()
    }

    pub(crate) fn push(
        &mut self,
        input: &[u8],
        out: &mut Vec<u8>,
    ) -> std::result::Result<(), String> {
        if input.is_empty() {
            return Ok(());
        }
        if self.stages.is_empty() {
            self.decoded_bytes = self.decoded_bytes.saturating_add(input.len() as u64);
            out.extend_from_slice(input);
            return Ok(());
        }
        let mut buffer = input.to_vec();
        for index in (0..self.stages.len()).rev() {
            let mut next = Vec::new();
            self.stages[index].feed(&buffer, &mut next)?;
            buffer = next;
        }
        self.decoded_bytes = self.decoded_bytes.saturating_add(buffer.len() as u64);
        out.extend_from_slice(&buffer);
        Ok(())
    }

    pub(crate) fn finish(&mut self, out: &mut Vec<u8>) -> std::result::Result<(), String> {
        if self.stages.is_empty() {
            return Ok(());
        }
        for index in (0..self.stages.len()).rev() {
            let mut produced = Vec::new();
            self.stages[index].finish(&mut produced)?;
            let mut buffer = produced;
            for lower in (0..index).rev() {
                let mut next = Vec::new();
                self.stages[lower].feed(&buffer, &mut next)?;
                buffer = next;
            }
            self.decoded_bytes = self.decoded_bytes.saturating_add(buffer.len() as u64);
            out.extend_from_slice(&buffer);
        }
        Ok(())
    }
}

pub(crate) fn parse_content_encodings(value: &str) -> Vec<String> {
    value
        .split(',')
        .filter_map(|part| {
            let token = part
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if token.is_empty() || token == "identity" {
                None
            } else {
                Some(token)
            }
        })
        .collect()
}

struct DecodeStage {
    name: String,
    kind: StageKind,
}

enum StageKind {
    Gzip(GzipStage),
    Deflate(DeflateStage),
}

impl DecodeStage {
    fn new(name: String) -> Self {
        let kind = if name == "deflate" {
            StageKind::Deflate(DeflateStage::new())
        } else {
            StageKind::Gzip(GzipStage::new())
        };
        Self { name, kind }
    }

    fn feed(&mut self, input: &[u8], out: &mut Vec<u8>) -> std::result::Result<(), String> {
        let Self { name, kind } = self;
        match kind {
            StageKind::Gzip(stage) => stage.feed(name, input, out),
            StageKind::Deflate(stage) => stage.feed(name, input, out),
        }
    }

    fn finish(&mut self, out: &mut Vec<u8>) -> std::result::Result<(), String> {
        let Self { name, kind } = self;
        match kind {
            StageKind::Gzip(stage) => stage.finish(name, out),
            StageKind::Deflate(stage) => stage.finish(name, out),
        }
    }
}

fn trailing_error(name: &str) -> String {
    format!("the response carried bytes after the end of its {name} stream")
}

fn ended_early_error(name: &str) -> String {
    format!("the {name}-encoded body ended before the stream did")
}

fn decode_error(name: &str, detail: impl std::fmt::Display) -> String {
    format!("cannot decode the {name}-encoded body: {detail}")
}

#[derive(PartialEq, Eq)]
enum GzipPhase {
    Fixed,
    ExtraLen,
    Extra(u16),
    Name,
    Comment,
    HeaderCrc,
    Body,
    Trailer,
    Ended,
}

struct GzipStage {
    phase: GzipPhase,
    inflater: Option<Decompress>,
    crc: crc32fast::Hasher,
    fixed: [u8; 10],
    fixed_len: usize,
    flags: u8,
    small: [u8; 2],
    small_len: usize,
    trailer: [u8; 8],
    trailer_len: usize,
    member_size: u64,
    touched: bool,
}

impl GzipStage {
    fn new() -> Self {
        Self {
            phase: GzipPhase::Fixed,
            inflater: None,
            crc: crc32fast::Hasher::new(),
            fixed: [0; 10],
            fixed_len: 0,
            flags: 0,
            small: [0; 2],
            small_len: 0,
            trailer: [0; 8],
            trailer_len: 0,
            member_size: 0,
            touched: false,
        }
    }

    fn phase_after_extra(&self) -> GzipPhase {
        if self.flags & GZIP_FNAME != 0 {
            GzipPhase::Name
        } else {
            self.phase_after_name()
        }
    }

    fn phase_after_name(&self) -> GzipPhase {
        if self.flags & GZIP_FCOMMENT != 0 {
            GzipPhase::Comment
        } else {
            self.phase_after_comment()
        }
    }

    fn phase_after_comment(&self) -> GzipPhase {
        if self.flags & GZIP_FHCRC != 0 {
            GzipPhase::HeaderCrc
        } else {
            GzipPhase::Body
        }
    }

    fn begin_body(&mut self) {
        self.inflater = Some(Decompress::new(false));
        self.crc = crc32fast::Hasher::new();
        self.member_size = 0;
        self.phase = GzipPhase::Body;
    }

    fn feed(
        &mut self,
        name: &str,
        input: &[u8],
        out: &mut Vec<u8>,
    ) -> std::result::Result<(), String> {
        self.touched = true;
        let mut index = 0usize;
        while index < input.len() && self.phase != GzipPhase::Ended {
            match self.phase {
                GzipPhase::Fixed => {
                    let byte = input[index];
                    index += 1;
                    self.fixed[self.fixed_len] = byte;
                    self.fixed_len += 1;
                    self.crc.update(&[byte]);
                    if self.fixed_len == 10 {
                        if self.fixed[0] != 0x1f
                            || self.fixed[1] != 0x8b
                            || self.fixed[2] != 8
                            || self.fixed[3] & GZIP_RESERVED != 0
                        {
                            return Err(decode_error(name, "invalid gzip header"));
                        }
                        self.flags = self.fixed[3];
                        if self.flags & GZIP_FEXTRA != 0 {
                            self.small_len = 0;
                            self.phase = GzipPhase::ExtraLen;
                        } else if self.flags & GZIP_FNAME != 0 {
                            self.phase = GzipPhase::Name;
                        } else if self.flags & GZIP_FCOMMENT != 0 {
                            self.phase = GzipPhase::Comment;
                        } else if self.flags & GZIP_FHCRC != 0 {
                            self.small_len = 0;
                            self.phase = GzipPhase::HeaderCrc;
                        } else {
                            self.begin_body();
                        }
                    }
                }
                GzipPhase::ExtraLen => {
                    let byte = input[index];
                    index += 1;
                    self.small[self.small_len] = byte;
                    self.small_len += 1;
                    self.crc.update(&[byte]);
                    if self.small_len == 2 {
                        let length = u16::from_le_bytes(self.small);
                        self.phase = if length == 0 {
                            self.phase_after_extra()
                        } else {
                            GzipPhase::Extra(length)
                        };
                        if self.phase == GzipPhase::Body {
                            self.begin_body();
                        } else if self.phase == GzipPhase::HeaderCrc {
                            self.small_len = 0;
                        }
                    }
                }
                GzipPhase::Extra(remaining) => {
                    let take = (remaining as usize).min(input.len() - index);
                    self.crc.update(&input[index..index + take]);
                    index += take;
                    let left = remaining - take as u16;
                    if left == 0 {
                        self.phase = self.phase_after_extra();
                        if self.phase == GzipPhase::Body {
                            self.begin_body();
                        } else if self.phase == GzipPhase::HeaderCrc {
                            self.small_len = 0;
                        }
                    } else {
                        self.phase = GzipPhase::Extra(left);
                    }
                }
                GzipPhase::Name => {
                    let rest = &input[index..];
                    if let Some(position) = rest.iter().position(|&byte| byte == 0) {
                        self.crc.update(&rest[..=position]);
                        index += position + 1;
                        self.phase = self.phase_after_name();
                        if self.phase == GzipPhase::Body {
                            self.begin_body();
                        } else if self.phase == GzipPhase::HeaderCrc {
                            self.small_len = 0;
                        }
                    } else {
                        self.crc.update(rest);
                        index = input.len();
                    }
                }
                GzipPhase::Comment => {
                    let rest = &input[index..];
                    if let Some(position) = rest.iter().position(|&byte| byte == 0) {
                        self.crc.update(&rest[..=position]);
                        index += position + 1;
                        self.phase = self.phase_after_comment();
                        if self.phase == GzipPhase::Body {
                            self.begin_body();
                        } else {
                            self.small_len = 0;
                        }
                    } else {
                        self.crc.update(rest);
                        index = input.len();
                    }
                }
                GzipPhase::HeaderCrc => {
                    let byte = input[index];
                    index += 1;
                    self.small[self.small_len] = byte;
                    self.small_len += 1;
                    if self.small_len == 2 {
                        let expected = u16::from_le_bytes(self.small);
                        let actual = (self.crc.clone().finalize() & 0xffff) as u16;
                        if expected != actual {
                            return Err(decode_error(name, "gzip header checksum mismatch"));
                        }
                        self.begin_body();
                    }
                }
                GzipPhase::Body => {
                    let (consumed, stream_end) = self.inflate_body(name, &input[index..], out)?;
                    index += consumed;
                    if stream_end {
                        self.inflater = None;
                        self.phase = GzipPhase::Trailer;
                    } else if index >= input.len() {
                        break;
                    } else {
                        return Err(decode_error(name, "no progress from inflater"));
                    }
                }
                GzipPhase::Trailer => {
                    let take = (8 - self.trailer_len).min(input.len() - index);
                    self.trailer[self.trailer_len..self.trailer_len + take]
                        .copy_from_slice(&input[index..index + take]);
                    self.trailer_len += take;
                    index += take;
                    if self.trailer_len == 8 {
                        let expected_crc = u32::from_le_bytes([
                            self.trailer[0],
                            self.trailer[1],
                            self.trailer[2],
                            self.trailer[3],
                        ]);
                        let expected_size = u32::from_le_bytes([
                            self.trailer[4],
                            self.trailer[5],
                            self.trailer[6],
                            self.trailer[7],
                        ]);
                        let actual_crc = self.crc.clone().finalize();
                        if actual_crc != expected_crc {
                            return Err(decode_error(name, "gzip checksum mismatch"));
                        }
                        if expected_size != self.member_size as u32 {
                            return Err(decode_error(name, "gzip length mismatch"));
                        }
                        self.phase = GzipPhase::Ended;
                        if index < input.len() {
                            return Err(trailing_error(name));
                        }
                    }
                }
                GzipPhase::Ended => {
                    return Err(trailing_error(name));
                }
            }
        }
        if self.phase == GzipPhase::Ended && index < input.len() {
            return Err(trailing_error(name));
        }
        Ok(())
    }

    fn inflate_body(
        &mut self,
        name: &str,
        data: &[u8],
        out: &mut Vec<u8>,
    ) -> std::result::Result<(usize, bool), String> {
        let Self {
            inflater,
            crc,
            member_size,
            ..
        } = self;
        let inflater = inflater
            .as_mut()
            .ok_or_else(|| decode_error(name, "missing gzip inflater"))?;
        let start_in = inflater.total_in();
        let mut scratch = [0u8; 32 * 1024];
        loop {
            let fed = (inflater.total_in() - start_in) as usize;
            if fed > data.len() {
                return Err(decode_error(name, "inflater over-consumed input"));
            }
            let remaining = &data[fed..];
            let before_in = inflater.total_in();
            let before_out = inflater.total_out();
            let result = inflater.decompress(remaining, &mut scratch, FlushDecompress::None);
            let used = (inflater.total_in() - before_in) as usize;
            let produced = (inflater.total_out() - before_out) as usize;
            if produced > 0 {
                let chunk = &scratch[..produced];
                crc.update(chunk);
                *member_size = member_size.wrapping_add(produced as u64);
                out.extend_from_slice(chunk);
            }
            let consumed = fed + used;
            match result {
                Ok(Status::StreamEnd) => return Ok((consumed, true)),
                Ok(Status::Ok) | Ok(Status::BufError) => {
                    if consumed == data.len() {
                        return Ok((consumed, false));
                    }
                    if used == 0 && produced == 0 {
                        return Err(decode_error(name, "no progress from inflater"));
                    }
                }
                Err(error) => return Err(decode_error(name, error)),
            }
        }
    }

    fn finish(&mut self, name: &str, out: &mut Vec<u8>) -> std::result::Result<(), String> {
        if self.phase == GzipPhase::Ended || !self.touched {
            return Ok(());
        }
        if self.phase == GzipPhase::Body {
            let (_, stream_end) = self.inflate_body(name, &[], out)?;
            if stream_end {
                self.inflater = None;
                self.phase = GzipPhase::Trailer;
            }
        }
        Err(ended_early_error(name))
    }
}

struct DeflateStage {
    inflater: Option<Decompress>,
    held: [u8; 2],
    held_len: usize,
    transferred: bool,
    ended: bool,
}

impl DeflateStage {
    fn new() -> Self {
        Self {
            inflater: None,
            held: [0; 2],
            held_len: 0,
            transferred: false,
            ended: false,
        }
    }

    fn feed(
        &mut self,
        name: &str,
        input: &[u8],
        out: &mut Vec<u8>,
    ) -> std::result::Result<(), String> {
        if self.ended {
            if input.is_empty() {
                return Ok(());
            }
            return Err(trailing_error(name));
        }
        let mut index = 0usize;
        if !self.transferred {
            while self.held_len < 2 && index < input.len() {
                self.held[self.held_len] = input[index];
                self.held_len += 1;
                index += 1;
            }
            if self.held_len < 2 && index >= input.len() {
                return Ok(());
            }
            let cmf = self.held[0];
            let flg = self.held[1];
            let zlib_wrapped = (cmf & 0x0f) == 8
                && (cmf >> 4) <= 7
                && (((cmf as u16) << 8) | flg as u16).is_multiple_of(31);
            self.inflater = Some(Decompress::new(zlib_wrapped));
            self.transferred = true;
            let header = self.held;
            let consumed = self.inflate_data(name, &header, out)?;
            if self.ended {
                if consumed != header.len() || index < input.len() {
                    return Err(trailing_error(name));
                }
                return Ok(());
            }
            if consumed != header.len() {
                return Err(decode_error(
                    name,
                    "inflater did not consume the deflate header",
                ));
            }
        }
        if index < input.len() {
            let consumed = self.inflate_data(name, &input[index..], out)?;
            index += consumed;
            if self.ended {
                if index < input.len() {
                    return Err(trailing_error(name));
                }
            } else if index < input.len() {
                return Err(decode_error(name, "no progress from inflater"));
            }
        }
        Ok(())
    }

    fn inflate_data(
        &mut self,
        name: &str,
        data: &[u8],
        out: &mut Vec<u8>,
    ) -> std::result::Result<usize, String> {
        let inflater = self
            .inflater
            .as_mut()
            .ok_or_else(|| decode_error(name, "missing deflate inflater"))?;
        let start_in = inflater.total_in();
        let mut scratch = [0u8; 32 * 1024];
        loop {
            let fed = (inflater.total_in() - start_in) as usize;
            if fed > data.len() {
                return Err(decode_error(name, "inflater over-consumed input"));
            }
            let remaining = &data[fed..];
            let before_in = inflater.total_in();
            let before_out = inflater.total_out();
            let result = inflater.decompress(remaining, &mut scratch, FlushDecompress::None);
            let used = (inflater.total_in() - before_in) as usize;
            let produced = (inflater.total_out() - before_out) as usize;
            if produced > 0 {
                out.extend_from_slice(&scratch[..produced]);
            }
            let consumed = fed + used;
            match result {
                Ok(Status::StreamEnd) => {
                    self.ended = true;
                    return Ok(consumed);
                }
                Ok(Status::Ok) | Ok(Status::BufError) => {
                    if consumed == data.len() {
                        return Ok(consumed);
                    }
                    if used == 0 && produced == 0 {
                        return Err(decode_error(name, "no progress from inflater"));
                    }
                }
                Err(error) => return Err(decode_error(name, error)),
            }
        }
    }

    fn finish(&mut self, name: &str, out: &mut Vec<u8>) -> std::result::Result<(), String> {
        if self.ended {
            return Ok(());
        }
        if self.inflater.is_none() {
            if self.held_len > 0 {
                return Err(format!(
                    "the {name}-encoded body is too short to be a stream"
                ));
            }
            return Ok(());
        }
        let inflater = self.inflater.as_mut().expect("inflater checked above");
        let mut scratch = [0u8; 32 * 1024];
        loop {
            let before_in = inflater.total_in();
            let before_out = inflater.total_out();
            let result = inflater.decompress(&[], &mut scratch, FlushDecompress::Finish);
            let produced = (inflater.total_out() - before_out) as usize;
            if produced > 0 {
                out.extend_from_slice(&scratch[..produced]);
            }
            match result {
                Ok(Status::StreamEnd) => {
                    self.ended = true;
                    return Ok(());
                }
                Ok(Status::Ok) | Ok(Status::BufError) => {
                    if (inflater.total_in() - before_in) == 0 && produced == 0 {
                        return Err(ended_early_error(name));
                    }
                }
                Err(error) => return Err(decode_error(name, error)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::{DeflateEncoder, GzEncoder, ZlibEncoder};
    use flate2::Compression;
    use std::io::Write;

    fn decode(encodings: &[&str], input: &[u8], chunk_size: usize) -> Result<Vec<u8>, String> {
        let owned: Vec<String> = encodings.iter().map(|value| value.to_string()).collect();
        let mut decoder = ContentDecoder::from_encodings(&owned)?;
        let mut out = Vec::new();
        for chunk in input.chunks(chunk_size.max(1)) {
            decoder.push(chunk, &mut out)?;
        }
        decoder.finish(&mut out)?;
        Ok(out)
    }

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    fn zlib(data: &[u8]) -> Vec<u8> {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    fn raw_deflate(data: &[u8]) -> Vec<u8> {
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn parses_comma_and_parameter_encodings() {
        assert_eq!(
            parse_content_encodings(" GZip ; q=1.0, identity, , deflate "),
            vec!["gzip".to_string(), "deflate".to_string()]
        );
    }

    #[test]
    fn decodes_gzip_chunked() {
        let payload = b"hello gzip world".repeat(500);
        let encoded = gzip(&payload);
        assert_eq!(decode(&["gzip"], &encoded, 13).unwrap(), payload);
    }

    #[test]
    fn rejects_gzip_checksum_and_trailing_bytes() {
        let payload = b"gzip payload".to_vec();
        let encoded = gzip(&payload);
        let mut bad = encoded.clone();
        let len = bad.len();
        bad[len - 5] ^= 0xff;
        assert!(decode(&["gzip"], &bad, 64)
            .unwrap_err()
            .contains("checksum"));
        let mut trailing = encoded.clone();
        trailing.extend_from_slice(b"x");
        assert!(decode(&["gzip"], &trailing, 64)
            .unwrap_err()
            .contains("bytes after the end"));
    }

    #[test]
    fn decodes_zlib_and_raw_deflate() {
        let payload = b"deflate payload".repeat(200);
        assert_eq!(decode(&["deflate"], &zlib(&payload), 7).unwrap(), payload);
        assert_eq!(
            decode(&["deflate"], &raw_deflate(&payload), 7).unwrap(),
            payload
        );
    }

    #[test]
    fn rejects_unknown_encoding() {
        assert!(ContentDecoder::from_encodings(&["br".to_string()])
            .err()
            .unwrap()
            .contains("br-encoded"));
        assert!(decode(&["deflate"], b"x", 1).is_err());
    }

    #[test]
    fn chains_encodings_in_header_order() {
        let payload = b"chained".repeat(100);
        let encoded = zlib(&gzip(&payload));
        assert_eq!(decode(&["gzip", "deflate"], &encoded, 11).unwrap(), payload);
    }
}
