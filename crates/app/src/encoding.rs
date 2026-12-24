//! Reading and writing text files in whatever encoding they are in.
//!
//! A file opens as UTF-8 when it is valid UTF-8 (the common case, checked
//! first). A byte-order mark picks UTF-8/UTF-16 explicitly. Anything else is
//! guessed with `chardetng` (the detector Firefox uses for legacy content),
//! so a Latin-1 or Shift-JIS file opens instead of failing. Files that look
//! like binary data are refused with a reason the UI can show. Saving writes
//! the text back in the encoding (and BOM) it was read with.

use std::path::Path;

use encoding_rs::{Encoding, UTF_16BE, UTF_16LE, UTF_8};

/// Files larger than this are not opened as text.
pub const MAX_TEXT_FILE_BYTES: u64 = 256 * 1024 * 1024;

/// How a file's bytes map to text.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct TextEncoding {
    pub encoding: &'static Encoding,
    /// Whether the file started with a byte-order mark (kept on save).
    pub bom: bool,
}

impl Default for TextEncoding {
    fn default() -> Self {
        Self { encoding: UTF_8, bom: false }
    }
}

impl TextEncoding {
    pub fn is_default(&self) -> bool {
        self.encoding == UTF_8 && !self.bom
    }

    /// Status-bar label, VS Code style ("UTF-8", "UTF-8 with BOM",
    /// "Windows 1252", "UTF-16 LE").
    pub fn label(&self) -> String {
        let base = label_for(self.encoding);
        if self.bom && self.encoding == UTF_8 { format!("{base} with BOM") } else { base }
    }
}

/// Human name for an encoding.
pub fn label_for(enc: &'static Encoding) -> String {
    if enc == UTF_8 {
        return "UTF-8".into();
    }
    if enc == UTF_16LE {
        return "UTF-16 LE".into();
    }
    if enc == UTF_16BE {
        return "UTF-16 BE".into();
    }
    let name = enc.name();
    if let Some(n) = name.strip_prefix("windows-") {
        return format!("Windows {n}");
    }
    if let Some(n) = name.strip_prefix("ISO-8859-") {
        return format!("ISO 8859-{n}");
    }
    name.to_string()
}

/// Encodings offered by "Reopen / Save with Encoding".
pub const CHOICES: &[&str] = &[
    "UTF-8",
    "UTF-8 with BOM",
    "UTF-16LE",
    "UTF-16BE",
    "windows-1252",
    "ISO-8859-1",
    "ISO-8859-2",
    "ISO-8859-15",
    "windows-1250",
    "windows-1251",
    "KOI8-R",
    "Shift_JIS",
    "EUC-JP",
    "GBK",
    "gb18030",
    "Big5",
    "EUC-KR",
    "macintosh",
];

/// Parse one of `CHOICES` (or any WHATWG label).
pub fn parse_choice(label: &str) -> Option<TextEncoding> {
    if label == "UTF-8 with BOM" {
        return Some(TextEncoding { encoding: UTF_8, bom: true });
    }
    let enc = Encoding::for_label(label.as_bytes())?;
    // UTF-16 files are written with a BOM so other tools can read them.
    let bom = enc == UTF_16LE || enc == UTF_16BE;
    Some(TextEncoding { encoding: enc, bom })
}

/// Why a file could not be opened as text.
#[derive(Debug)]
pub enum OpenError {
    NotFound,
    PermissionDenied,
    IsDirectory,
    TooLarge(u64),
    Binary,
    Io(std::io::Error),
}

impl OpenError {
    /// A sentence for a toast, naming the file.
    pub fn message(&self, name: &str) -> String {
        match self {
            OpenError::NotFound => format!("Can't open {name}: the file no longer exists."),
            OpenError::PermissionDenied => format!("Can't open {name}: permission denied."),
            OpenError::IsDirectory => format!("{name} is a folder."),
            OpenError::TooLarge(n) => {
                format!("{name} is too large to open ({} MB; the limit is {} MB).", n / (1024 * 1024), MAX_TEXT_FILE_BYTES / (1024 * 1024))
            }
            OpenError::Binary => format!("{name} is a binary file and can't be shown in the editor."),
            OpenError::Io(e) => format!("Can't open {name}: {e}"),
        }
    }
}

fn io_error(e: std::io::Error) -> OpenError {
    match e.kind() {
        std::io::ErrorKind::NotFound => OpenError::NotFound,
        std::io::ErrorKind::PermissionDenied => OpenError::PermissionDenied,
        std::io::ErrorKind::IsADirectory => OpenError::IsDirectory,
        _ => OpenError::Io(e),
    }
}

/// Read a text file. `forced` reopens with a specific encoding (no
/// detection, no binary check).
pub fn read_text_file(path: &Path, forced: Option<TextEncoding>) -> Result<(String, TextEncoding), OpenError> {
    let meta = std::fs::metadata(path).map_err(io_error)?;
    if meta.is_dir() {
        return Err(OpenError::IsDirectory);
    }
    if meta.len() > MAX_TEXT_FILE_BYTES {
        return Err(OpenError::TooLarge(meta.len()));
    }
    let bytes = std::fs::read(path).map_err(io_error)?;
    match forced {
        Some(enc) => Ok((decode_with(&bytes, enc), enc)),
        // Plain UTF-8 (nearly every file): take the bytes as the string
        // instead of copying them.
        None if Encoding::for_bom(&bytes).is_none() && sniff_utf16(&bytes).is_none() && !looks_binary(&bytes) => match String::from_utf8(bytes) {
            Ok(text) => Ok((text, TextEncoding::default())),
            Err(e) => decode(e.as_bytes()),
        },
        None => decode(&bytes),
    }
}

/// Decode bytes of unknown encoding.
pub fn decode(bytes: &[u8]) -> Result<(String, TextEncoding), OpenError> {
    if let Some((enc, bom_len)) = Encoding::for_bom(bytes) {
        let (text, _) = enc.decode_without_bom_handling(&bytes[bom_len..]);
        return Ok((text.into_owned(), TextEncoding { encoding: enc, bom: true }));
    }
    // UTF-16 without a BOM: mostly-ASCII text has a NUL in every other byte
    // (which is also valid UTF-8, so this goes first).
    if let Some(enc) = sniff_utf16(bytes) {
        let (text, _) = enc.decode_without_bom_handling(bytes);
        return Ok((text.into_owned(), TextEncoding { encoding: enc, bom: false }));
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        if looks_binary(bytes) {
            return Err(OpenError::Binary);
        }
        return Ok((s.to_string(), TextEncoding::default()));
    }
    if looks_binary(bytes) {
        return Err(OpenError::Binary);
    }
    let mut det = chardetng::EncodingDetector::new(chardetng::Iso2022JpDetection::Allow);
    det.feed(bytes, true);
    // Valid UTF-8 was ruled out above.
    let enc = det.guess(None, chardetng::Utf8Detection::Deny);
    let (text, _, _) = enc.decode(bytes);
    Ok((text.into_owned(), TextEncoding { encoding: enc, bom: false }))
}

fn decode_with(bytes: &[u8], enc: TextEncoding) -> String {
    // Drop a BOM that matches the requested encoding; keep everything else.
    let body = match Encoding::for_bom(bytes) {
        Some((e, n)) if e == enc.encoding => &bytes[n..],
        _ => bytes,
    };
    enc.encoding.decode_without_bom_handling(body).0.into_owned()
}

/// NUL bytes in the first 8 KB, or a high share of control characters, mean
/// binary (the same rule git and most editors use).
fn looks_binary(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(8192)];
    if head.contains(&0) {
        return true;
    }
    let controls = head.iter().filter(|&&b| b < 0x20 && !matches!(b, b'\n' | b'\r' | b'\t' | 0x0c | 0x1b | 0x08)).count();
    !head.is_empty() && controls * 10 > head.len()
}

fn sniff_utf16(bytes: &[u8]) -> Option<&'static Encoding> {
    let head = &bytes[..bytes.len().min(4096) & !1];
    if head.len() < 4 {
        return None;
    }
    let pairs = head.len() / 2;
    let even_nul = head.iter().step_by(2).filter(|&&b| b == 0).count();
    let odd_nul = head.iter().skip(1).step_by(2).filter(|&&b| b == 0).count();
    if odd_nul * 10 > pairs * 7 && even_nul * 20 < pairs {
        Some(UTF_16LE)
    } else if even_nul * 10 > pairs * 7 && odd_nul * 20 < pairs {
        Some(UTF_16BE)
    } else {
        None
    }
}

/// Bytes to write for `text` in `enc`. Characters the encoding can't hold
/// become `&#NNNN;` (encoding_rs' behaviour) — `can_encode` lets the caller
/// warn first.
pub fn encode(text: &str, enc: TextEncoding) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() + 3);
    if enc.encoding == UTF_16LE || enc.encoding == UTF_16BE {
        // encoding_rs only decodes UTF-16 (the Web never encodes it).
        let le = enc.encoding == UTF_16LE;
        if enc.bom {
            out.extend_from_slice(if le { &[0xFF, 0xFE] } else { &[0xFE, 0xFF] });
        }
        for u in text.encode_utf16() {
            out.extend_from_slice(&if le { u.to_le_bytes() } else { u.to_be_bytes() });
        }
        return out;
    }
    if enc.encoding == UTF_8 {
        if enc.bom {
            out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
        }
        out.extend_from_slice(text.as_bytes());
        return out;
    }
    let (bytes, _, _) = enc.encoding.encode(text);
    out.extend_from_slice(&bytes);
    out
}

/// Whether every character of `text` exists in `enc`.
pub fn can_encode(text: &str, enc: TextEncoding) -> bool {
    if enc.encoding == UTF_8 || enc.encoding == UTF_16LE || enc.encoding == UTF_16BE {
        return true;
    }
    !enc.encoding.encode(text).2
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_is_default() {
        let (t, e) = decode("héllo\n".as_bytes()).unwrap();
        assert_eq!(t, "héllo\n");
        assert!(e.is_default());
    }

    #[test]
    fn latin1_is_detected_and_round_trips() {
        let bytes = b"caf\xe9 cr\xe8me br\xfbl\xe9e, na\xefve fa\xe7ade\n".to_vec();
        let (t, e) = decode(&bytes).unwrap();
        assert_eq!(t, "café crème brûlée, naïve façade\n");
        assert_ne!(e.encoding, UTF_8);
        assert_eq!(encode(&t, e), bytes);
    }

    #[test]
    fn bom_utf8_and_utf16_round_trip() {
        let mut b = vec![0xEF, 0xBB, 0xBF];
        b.extend_from_slice(b"x = 1\n");
        let (t, e) = decode(&b).unwrap();
        assert_eq!(t, "x = 1\n");
        assert!(e.bom && e.encoding == UTF_8);
        assert_eq!(encode(&t, e), b);

        let mut b16 = vec![0xFF, 0xFE];
        for u in "añb\n".encode_utf16() {
            b16.extend_from_slice(&u.to_le_bytes());
        }
        let (t, e) = decode(&b16).unwrap();
        assert_eq!(t, "añb\n");
        assert_eq!(e.encoding, UTF_16LE);
        assert_eq!(encode(&t, e), b16);
    }

    #[test]
    fn utf16_without_bom_is_sniffed() {
        let mut b = Vec::new();
        for u in "hello world, this is text\n".encode_utf16() {
            b.extend_from_slice(&u.to_le_bytes());
        }
        let (t, e) = decode(&b).unwrap();
        assert_eq!(t, "hello world, this is text\n");
        assert_eq!(e.encoding, UTF_16LE);
    }

    #[test]
    fn binary_is_refused() {
        let b = [0x7f, b'E', b'L', b'F', 2, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3, 0, 0x3e, 0];
        assert!(matches!(decode(&b), Err(OpenError::Binary)));
        let png = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0x0d, b'I', b'H', b'D', b'R'];
        assert!(matches!(decode(&png), Err(OpenError::Binary)));
    }

    #[test]
    fn choices_parse() {
        for c in CHOICES {
            assert!(parse_choice(c).is_some(), "{c}");
        }
        assert_eq!(parse_choice("windows-1252").unwrap().encoding.name(), "windows-1252");
    }
}
