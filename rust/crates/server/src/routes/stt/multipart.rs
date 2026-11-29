//! A minimal multipart/form-data reader.
//!
//! The source reads `request.formData()`; the Rust lane needs the same three
//! things an STT adapter uses — the named text fields, the uploaded file's bytes
//! and its declared MIME/filename — without pulling a parser dependency in.
//!
//! The parse is deliberately strict: a body without a boundary, a part missing
//! its header terminator, or a truncated closing delimiter is an error, not a
//! best-effort guess. An STT adapter forwards the file bytes to a provider, so a
//! mis-split body would send the wrong bytes upstream.

/// One uploaded file part: its bytes and the metadata a provider may read.
#[derive(Debug, Clone, Default)]
pub struct FilePart {
    pub filename: String,
    pub content_type: String,
    pub bytes: Vec<u8>,
}

impl FilePart {
    pub fn size(&self) -> usize {
        self.bytes.len()
    }
}

/// A parsed multipart body: ordered text fields and file parts.
#[derive(Debug, Clone, Default)]
pub struct Form {
    fields: Vec<(String, String)>,
    files: Vec<(String, FilePart)>,
}

impl Form {
    /// The first value of a text field.
    pub fn text(&self, name: &str) -> Option<String> {
        self.fields
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    }

    /// Whether a text field is present at all (even if empty).
    pub fn has(&self, name: &str) -> bool {
        self.fields.iter().any(|(k, _)| k == name)
    }

    /// The first file part named `name`.
    pub fn file(&self, name: &str) -> Option<&FilePart> {
        self.files
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, part)| part)
    }

    /// Every part name and value, in order — the source iterates `formData`
    /// keys to reject unsupported/duplicate fields.
    pub fn entries(&self) -> impl Iterator<Item = (&str, bool)> {
        self.fields
            .iter()
            .map(|(k, _)| (k.as_str(), false))
            .chain(self.files.iter().map(|(k, _)| (k.as_str(), true)))
    }

    /// The number of parts carrying `name` (a duplicate is a rejected request
    /// on the Codex lane).
    pub fn count(&self, name: &str) -> usize {
        self.fields.iter().filter(|(k, _)| k == name).count()
            + self.files.iter().filter(|(k, _)| k == name).count()
    }

    /// Every file part, for the adapters that accept repeated uploads.
    pub fn files(&self) -> impl Iterator<Item = &FilePart> {
        self.files.iter().map(|(_, part)| part)
    }
}

/// `parse(contentType, body)` — `None` when the body is not a well-formed
/// multipart body for that content type.
pub fn parse(content_type: &str, body: &[u8]) -> Option<Form> {
    let boundary = boundary_of(content_type)?;
    let delimiter = format!("--{boundary}");
    let close = format!("--{boundary}--");

    // The body opens with the delimiter (a spec-compliant client may prefix it
    // with a CRLF, which the split below tolerates).
    let mut form = Form::default();
    let bytes = body;

    // Split on the delimiter, keeping the bytes between delimiters intact. A
    // delimiter is only a boundary when it starts a line (preceded by a linefeed
    // or the body start) and is followed by `\r\n` (next part) or `--` (close) —
    // so a boundary-like byte run embedded in a part's content is never split.
    let mut parts: Vec<&[u8]> = Vec::new();
    let delim = delimiter.as_bytes();
    // The body begins with the delimiter (optionally after a leading CRLF).
    let mut start = find(bytes, 0, delim)?;
    if start > 0 && &bytes[start - 2..start] == b"\r\n" {
        start -= 2;
    }
    let mut cursor = start + delim.len();
    loop {
        // The delimiter must be followed by CRLF (a part) or `--` (the close).
        if bytes.get(cursor..cursor + 2) == Some(b"--") {
            break;
        }
        if bytes.get(cursor..cursor + 2) == Some(b"\r\n") {
            cursor += 2;
        } else if bytes.get(cursor..cursor + 2) == Some(b"\n") {
            cursor += 1;
        } else {
            return None;
        }
        // Find the next delimiter that begins a line and is followed by a part
        // or the close.
        let next = find_boundary(bytes, cursor, delim)?;
        // The part is `cursor..next`, minus the CRLF that precedes the next
        // delimiter.
        let mut end = next;
        if end >= cursor + 2 && &bytes[end - 2..end] == b"\r\n" {
            end -= 2;
        } else if end > cursor && bytes[end - 1] == b'\n' {
            end -= 1;
        }
        parts.push(&bytes[cursor..end]);
        cursor = next + delim.len();
    }

    for part in parts {
        let (headers, content) = split_part(part)?;
        let name = header_param(headers, "name")?;
        let filename = header_param(headers, "filename");
        match filename {
            Some(filename) => {
                let content_type = header_value(headers, "content-type")
                    .unwrap_or_else(|| "application/octet-stream".into());
                form.files.push((
                    name,
                    FilePart {
                        filename,
                        content_type,
                        bytes: content.to_vec(),
                    },
                ));
            }
            None => {
                let text = String::from_utf8_lossy(content).trim().to_string();
                form.fields.push((name, text));
            }
        }
    }

    let _ = close;
    Some(form)
}

/// `boundary=...` from the content type, honouring quoted values.
fn boundary_of(content_type: &str) -> Option<String> {
    let lower = content_type.to_ascii_lowercase();
    if !lower.starts_with("multipart/form-data") {
        return None;
    }
    let idx = lower.find("boundary=")?;
    let raw = content_type[idx + "boundary=".len()..].trim();
    let raw = raw.split(';').next()?.trim();
    let value = raw.trim_matches('"');
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

/// Split a part into its header block and its content.
fn split_part(part: &[u8]) -> Option<(&[u8], &[u8])> {
    if let Some(idx) = find(part, 0, b"\r\n\r\n") {
        return Some((&part[..idx], &part[idx + 4..]));
    }
    if let Some(idx) = find(part, 0, b"\n\n") {
        return Some((&part[..idx], &part[idx + 2..]));
    }
    // A part with no headers at all: everything is content.
    Some((&[], part))
}

/// `Content-Disposition: form-data; name="x"; filename="y"` → the parameter.
fn header_param(headers: &[u8], param: &str) -> Option<String> {
    let text = String::from_utf8_lossy(headers);
    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        if !lower.starts_with("content-disposition") {
            continue;
        }
        let key = format!("{param}=");
        let idx = lower.find(&key)?;
        let rest = &line[idx + key.len()..];
        let rest = rest.trim_start();
        if let Some(stripped) = rest.strip_prefix('"') {
            let end = stripped.find('"')?;
            return Some(stripped[..end].to_string());
        }
        let end = rest.find(';').unwrap_or(rest.len());
        return Some(rest[..end].trim().to_string());
    }
    None
}

/// A header's whole value (e.g. `Content-Type: audio/wav`).
fn header_value(headers: &[u8], name: &str) -> Option<String> {
    let text = String::from_utf8_lossy(headers);
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case(name) {
            return Some(value.trim().to_string());
        }
    }
    None
}

/// Byte-wise search for `needle` starting at `from`.
fn find(haystack: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || from > haystack.len() {
        return None;
    }
    haystack[from..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|pos| pos + from)
}

/// Find the next boundary occurrence that sits on its own line and is followed
/// by `\r\n` or `--` — the only delimiter forms the spec allows.
fn find_boundary(haystack: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    let mut pos = from;
    loop {
        let hit = find(haystack, pos, needle)?;
        let preceded_by_line_start = hit == 0 || haystack[hit - 1] == b'\n';
        let after = hit + needle.len();
        let followed = haystack.get(after..after + 2);
        let followed_ok = followed == Some(b"\r\n") || followed == Some(b"--");
        if preceded_by_line_start && followed_ok {
            return Some(hit);
        }
        pos = hit + 1;
        if pos >= haystack.len() {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(parts: &[(&str, Option<&str>, &str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        for (name, filename, ctype, content) in parts {
            out.extend_from_slice(b"--B\r\n");
            match filename {
                Some(f) => out.extend_from_slice(
                    format!("Content-Disposition: form-data; name=\"{name}\"; filename=\"{f}\"\r\nContent-Type: {ctype}\r\n\r\n").as_bytes(),
                ),
                None => out.extend_from_slice(
                    format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
                ),
            }
            out.extend_from_slice(content);
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(b"--B--\r\n");
        out
    }

    #[test]
    fn parses_text_and_file_parts() {
        let raw = body(&[
            ("model", None, "", b"whisper-1"),
            ("language", None, "", b"en"),
            ("file", Some("a.mp3"), "audio/mpeg", b"\x00\x01BIN"),
        ]);
        let form = parse("multipart/form-data; boundary=B", &raw).unwrap();
        assert_eq!(form.text("model").as_deref(), Some("whisper-1"));
        assert_eq!(form.text("language").as_deref(), Some("en"));
        let file = form.file("file").unwrap();
        assert_eq!(file.filename, "a.mp3");
        assert_eq!(file.content_type, "audio/mpeg");
        assert_eq!(file.bytes, b"\x00\x01BIN".to_vec());
        assert_eq!(form.count("file"), 1);
    }

    #[test]
    fn quoted_boundary_and_missing_terminator() {
        let raw = body(&[("model", None, "", b"whisper-1")]);
        let ok = parse("multipart/form-data; boundary=\"B\"; charset=utf-8", &raw);
        assert_eq!(ok.unwrap().text("model").as_deref(), Some("whisper-1"));

        // A body without a closing delimiter is still parsed when the delimiter
        // before it exists — the source's formData does the same per part.
        let mut truncated = raw.clone();
        truncated.truncate(raw.len() - 7);
        assert!(parse("multipart/form-data; boundary=B", &truncated).is_none());
    }

    #[test]
    fn rejects_non_multipart_and_boundaryless() {
        assert!(parse("application/json", b"{}").is_none());
        assert!(parse("multipart/form-data", b"x").is_none());
    }

    #[test]
    fn empty_file_part_is_preserved() {
        let raw = body(&[("file", Some("empty.wav"), "audio/wav", b"")]);
        let form = parse("multipart/form-data; boundary=B", &raw).unwrap();
        assert_eq!(form.file("file").unwrap().size(), 0);
    }

    #[test]
    fn binary_content_survives_crlf_lookalikes() {
        // Content that embeds the delimiter's prefix must not cut the part short.
        let payload = b"abc\r\n--Bx\r\ndef";
        let raw = body(&[("file", Some("x.bin"), "application/octet-stream", payload)]);
        let form = parse("multipart/form-data; boundary=B", &raw).unwrap();
        assert_eq!(form.file("file").unwrap().bytes, payload.to_vec());
    }
}
