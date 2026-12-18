//! Pasted images become a file in the session's state dir plus a *pointer* in the prompt; the
//! bytes never ride in a message (design note TUI-v2 §5).
//! Why a pointer: image bytes in the prompt are paid for on **every** later request (both opencode
//! and Claude Code do that), and they would break the byte-stable cache prefix.
//! Instead the model decides whether to look, with `kelir view <path>`, which appends a `source`

use std::path::{Path, PathBuf};

/// What a paste that names an image file looks like after parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PastedImage {
    pub path: PathBuf,
}

pub const EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp"];

/// The most a paste may weigh (and the most a clipboard image may).
pub const MAX_BYTES: u64 = 10 * 1024 * 1024;
pub const MAX_PER_PROMPT: usize = 8;

/// Strip the wrappers a terminal, a shell or PowerShell puts around a dropped path, without
/// touching a path that only looks quoted.
pub fn clean(text: &str) -> String {
    let mut text = text.trim();
    // PowerShell's drag-and-drop prefix.
    if let Some(rest) = text.strip_prefix("& ") {
        text = rest.trim();
    }
    // One pair of matching quotes.
    for quote in ['"', '\''] {
        if text.len() >= 2 && text.starts_with(quote) && text.ends_with(quote) {
            text = &text[1..text.len() - 1];
            break;
        }
    }
    let mut text = text.trim().to_string();
    if let Some(rest) = text.strip_prefix("file://") {
        // `file:///C:/x` (an empty host) and `file://host/share/x` both keep
        // their slashes after the host.
        let rest = rest.strip_prefix("localhost/").unwrap_or(rest);
        // On Windows a URL path starts `/C:/…`; drop that first slash.
        let rest = match rest.strip_prefix('/') {
            Some(inner) if inner.as_bytes().get(1) == Some(&b':') => inner,
            _ => rest,
        };
        text = unescape_url(rest);
    }
    if text.contains("\\ ") {
        text = text.replace("\\ ", " ");
    }
    text.trim().to_string()
}

fn unescape_url(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let rest: String = chars.clone().take(2).collect();
        if let Ok(byte) = u8::from_str_radix(&rest, 16) {
            for _ in 0..2 {
                chars.next();
            }
            out.push(byte as char);
        } else {
            out.push(c);
        }
    }
    out
}

/// The file a paste names, when it is one image path and nothing else.
pub fn pasted_image(text: &str) -> Option<PastedImage> {
    let cleaned = clean(text);
    if cleaned.is_empty() {
        return None;
    }
    if cleaned.contains('\n') || cleaned.contains('\r') {
        return None;
    }
    let path = Path::new(&cleaned);
    if !extension_ok(path) || !path.is_file() {
        return None;
    }
    // The extension is a claim: a text file named `fake.png` is not an image, and a chip that promises one
    // is a chip the model cannot use (`N-chip`).
    match sniff(path) {
        Ok(Some(_)) => {}
        _ => return None,
    }
    Some(PastedImage {
        path: path.to_path_buf(),
    })
}

/// The path-shaped tail of `text`: the run of characters a dropped or typed path could be.
pub fn path_tail(text: &str) -> Option<String> {
    let text = text.trim_end();
    if text.is_empty() || text.chars().count() > MAX_PATH_CHARS {
        return None;
    }
    let last = text.chars().next_back()?;
    if last == '"' || last == '\'' {
        // A closed quote: the run starts at its opener.
        if let Some(open) = text[..text.len() - last.len_utf8()].rfind(last) {
            let quoted = &text[open..];
            return extension_ok_str(quoted).then(|| quoted.to_string());
        }
        return None;
    }
    let start = text
        .char_indices()
        .rev()
        .find(|(_, c)| c.is_whitespace())
        .map(|(index, c)| index + c.len_utf8())
        .unwrap_or(0);
    let word = &text[start..];
    // `& 'C:\a.png'` is PowerShell's drag form: the word is the quoted part.
    let word = word.strip_prefix("& ").unwrap_or(word);
    extension_ok_str(word).then(|| word.to_string())
}

/// The longest text [`path_tail`] considers: a path, not the paragraph someone
/// happened to be typing.
pub const MAX_PATH_CHARS: usize = 512;

/// Does this text end in an image extension? Cheap enough to run on every
/// candidate token before the file system is touched.
pub fn extension_ok_str(text: &str) -> bool {
    extension_ok(Path::new(text.trim_matches(['"', '\'', '&', ' '])))
}

fn extension_ok(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| {
            EXTENSIONS
                .iter()
                .any(|known| known.eq_ignore_ascii_case(extension))
        })
        .unwrap_or(false)
}

pub fn mime_of(path: &Path) -> &'static str {
    match sniff(path) {
        Ok(Some((format, _))) => mime_of_format(format),
        _ => mime_from_extension(path),
    }
}

/// The media type of a format [`sniff`] names (`png`, `jpg`, `gif`, `webp`).
pub fn mime_of_format(format: &str) -> &'static str {
    match format {
        "png" => "image/png",
        "jpg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => "application/octet-stream",
    }
}

/// The media type a file's extension claims: a fallback only, because the bytes
/// are the truth (`S3b`).
fn mime_from_extension(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        _ => "application/octet-stream",
    }
}

// ------------------------------------------------------------ audio and video

/// Audio extensions kept as a stored file with a note (never sent to the model).
pub const AUDIO_EXTENSIONS: &[&str] = &["mp3", "wav", "ogg", "oga", "m4a", "flac", "opus", "aac"];
/// Video extensions kept as a stored file with a note.
pub const VIDEO_EXTENSIONS: &[&str] = &["mp4", "mkv", "mov", "webm", "avi", "m4v"];
/// The most a stored audio or video file may be: it is copied, never read into
/// a request, so the limit is about the disk, not the prompt.
pub const MEDIA_MAX_BYTES: u64 = 256 * 1024 * 1024;
/// The `kind` of the `source` event that carries a media note.
pub const MEDIA_SOURCE_KIND: &str = "attachment-note";

/// `audio` or `video` when the file's extension says so.
pub fn media_kind(path: &Path) -> Option<&'static str> {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)?;
    if AUDIO_EXTENSIONS.contains(&extension.as_str()) {
        Some("audio")
    } else if VIDEO_EXTENSIONS.contains(&extension.as_str()) {
        Some("video")
    } else {
        None
    }
}

/// The note the model reads in place of the media: where it is and what it is
/// not. One short line, no bytes.
pub fn media_note(kind: &str, rel: &str, bytes: u64) -> String {
    format!(
        "{kind} file stored at {rel} ({}); its content is not in this conversation (no transcription yet). Use a tool on the file if you need it.",
        bytes_label(bytes)
    )
}

/// Copy an audio or video file into `<session>/attachments/` (streamed by the
/// OS, not read into memory) and return its path relative to the session dir.
pub fn save_media(session_dir: &Path, seq: u32, source: &Path) -> Result<String, String> {
    let extension = source
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let stem = source
        .file_stem()
        .and_then(|stem| stem.to_str())
        .map(sanitise)
        .filter(|stem| !stem.is_empty())
        .unwrap_or_else(|| "media".to_string());
    let name = format!("{seq}-{stem}.{extension}");
    let dir = dir(session_dir);
    std::fs::create_dir_all(&dir)
        .map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
    std::fs::copy(source, dir.join(&name))
        .map_err(|error| format!("cannot copy {}: {error}", source.display()))?;
    Ok(format!("attachments/{name}"))
}

/// `attachments/<seq>-<name>.png`: the name inside the session dir.
pub fn file_name(seq: u32, source: &Path) -> String {
    let extension = source
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .filter(|extension| EXTENSIONS.contains(&extension.as_str()))
        .unwrap_or_else(|| "png".to_string());
    let stem = source
        .file_stem()
        .and_then(|stem| stem.to_str())
        .map(sanitise)
        .filter(|stem| !stem.is_empty())
        .unwrap_or_else(|| "clipboard".to_string());
    format!("{seq}-{stem}.{extension}")
}

/// Every image path a message names, in the order they appear: what the `user` event's `attachments[]`
/// carries (the design note: the list holds the path while the text holds the pointer).
pub fn paths_in(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("[image: ") {
        let after = &rest[start + "[image: ".len()..];
        let Some(end) = after.find(']') else {
            break;
        };
        let inner = &after[..end];
        // The path is the first comma-separated field; older pointers carry it
        // alone.
        let path = inner.split(',').next().unwrap_or_default().trim();
        if !path.is_empty() && !out.iter().any(|seen| seen == path) {
            out.push(path.to_string());
        }
        rest = &after[end..];
    }
    out
}

/// The sequence number the session's next copy gets: one more than the highest `<n>-…` already in
/// `<session>/attachments/` (`1` for the first).
pub fn next_seq(session_dir: &Path) -> u32 {
    let dir = dir(session_dir);
    let highest = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            name.split('-').next()?.parse::<u32>().ok()
        })
        .max()
        .unwrap_or(0);
    highest.saturating_add(1)
}

fn sanitise(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .take(40)
        .collect()
}

/// `[image: attachments/1-clipboard.png, 1280x720, 312 KB]`: the pointer the prompt carries
/// instead of the bytes.
pub fn pointer(path_in_session: &str, size: Option<(u32, u32)>, bytes: u64) -> String {
    let mut parts = vec![path_in_session.to_string()];
    if let Some((width, height)) = size {
        parts.push(format!("{width}x{height}"));
    }
    parts.push(bytes_label(bytes));
    format!(
        "[image: {} — run: kelir view {path_in_session}]",
        parts.join(", ")
    )
}

/// The menu chip's label: `[image 1]`.
pub fn chip_label(seq: u32) -> String {
    format!("[image {seq}]")
}

/// Restore saved image chips for readers. Leave ordinary bracketed prose alone.
pub fn display_prompt(text: &str) -> String {
    replace_pointers(text, chip_label)
}

/// Keep the question in the title even when a pasted image fills the first line.
pub fn prompt_subject(text: &str) -> String {
    let subject = replace_pointers(text, |_| " ".into());
    if subject.trim().is_empty() && !text.trim().is_empty() {
        "Image".into()
    } else {
        subject
    }
}

fn replace_pointers(text: &str, label: impl Fn(u32) -> String) -> String {
    const PREFIX: &str = "[image: attachments/";
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once(PREFIX) {
        out.push_str(before);
        let end = after.find(['[', ']', '\n']).unwrap_or(after.len());
        let (body, suffix) = after.split_at(end);
        if let Some(tail) = suffix.strip_prefix(']')
            && let Some((number, file)) = body.split_once('-')
            && let Ok(seq) = number.parse::<u32>()
            && !file.is_empty()
        {
            out.push_str(&label(seq));
            rest = tail;
        } else {
            out.push_str(PREFIX);
            out.push_str(body);
            rest = suffix;
        }
    }
    out.push_str(rest);
    out
}

pub fn bytes_label(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// A file's own claim about itself: the format its signature names and the size
/// its header states.
pub type Identity = (&'static str, (u32, u32));

/// What a file's first bytes say it is: `Ok(Some(identity))` for a format kelir reads, `Ok(None)` when
/// the bytes are not one (an empty file, a text file with a `.png` name), `Err` when it cannot even be
pub fn sniff(path: &Path) -> Result<Option<Identity>, String> {
    use std::io::Read as _;
    let mut file = std::fs::File::open(path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    // Headers live in the first few hundred bytes (a JPEG walks its segments up to the SOF, so
    // it gets a generous window); never read a whole image just to identify it.
    let mut head = vec![0u8; SNIFF_BYTES];
    let mut filled = 0usize;
    while filled < head.len() {
        match file.read(&mut head[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
        }
    }
    head.truncate(filled);
    Ok(sniff_head(&head))
}

/// The format of some bytes, from their head alone. The clipboard has no path
/// for [`sniff`], and a saved image is checked before it is written.
pub fn sniff_head(head: &[u8]) -> Option<Identity> {
    let format = if head.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        "png"
    } else if head.starts_with(&[0xff, 0xd8]) {
        "jpg"
    } else if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        "gif"
    } else if head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WEBP") {
        "webp"
    } else {
        return None;
    };
    dimensions(head).map(|size| (format, size))
}

/// How much of a file [`sniff`] reads: enough for a JPEG's SOF segment, nowhere
/// near enough to matter for a 10 MB image.
pub const SNIFF_BYTES: usize = 64 * 1024;

/// The image's dimensions from its header, never decoding the pixels.
pub fn dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    png(bytes)
        .or_else(|| jpeg(bytes))
        .or_else(|| gif(bytes))
        .or_else(|| webp(bytes))
}

fn be32(bytes: &[u8], at: usize) -> Option<u32> {
    let slice = bytes.get(at..at + 4)?;
    Some(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn be16(bytes: &[u8], at: usize) -> Option<u16> {
    let slice = bytes.get(at..at + 2)?;
    Some(u16::from_be_bytes([slice[0], slice[1]]))
}

fn le24(bytes: &[u8], at: usize) -> Option<u32> {
    let slice = bytes.get(at..at + 3)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], 0]))
}

fn png(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.get(..8)? != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    // IHDR is the first chunk: length(4) type(4) width(4) height(4).
    if bytes.get(12..16)? != b"IHDR" {
        return None;
    }
    Some((be32(bytes, 16)?, be32(bytes, 20)?))
}

fn gif(bytes: &[u8]) -> Option<(u32, u32)> {
    let header = bytes.get(..6)?;
    if header != b"GIF87a" && header != b"GIF89a" {
        return None;
    }
    let width = be16(bytes, 6)? as u32;
    let height = be16(bytes, 8)? as u32;
    Some((width, height))
}

fn jpeg(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.get(..2)? != b"\xff\xd8" {
        return None;
    }
    let mut at = 2usize;
    while at + 3 < bytes.len() {
        if bytes[at] != 0xFF {
            at += 1;
            continue;
        }
        let marker = bytes[at + 1];
        // Standalone markers carry no length.
        if (0xD0..=0xD9).contains(&marker) || marker == 0x01 || marker == 0xFF {
            at += 2;
            continue;
        }
        let length = be16(bytes, at + 2)? as usize;
        // SOF0-SOF15 (except DHT/JPG/DAC, which are not frames).
        if (0xC0..=0xCF).contains(&marker) && marker != 0xC4 && marker != 0xC8 && marker != 0xCC {
            let height = be16(bytes, at + 5)? as u32;
            let width = be16(bytes, at + 7)? as u32;
            return Some((width, height));
        }
        at += 2 + length;
    }
    None
}

fn webp(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.get(..4)? != b"RIFF" || bytes.get(8..12)? != b"WEBP" {
        return None;
    }
    match bytes.get(12..16)? {
        b"VP8 " => {
            // The keyframe header: 3-byte frame tag, sync code, then 16-bit
            // width and height (14 bits each).
            if !crate::util::bounds::field_fits(bytes.len(), 23, 7)
                || bytes.get(23..26)? != b"\x9d\x01\x2a"
            {
                return None;
            }
            let width = u16::from_le_bytes([bytes[26], bytes[27]]) as u32 & 0x3fff;
            let height = u16::from_le_bytes([bytes[28], bytes[29]]) as u32 & 0x3fff;
            Some((width, height))
        }
        b"VP8L" => {
            // 0x2f, then 14-bit (width-1), 14-bit (height-1).
            if !crate::util::bounds::field_fits(bytes.len(), 20, 5) || bytes.get(20)? != &0x2f {
                return None;
            }
            let bits = u32::from_le_bytes([bytes[21], bytes[22], bytes[23], bytes[24]]);
            let width = (bits & 0x3fff) + 1;
            let height = ((bits >> 14) & 0x3fff) + 1;
            Some((width, height))
        }
        b"VP8X" => {
            let width = le24(bytes, 24)? + 1;
            let height = le24(bytes, 27)? + 1;
            Some((width, height))
        }
        _ => None,
    }
}

/// The directory a session's images live in: `<session>/attachments`.
pub fn dir(session_dir: &Path) -> PathBuf {
    session_dir.join("attachments")
}

/// One saved image: what the prompt points at, and what the chip stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    /// The per-prompt sequence number (1-based), also the chip's number.
    pub seq: u32,
    /// `attachments/1-clipboard.png`: relative to the session dir, which is what the prompt carries (never
    /// an absolute path: the model resolves it against the session dir, and the log stays free of host
    pub rel: String,
    pub pointer: String,
    pub bytes: u64,
    /// The bytes were already saved in this session (same content).
    pub deduped: bool,
}

/// Copy `source` into `<session>/attachments/` and describe the result.
pub fn save(
    session_dir: &Path,
    seq: u32,
    source: &Path,
    seen: &mut std::collections::HashMap<u64, String>,
) -> Result<Saved, String> {
    let bytes = std::fs::read(source)
        .map_err(|error| format!("cannot read {}: {error}", source.display()))?;
    let stem = source
        .file_stem()
        .and_then(|stem| stem.to_str())
        .map(sanitise)
        .filter(|stem| !stem.is_empty())
        .unwrap_or_else(|| "clipboard".to_string());
    let extension = source
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .filter(|extension| EXTENSIONS.contains(&extension.as_str()))
        .unwrap_or_else(|| "png".to_string());
    store(session_dir, seq, &bytes, &stem, &extension, seen)
}

/// Save the image bytes a clipboard read returned, named `clipboard`, under the
/// format their own header names (the bytes are the truth, never a claim).
pub fn save_clipboard(
    session_dir: &Path,
    seq: u32,
    bytes: &[u8],
    seen: &mut std::collections::HashMap<u64, String>,
) -> Result<Saved, String> {
    if bytes.is_empty() {
        return Err(no_clipboard_image().to_string());
    }
    let Some((format, _)) = sniff_head(bytes) else {
        return Err(no_clipboard_image().to_string());
    };
    store(session_dir, seq, bytes, "clipboard", format, seen)
}

fn store(
    session_dir: &Path,
    seq: u32,
    bytes: &[u8],
    stem: &str,
    extension: &str,
    seen: &mut std::collections::HashMap<u64, String>,
) -> Result<Saved, String> {
    let size = bytes.len() as u64;
    if size > MAX_BYTES {
        return Err(format!(
            "the image is {} (the limit is {})",
            bytes_label(size),
            bytes_label(MAX_BYTES)
        ));
    }
    let key = fingerprint(bytes);
    if let Some(rel) = seen.get(&key) {
        let dimensions = dimensions(bytes);
        return Ok(Saved {
            seq,
            rel: rel.clone(),
            pointer: pointer(rel, dimensions, size),
            bytes: size,
            deduped: true,
        });
    }
    let name = format!("{seq}-{stem}.{extension}");
    let rel = format!("attachments/{name}");
    let dir = dir(session_dir);
    std::fs::create_dir_all(&dir)
        .map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
    let target = dir.join(&name);
    std::fs::write(&target, bytes)
        .map_err(|error| format!("cannot write {}: {error}", target.display()))?;
    seen.insert(key, rel.clone());
    Ok(Saved {
        seq,
        rel: rel.clone(),
        pointer: pointer(&rel, dimensions(bytes), size),
        bytes: size,
        deduped: false,
    })
}

/// The one line a failed Ctrl-V shows when the clipboard holds no image.
pub fn no_clipboard_image() -> &'static str {
    #[cfg(target_os = "linux")]
    return "no image on the clipboard (or no wl-paste/xclip)";
    #[cfg(target_os = "macos")]
    return "no image on the clipboard (or no pngpaste)";
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    return "no image on the clipboard (copying one is not supported here)";
}

/// Read the image on the system clipboard, if there is one.
///
/// No dependency and no clipboard ownership of our own: Wayland's `wl-paste`,
/// X11's `xclip` and macOS's `pngpaste` are the tools a session already has,
/// and each is asked for PNG and bounded (a clipboard owner that never answers
/// must not hang the UI). The bytes are checked by their header before they are
/// saved.
pub fn clipboard_image() -> Result<Vec<u8>, String> {
    #[cfg(target_os = "linux")]
    {
        // Wayland first: on an X11 session `wl-paste` fails at once (no
        // compositor to ask), so trying it costs one failed spawn, and on a
        // session with both (XWayland) the seat's clipboard is the Wayland one.
        let attempts: [(&str, &[&str]); 2] = [
            ("wl-paste", &["--type", "image/png"]),
            (
                "xclip",
                &["-selection", "clipboard", "-t", "image/png", "-o"],
            ),
        ];
        for (program, args) in attempts {
            if let Some(bytes) = run_bounded(program, args) {
                return Ok(bytes);
            }
        }
    }
    #[cfg(target_os = "macos")]
    if let Some(bytes) = run_bounded("pngpaste", &["-"]) {
        return Ok(bytes);
    }
    Err(no_clipboard_image().to_string())
}

/// Run a clipboard reader, keeping its stdout, for at most [`CLIPBOARD_TIMEOUT`].
/// `None` means: not installed, no image, a failure, or too slow.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn run_bounded(program: &str, args: &[&str]) -> Option<Vec<u8>> {
    // The reader prints an image, never a credential: the scrubbed allow-list, plus the display
    // it has to reach (a clipboard read with no `DISPLAY` finds no clipboard).
    let spec = crate::sys::runner::Spec {
        env: crate::sys::runner::Env::Scrubbed {
            extra: crate::sys::runner::display_env(),
        },
        timeout: Some(CLIPBOARD_TIMEOUT),
        // Exactly the size a paste may weigh: one byte more and the read is refused, not stored.
        output_cap: MAX_BYTES as usize,
        ..crate::sys::runner::Spec::new(program, args.iter().map(ToString::to_string))
    };
    let finished = crate::sys::runner::run_blocking(&spec).ok()?;
    let ok = finished.status.is_some_and(|status| status.success());
    (ok && !finished.stdout_over && !finished.stdout.is_empty()).then_some(finished.stdout)
}

/// How long a clipboard reader may take before it is killed.
pub const CLIPBOARD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// A 64-bit content fingerprint (FNV-1a): enough to notice the same image
/// pasted twice, and one dependency less than a real hash.
pub fn fingerprint(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x1000_0000_01b3);
    }
    hash
}

/// `kelir view`'s path resolution: a path that starts with `attachments/` resolves against the session
/// dir first (that is what the prompt carries), then the cwd; anything else is taken from the cwd.
pub fn resolve(session_dir: &Path, cwd: &Path, named: &str) -> PathBuf {
    let cleaned = clean(named);
    let path = Path::new(&cleaned);
    if path.is_absolute() {
        return path.to_path_buf();
    }
    let in_session = session_dir.join(path);
    if cleaned.starts_with("attachments") && in_session.is_file() {
        return in_session;
    }
    let in_cwd = cwd.join(path);
    if in_cwd.is_file() {
        return in_cwd;
    }
    in_session
}

/// `data:image/png;base64,…`: the `image_url` an OpenAI-compatible request
/// carries.
pub fn data_url(mime: &str, bytes: &[u8]) -> String {
    format!("data:{mime};base64,{}", base64(bytes))
}

/// Standard base64 with padding, which is what the providers accept. Twenty
/// lines instead of a dependency (the binary budget is a feature).
pub fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let word = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[(word >> 18) as usize & 63] as char);
        out.push(ALPHABET[(word >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(word >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[word as usize & 63] as char
        } else {
            '='
        });
    }
    out
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verus_hunt_truncated_webp_returns_no_dimensions() {
        let mut prefix = [0; 26];
        prefix[..4].copy_from_slice(b"RIFF");
        prefix[8..16].copy_from_slice(b"WEBPVP8 ");
        prefix[23..26].copy_from_slice(b"\x9d\x01\x2a");
        assert_eq!(webp(&prefix), None);
        prefix[12..16].copy_from_slice(b"VP8L");
        prefix[20] = 0x2f;
        assert_eq!(webp(&prefix[..23]), None);
    }

    fn png_bytes(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.extend_from_slice(&13u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
        bytes
    }

    fn gif_bytes(width: u16, height: u16) -> Vec<u8> {
        let mut bytes = b"GIF89a".to_vec();
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&[0, 0, 0]);
        bytes
    }

    fn jpeg_bytes(width: u16, height: u16) -> Vec<u8> {
        let mut bytes = b"\xff\xd8".to_vec();
        // An APP0 segment first, so the scanner has to walk past it.
        bytes.extend_from_slice(b"\xff\xe0\x00\x10JFIF\x00\x01\x01\x00\x00\x01\x00\x01\x00\x00");
        // SOF0: length 17, precision 8, height, width, 3 components.
        bytes.extend_from_slice(b"\xff\xc0\x00\x11\x08");
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&[3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
        bytes
    }

    fn webp_vp8x(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = b"RIFF".to_vec();
        bytes.extend_from_slice(&30u32.to_le_bytes());
        bytes.extend_from_slice(b"WEBPVP8X");
        bytes.extend_from_slice(&10u32.to_le_bytes());
        bytes.extend_from_slice(&[0, 0, 0, 0]);
        let w = (width - 1).to_le_bytes();
        let h = (height - 1).to_le_bytes();
        bytes.extend_from_slice(&w[..3]);
        bytes.extend_from_slice(&h[..3]);
        bytes
    }

    #[test]
    fn session_copies_are_numbered_in_sequence() {
        let session = tempfile::tempdir().unwrap();
        assert_eq!(next_seq(session.path()), 1);
        let attachments = dir(session.path());
        std::fs::create_dir_all(&attachments).unwrap();
        for name in ["1-a.png", "2-b.png", "notes.png"] {
            std::fs::write(attachments.join(name), png_bytes(4, 3)).unwrap();
        }
        assert_eq!(next_seq(session.path()), 3);
    }

    #[test]
    fn encodings_mimes_media_kinds_and_fingerprints_are_stable() {
        for (bytes, encoded) in [
            (b"".as_slice(), ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg=="),
            (b"fooba", "Zm9vYmE="),
            (b"foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(bytes), encoded);
        }
        assert_eq!(data_url("image/png", b"foo"), "data:image/png;base64,Zm9v");
        assert_eq!(mime_of(Path::new("a.png")), "image/png");
        assert_eq!(mime_of(Path::new("a.JPG")), "image/jpeg");
        assert_eq!(mime_from_extension(Path::new("a.JPG")), "image/jpeg");
        assert_eq!(media_kind(Path::new("a/b.MP3")), Some("audio"));
        assert_eq!(media_kind(Path::new("clip.webm")), Some("video"));
        assert_eq!(media_kind(Path::new("pic.png")), None);
        let note = media_note("audio", "attachments/1-memo.mp3", 2048);
        assert!(note.contains("attachments/1-memo.mp3") && note.contains("2 KB"));
        assert!(note.contains("not in this conversation"));
        assert_eq!(fingerprint(&png_bytes(4, 4)), fingerprint(&png_bytes(4, 4)));
        assert_ne!(fingerprint(&png_bytes(4, 4)), fingerprint(&png_bytes(4, 5)));
        assert_ne!(fingerprint(b""), fingerprint(b"\0"));
    }

    #[test]
    fn wrappers_urls_and_escapes_are_unwrapped() {
        assert_eq!(clean("  /tmp/a.png  "), "/tmp/a.png");
        assert_eq!(clean("\"/tmp/with space.png\""), "/tmp/with space.png");
        assert_eq!(clean("'/tmp/with space.png'"), "/tmp/with space.png");
        assert_eq!(
            clean("& 'C:\\Users\\x\\shot.png'"),
            "C:\\Users\\x\\shot.png"
        );
        assert_eq!(clean("/tmp/with\\ space.png"), "/tmp/with space.png");
        assert_eq!(clean("file:///tmp/a.png"), "/tmp/a.png");
        assert_eq!(clean("file:///C:/x/a%20b.png"), "C:/x/a b.png");
        // A quotation mark in the middle is not a wrapper.
        assert_eq!(clean("it's fine.png"), "it's fine.png");
    }

    #[test]
    fn only_a_single_existing_image_path_becomes_a_paste() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("shot.PNG");
        std::fs::write(&image, png_bytes(4, 3)).unwrap();
        let quoted = format!("\"{}\"", image.display());
        assert_eq!(
            pasted_image(&quoted),
            Some(PastedImage {
                path: image.clone()
            })
        );
        // A path that does not exist, a non-image extension and multi-line text
        // are all text.
        assert_eq!(pasted_image(&format!("{}.png", image.display())), None);
        let notes = dir.path().join("notes.txt");
        std::fs::write(&notes, "x").unwrap();
        assert_eq!(pasted_image(&notes.display().to_string()), None);
        assert_eq!(
            pasted_image(&format!("{}\n{}", image.display(), image.display())),
            None
        );
        assert_eq!(pasted_image(""), None);
        assert_eq!(
            pasted_image("this sentence ends in .png but is not a path"),
            None
        );
    }

    /// the signature decides, not the extension.
    #[test]
    fn sniff_reads_the_signature_and_the_header() {
        let dir = tempfile::tempdir().unwrap();
        let good = dir.path().join("ok.png");
        std::fs::write(&good, png_bytes(4, 3)).unwrap();
        assert_eq!(sniff(&good).unwrap(), Some(("png", (4, 3))));
        let fake = dir.path().join("fake.png");
        std::fs::write(&fake, b"not a png").unwrap();
        assert_eq!(sniff(&fake).unwrap(), None);
        let empty = dir.path().join("empty.png");
        std::fs::write(&empty, b"").unwrap();
        assert_eq!(sniff(&empty).unwrap(), None);
        let jpeg = dir.path().join("x.jpg");
        std::fs::write(&jpeg, jpeg_bytes(800, 600)).unwrap();
        assert_eq!(sniff(&jpeg).unwrap(), Some(("jpg", (800, 600))));
        let gif = dir.path().join("x.gif");
        std::fs::write(&gif, gif_bytes(64, 32)).unwrap();
        assert_eq!(sniff(&gif).unwrap(), Some(("gif", (64, 32))));
        // A file that cannot be read is an error, not a verdict.
        assert!(sniff(&dir.path().join("missing.png")).is_err());
    }

    /// the path tail a keystroke burst is matched against.
    #[test]
    fn a_path_tail_is_the_word_or_the_quoted_run_that_ends_the_text() {
        assert_eq!(
            path_tail("look at C:/tmp/a.png").as_deref(),
            Some("C:/tmp/a.png")
        );
        assert_eq!(
            path_tail("look at \"C:/tmp/a b.png\"").as_deref(),
            Some("\"C:/tmp/a b.png\"")
        );
        assert_eq!(
            path_tail("& 'C:/tmp/a.png'").as_deref(),
            Some("'C:/tmp/a.png'")
        );
        // Not a path: no image extension, or an open quote with nothing after it.
        assert_eq!(path_tail("look at C:/tmp/a.txt"), None);
        assert_eq!(path_tail("look at \""), None);
        assert_eq!(path_tail(""), None);
        assert!(path_tail(&"x".repeat(MAX_PATH_CHARS + 1)).is_none());
    }

    #[test]
    fn dimensions_come_from_the_header_of_every_supported_format() {
        assert_eq!(dimensions(&png_bytes(1280, 720)), Some((1280, 720)));
        assert_eq!(dimensions(&gif_bytes(64, 32)), Some((64, 32)));
        assert_eq!(dimensions(&jpeg_bytes(800, 600)), Some((800, 600)));
        assert_eq!(dimensions(&webp_vp8x(1024, 768)), Some((1024, 768)));
        // Truncated or foreign input is `None`, never a panic.
        assert_eq!(dimensions(b""), None);
        assert_eq!(dimensions(b"\x89PNG"), None);
        assert_eq!(dimensions(&png_bytes(1, 1)[..20]), None);
        assert_eq!(dimensions(b"not an image at all"), None);
    }

    #[test]
    fn the_saved_name_is_numbered_sanitised_and_never_escapes_the_directory() {
        let name = file_name(1, Path::new("C:/x/../../etc/shots/my shot.png"));
        assert!(name.starts_with("1-"), "{name}");
        assert!(name.ends_with(".png"), "{name}");
        assert!(!name.contains('/') && !name.contains('\\'), "{name}");
        // A file with no usable stem still gets a name.
        assert_eq!(file_name(2, Path::new("")), "2-clipboard.png");
        // An unknown extension is treated as a PNG rather than trusted.
        assert_eq!(file_name(3, Path::new("a.exe")), "3-a.png");
    }

    #[test]
    fn the_pointer_names_the_relative_path_the_size_and_the_dimensions() {
        assert_eq!(
            pointer("attachments/1-clipboard.png", Some((1280, 720)), 319_488),
            "[image: attachments/1-clipboard.png, 1280x720, 312 KB — run: kelir view attachments/1-clipboard.png]"
        );
        // No dimensions: the pointer still says where the file is.
        assert_eq!(
            pointer("attachments/2-x.webp", None, 900),
            "[image: attachments/2-x.webp, 900 B — run: kelir view attachments/2-x.webp]"
        );
        assert_eq!(chip_label(1), "[image 1]");
    }

    #[test]
    fn saving_copies_the_bytes_names_them_and_dedupes_the_same_content() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("shot.png");
        let bytes = png_bytes(1280, 720);
        std::fs::write(&source, &bytes).unwrap();
        let mut seen = std::collections::HashMap::new();
        let saved = save(dir.path(), 1, &source, &mut seen).unwrap();
        assert_eq!(saved.seq, 1);
        assert_eq!(saved.rel, "attachments/1-shot.png");
        assert!(!saved.deduped);
        assert_eq!(saved.bytes, bytes.len() as u64);
        assert_eq!(
            std::fs::read(dir.path().join(&saved.rel)).unwrap(),
            bytes,
            "the file is really there"
        );
        assert_eq!(
            saved.pointer,
            format!(
                "[image: attachments/1-shot.png, 1280x720, {} — run: kelir view attachments/1-shot.png]",
                bytes_label(bytes.len() as u64)
            )
        );
        // The same content pasted again reuses the first file.
        let again = save(dir.path(), 2, &source, &mut seen).unwrap();
        assert!(again.deduped);
        assert_eq!(again.rel, saved.rel);
        assert_eq!(again.seq, 2, "the chip still counts per prompt");
        // Different content gets its own file.
        let other = dir.path().join("other.png");
        std::fs::write(&other, png_bytes(8, 8)).unwrap();
        let third = save(dir.path(), 3, &other, &mut seen).unwrap();
        assert!(!third.deduped);
        assert_ne!(third.rel, saved.rel);
    }

    #[test]
    fn saving_refuses_a_missing_file_and_one_over_the_size_limit() {
        let dir = tempfile::tempdir().unwrap();
        let mut seen = std::collections::HashMap::new();
        let missing = save(dir.path(), 1, &dir.path().join("nope.png"), &mut seen);
        assert!(missing.is_err(), "{missing:?}");

        let big = dir.path().join("big.png");
        let mut bytes = png_bytes(10, 10);
        bytes.resize(MAX_BYTES as usize + 1, 0);
        std::fs::write(&big, &bytes).unwrap();
        let refused = save(dir.path(), 1, &big, &mut seen);
        let message = refused.unwrap_err();
        assert!(message.contains("limit"), "{message}");
    }

    /// A clipboard reader is one of the helpers `src/sys/runner.rs` starts: it keeps its stdout,
    /// it is capped, and a reader that never answers cannot hang the paste.
    #[test]
    #[cfg(target_os = "linux")]
    fn a_clipboard_reader_is_bounded_and_its_output_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("clip.png");
        std::fs::write(&png, png_bytes(4, 3)).unwrap();
        let path = png.display().to_string();
        assert_eq!(
            run_bounded("cat", &[path.as_str()]).as_deref(),
            Some(png_bytes(4, 3).as_slice()),
            "the bytes the reader printed are kept"
        );

        // A reader that says nothing is the same as no image; so is one that fails.
        assert!(run_bounded("true", &[]).is_none());
        assert!(run_bounded("false", &[]).is_none());
        // A reader over the size cap is refused instead of filling memory.
        let over = (MAX_BYTES + 1).to_string();
        assert!(
            run_bounded("head", &["-c", over.as_str(), "/dev/zero"]).is_none(),
            "an over-cap read was accepted"
        );
        // A reader that hangs is stopped, and the paste is not held for longer than the bound.
        let started = std::time::Instant::now();
        assert!(run_bounded("sleep", &["30"]).is_none());
        assert!(
            started.elapsed() < CLIPBOARD_TIMEOUT + std::time::Duration::from_secs(5),
            "a hung reader held the paste for {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn view_resolves_an_attachment_against_the_session_then_the_cwd() {
        let dir = tempfile::tempdir().unwrap();
        let session = dir.path().join("session");
        let cwd = dir.path().join("cwd");
        std::fs::create_dir_all(session.join("attachments")).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        let saved = session.join("attachments/1-x.png");
        std::fs::write(&saved, png_bytes(2, 2)).unwrap();
        assert_eq!(resolve(&session, &cwd, "attachments/1-x.png"), saved);
        let local = cwd.join("pic.png");
        std::fs::write(&local, png_bytes(2, 2)).unwrap();
        assert_eq!(resolve(&session, &cwd, "pic.png"), local);
        // An absolute path is taken as given.
        assert_eq!(resolve(&session, &cwd, &saved.display().to_string()), saved);
    }
}

#[cfg(test)]
mod media_tests {
    use super::*;

    #[test]
    fn save_media_copies_under_a_sanitised_name() {
        let dir = std::env::temp_dir().join(format!("kelir-media-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("my memo (1).wav");
        std::fs::write(&source, b"RIFF").unwrap();
        let rel = save_media(&dir, 3, &source).unwrap();
        assert_eq!(rel, "attachments/3-my-memo--1-.wav");
        assert_eq!(std::fs::read(dir.join(&rel)).unwrap(), b"RIFF");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
