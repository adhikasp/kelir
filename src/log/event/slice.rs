//! A large payload that stays in the log file: where its JSON is, how long it is, and its hash.
//!
//! A long session holds megabytes of tool results. The log on disk already has every one of them,
//! so memory keeps a slice (file, offset, length) and reads the bytes when they are needed: to
//! send a request, to spill, to show. The text in the file is exactly what `serde_json` would
//! write again, which is what lets a request copy it without decoding it.
use serde_json::Value;
use serde_json::value::RawValue;
use std::cell::RefCell;
use std::fs::File;
use std::io;
use std::path::Path;
use std::sync::Arc;

/// A JSON literal longer than this stays in the log.
pub const SLICE_MIN: usize = 512;

/// A log opened for reading at any offset.
#[derive(Debug)]
pub struct LogFile {
    file: File,
}

impl LogFile {
    pub fn open(path: &Path) -> io::Result<Self> {
        File::open(path).map(|file| Self { file })
    }

    pub fn size(&self) -> io::Result<u64> {
        self.file.metadata().map(|meta| meta.len())
    }

    #[cfg(unix)]
    pub fn read_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
        std::os::unix::fs::FileExt::read_at(&self.file, buffer, offset)
    }

    #[cfg(windows)]
    pub fn read_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
        std::os::windows::fs::FileExt::seek_read(&self.file, buffer, offset)
    }

    fn read_exact_at(&self, mut buffer: &mut [u8], mut offset: u64) -> io::Result<()> {
        while !buffer.is_empty() {
            match self.read_at(buffer, offset) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(read) => {
                    buffer = &mut buffer[read..];
                    offset += read as u64;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

/// One JSON literal in a log.
#[derive(Clone)]
pub struct LogSlice {
    file: Arc<LogFile>,
    offset: u64,
    raw_len: u32,
    /// For a string its decoded length; for any other value the length of its JSON once that JSON
    /// is itself escaped into a string, without the quotes.
    other_len: u32,
    hash: u64,
    string: bool,
}

impl std::fmt::Debug for LogSlice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LogSlice")
            .field("offset", &self.offset)
            .field("raw_len", &self.raw_len)
            .finish_non_exhaustive()
    }
}

/// Two slices are equal when their JSON is: the text is canonical, so its bytes decide.
impl PartialEq for LogSlice {
    fn eq(&self, other: &Self) -> bool {
        self.raw_len == other.raw_len && self.hash == other.hash && self.string == other.string
    }
}

impl LogSlice {
    pub fn is_string(&self) -> bool {
        self.string
    }

    /// The length of the literal in the log, quotes included.
    pub fn raw_len(&self) -> usize {
        self.raw_len as usize
    }

    /// The length of the text this payload is: a string's own, or any other value's JSON.
    pub fn text_len(&self) -> usize {
        if self.string {
            self.other_len as usize
        } else {
            self.raw_len as usize
        }
    }

    /// The length of [`LogSlice::text`] inside a JSON string, without the quotes.
    pub fn escaped_len(&self) -> usize {
        if self.string {
            self.raw_len as usize - 2
        } else {
            self.other_len as usize
        }
    }

    pub fn hash(&self) -> u64 {
        self.hash
    }

    /// The literal as the log has it. Fails when the file no longer holds what was read before.
    pub fn raw(&self) -> io::Result<Vec<u8>> {
        let mut raw = Vec::new();
        self.append_raw(&mut raw)?;
        Ok(raw)
    }

    fn append_raw(&self, out: &mut Vec<u8>) -> io::Result<()> {
        let start = out.len();
        out.resize(start + self.raw_len(), 0);
        self.file.read_exact_at(&mut out[start..], self.offset)?;
        if crate::util::hash64(&out[start..]) != self.hash {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the session log changed under a running session",
            ));
        }
        Ok(())
    }

    pub fn value(&self) -> io::Result<Value> {
        Ok(serde_json::from_slice(&self.raw()?)?)
    }

    /// The payload as text: a string's own text, or any other value's JSON.
    pub fn text(&self) -> io::Result<String> {
        let raw = self.raw()?;
        if self.string {
            Ok(serde_json::from_slice(&raw)?)
        } else {
            String::from_utf8(raw)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
        }
    }

    /// Append the bytes of [`LogSlice::text`] inside a JSON string, without the quotes.
    pub fn append_escaped(&self, out: &mut Vec<u8>) -> io::Result<()> {
        if !self.string {
            out.reserve(self.escaped_len());
            for byte in self.raw()? {
                if matches!(byte, b'"' | b'\\') {
                    out.push(b'\\');
                }
                out.push(byte);
            }
            return Ok(());
        }
        // The opening quote lands on the caller's last byte, which is then put back: that drops
        // the quote without moving the text.
        let start = out.len();
        let before = out.pop();
        self.append_raw(out)?;
        match before {
            Some(byte) => out[start - 1] = byte,
            None => drop(out.remove(0)),
        }
        out.pop();
        Ok(())
    }
}

/// The part of a log being decoded, so a payload can tell where in the file it lies.
struct Source {
    file: Arc<LogFile>,
    /// Address and length of the buffer, and the file offset of its first byte.
    start: usize,
    len: usize,
    offset: u64,
}

thread_local! {
    static SOURCE: RefCell<Option<Source>> = const { RefCell::new(None) };
}

/// Decode with payloads allowed to stay in `file`, whose bytes from `offset` on are `buffer`.
pub fn with_source<T>(
    file: &Arc<LogFile>,
    buffer: &[u8],
    offset: u64,
    decode: impl FnOnce() -> T,
) -> T {
    let source = Source {
        file: Arc::clone(file),
        start: buffer.as_ptr() as usize,
        len: buffer.len(),
        offset,
    };
    SOURCE.with(|cell| *cell.borrow_mut() = Some(source));
    let out = decode();
    SOURCE.with(|cell| *cell.borrow_mut() = None);
    out
}

/// Decode without a source, whatever the caller set: every payload is then held in memory.
pub fn without_source<T>(decode: impl FnOnce() -> T) -> T {
    let saved = SOURCE.with(|cell| cell.borrow_mut().take());
    let out = decode();
    SOURCE.with(|cell| *cell.borrow_mut() = saved);
    out
}

pub(super) fn has_source() -> bool {
    SOURCE.with(|cell| cell.borrow().is_some())
}

/// The slice for a literal of the log being decoded, when it is long enough and canonical.
pub(super) fn slice_of(raw: &RawValue) -> Option<LogSlice> {
    let text = raw.get();
    if text.len() <= SLICE_MIN {
        return None;
    }
    let raw_len = u32::try_from(text.len()).ok()?;
    let (string, other_len) = if text.starts_with('"') {
        (true, decoded_len(text.as_bytes())?)
    } else {
        let value: Value = serde_json::from_str(text).ok()?;
        let canonical = value.to_string();
        if canonical != text || super::payload::blob_ref(&value).is_some() {
            return None;
        }
        let quoted = text.bytes().filter(|byte| matches!(byte, b'"' | b'\\'));
        (false, text.len() + quoted.count())
    };
    SOURCE.with(|cell| {
        let source = cell.borrow();
        let source = source.as_ref()?;
        let at = (text.as_ptr() as usize).checked_sub(source.start)?;
        (at + text.len() <= source.len).then(|| LogSlice {
            file: Arc::clone(&source.file),
            offset: source.offset + at as u64,
            raw_len,
            other_len: u32::try_from(other_len).unwrap_or(u32::MAX),
            hash: crate::util::hash64(text.as_bytes()),
            string,
        })
    })
}

/// The decoded length of a quoted JSON string, or `None` when it holds an escape `serde_json`
/// would not have written (its bytes could then not be copied into a request).
fn decoded_len(raw: &[u8]) -> Option<usize> {
    let inner = &raw[1..raw.len() - 1];
    // Counting first keeps the common, escape-light text on a loop the compiler vectorises.
    let backslashes: usize = inner
        .chunks(255)
        .map(|chunk| {
            usize::from(
                chunk
                    .iter()
                    .map(|byte| u8::from(*byte == b'\\'))
                    .sum::<u8>(),
            )
        })
        .sum();
    if backslashes == 0 {
        return Some(inner.len());
    }
    let mut len = inner.len();
    let mut at = 0;
    while let Some(byte) = inner.get(at) {
        if *byte != b'\\' {
            at += 1;
            continue;
        }
        match inner.get(at + 1)? {
            b'"' | b'\\' | b'n' | b't' | b'r' | b'b' | b'f' => {
                len -= 1;
                at += 2;
            }
            b'u' => {
                let code = inner.get(at + 2..at + 6)?;
                if !canonical_control(code) {
                    return None;
                }
                len -= 5;
                at += 6;
            }
            _ => return None,
        }
    }
    Some(len)
}

/// Whether four hex digits are a control character `serde_json` writes as `\u00xx`: lower case,
/// and not one of those with a short escape.
fn canonical_control(code: &[u8]) -> bool {
    matches!(code, [b'0', b'0', b'0' | b'1', b'0'..=b'9' | b'a'..=b'f'])
        && !matches!(code, b"0008" | b"0009" | b"000a" | b"000c" | b"000d")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoded_length_matches_serde_for_everything_serde_writes() {
        let controls: String = (0u8..=0x7f).map(char::from).collect();
        for text in [
            "",
            "plain",
            "é 漢字 \u{2028}",
            "\\\\\"\n\t",
            controls.as_str(),
        ] {
            let raw = serde_json::to_string(text).unwrap();
            assert_eq!(decoded_len(raw.as_bytes()), Some(text.len()), "{raw}");
        }
    }

    #[test]
    fn a_string_serde_would_write_differently_is_not_sliced() {
        for raw in [
            r#""\/""#,
            r#""\u0041""#,
            r#""\u000a""#,
            r#""\u001F""#,
            r#""\ud83d\ude00""#,
        ] {
            assert_eq!(decoded_len(raw.as_bytes()), None, "{raw}");
        }
    }
}
