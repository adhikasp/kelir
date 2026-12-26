//! Small helpers shared across modules.
//! Deduped text and process helpers.

pub(crate) mod bounds;
pub(crate) mod lines;

pub fn now_ts() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_string())
}

/// FNV-1a, 64 bit, rendered as 16 lowercase hex characters.
pub fn fnv1a64_hex(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// A fast 64-bit content hash: sixteen bytes a round, folded multiplication. It tells contents
/// apart (request fingerprints, a log changed under a session); it is not cryptographic.
pub fn hash64(bytes: &[u8]) -> u64 {
    let mut hash = mix64(bytes.len() as u64, 0x9e37_79b9_7f4a_7c15);
    let (words, _) = bytes.as_chunks::<8>();
    let (pairs, _) = words.as_chunks::<2>();
    for [low, high] in pairs {
        hash = mix64(
            hash ^ u64::from_le_bytes(*low),
            u64::from_le_bytes(*high) ^ 0xa076_1d64_78bd_642f,
        );
    }
    let rest = &bytes[pairs.len() * 16..];
    let word = |chunk: &[u8]| {
        let mut buffer = [0u8; 8];
        buffer[..chunk.len()].copy_from_slice(chunk);
        u64::from_le_bytes(buffer)
    };
    if !rest.is_empty() {
        let (low, high) = rest.split_at(rest.len().min(8));
        hash = mix64(hash ^ word(low), word(high) ^ 0xe703_7ed1_a0b4_28db);
    }
    mix64(hash, 0x8ebc_6af0_9c88_c6e3)
}

/// Fold the 128-bit product of two words into one.
pub fn mix64(a: u64, b: u64) -> u64 {
    let product = u128::from(a) * u128::from(b);
    (product as u64) ^ ((product >> 64) as u64)
}

/// Cut a string to at most `max` bytes on a char boundary, appending `…`.
pub fn truncate_chars(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let end = text.floor_char_boundary(max);
    let mut out = text[..end].to_string();
    out.push('…');
    out
}

/// Cut to at most `max` bytes on a char boundary, and say whether it was cut.
pub fn truncate_bytes_boundary(text: &str, max: usize) -> (&str, bool) {
    if text.len() <= max {
        return (text, false);
    }
    let end = text.floor_char_boundary(max);
    (&text[..end], true)
}

/// First line of `text`, trimmed.
pub fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or("").trim()
}

/// Fold whitespace into single spaces and cut to `max` bytes.
pub fn one_line(text: &str, max: usize) -> String {
    truncate_chars(&text.split_whitespace().collect::<Vec<_>>().join(" "), max)
}

/// Fold newlines into a visible marker and cut to `max` bytes.
pub fn one_line_visible(text: &str, max: usize) -> String {
    truncate_chars(&text.replace('\n', " ↵ "), max)
}

/// Fold all control characters into spaces, then whitespace, for a safe label.
pub fn one_line_clean(text: &str, max: usize) -> String {
    let flat: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    one_line(&flat, max)
}

/// Replace every occurrence of a secret with `[redacted]`.
pub fn redact(text: &str, secret: Option<&str>) -> String {
    let Some(secret) = secret.filter(|secret| secret.len() >= 8) else {
        return text.to_string();
    };
    if !text.contains(secret) {
        return text.to_string();
    }
    text.replace(secret, "[redacted]")
}

/// A path as one string with forward slashes everywhere, so logs, notices and
/// `sed`/`rg` hints read the same on every platform.
pub fn path_string(path: &std::path::Path) -> String {
    path.display().to_string().replace('\\', "/")
}

/// `text` cut to at most `max` bytes, on a character boundary.
pub fn truncate_bytes(text: &str, max: usize) -> String {
    truncate_bytes_boundary(text, max).0.to_string()
}

fn usable_exe(path: &std::path::Path) -> bool {
    !path.to_string_lossy().ends_with(" (deleted)") && path.is_file()
}

/// Resolve a runnable path to this binary for self-spawns, falling back to a PATH lookup when
/// `current_exe()` is stale (binary replaced under a live session). See [`usable_exe`].
pub fn self_binary() -> Result<std::path::PathBuf, String> {
    let current = std::env::current_exe().ok();
    resolve_binary(
        current.as_deref(),
        &crate::envs::var_os("PATH").unwrap_or_default(),
    )
}

/// Pure core of [`self_binary`], so the stale-exe fallback can be tested.
fn resolve_binary(
    current: Option<&std::path::Path>,
    path: &std::ffi::OsStr,
) -> Result<std::path::PathBuf, String> {
    if let Some(path) = current.filter(|p| usable_exe(p)) {
        return Ok(path.to_path_buf());
    }
    let name = if cfg!(windows) { "kelir.exe" } else { "kelir" };
    std::env::split_paths(path)
        .map(|dir| dir.join(name))
        .find(|candidate| usable_exe(candidate))
        .ok_or_else(|| "cannot find the kelir binary (current_exe is stale and not on PATH)".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stale_or_deleted_exe_is_rejected() {
        // A real, existing path is usable.
        let here = std::env::current_exe().unwrap();
        assert!(usable_exe(&here));
        // A deleted path (the literal suffix Linux puts on /proc/self/exe) is not.
        let deleted = std::path::PathBuf::from(format!("{}/kelir (deleted)", "/usr/bin"));
        assert!(!usable_exe(&deleted));
        // A path that does not exist is not.
        assert!(!usable_exe(std::path::Path::new(
            "/no/such/kelir-binary-xyz"
        )));
    }

    #[test]
    #[cfg(unix)]
    fn resolver_falls_back_to_path_when_current_exe_is_stale() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("kelir");
        std::fs::write(&binary, b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = std::ffi::OsString::from(dir.path().as_os_str());

        // A stale current_exe (deleted suffix) must resolve via PATH.
        let stale = std::path::PathBuf::from("/old/kelir (deleted)");
        assert_eq!(resolve_binary(Some(&stale), &path).unwrap(), binary);

        // A usable current_exe wins over PATH.
        let good = std::env::current_exe().unwrap();
        assert_eq!(resolve_binary(Some(&good), &path).unwrap(), good);

        // No usable exe anywhere is an error.
        let empty = std::ffi::OsString::new();
        assert!(resolve_binary(Some(&stale), &empty).is_err());
    }

    #[test]
    fn hashes_truncation_and_paths_stay_stable() {
        // FNV-1a is the cache-key and request-hash algorithm: a change rewrites every key.
        assert_eq!(fnv1a64_hex(b""), "cbf29ce484222325");
        assert_eq!(fnv1a64_hex(b"a"), "af63dc4c8601ec8c");
        assert_eq!(fnv1a64_hex(b"a").len(), 16);
        assert_ne!(fnv1a64_hex(b"a"), fnv1a64_hex(b"b"));
        assert_eq!(truncate_chars("abc", 10), "abc");
        assert_eq!(truncate_chars("abcdef", 3), "abc…");
        // "é" is two bytes: cutting at 1 must not split it.
        assert_eq!(truncate_chars("ééé", 5), "éé…");
        let path = std::path::Path::new("state").join("sessions").join("ses_1");
        assert_eq!(path_string(&path), "state/sessions/ses_1");
    }

    #[test]
    fn a_secret_is_redacted_and_short_strings_are_left_alone() {
        assert_eq!(
            redact(
                "Bearer fixture-key-abc into the void",
                Some("fixture-key-abc")
            ),
            "Bearer [redacted] into the void"
        );
        assert_eq!(
            redact("nothing to do", Some("fixture-key-abc")),
            "nothing to do"
        );
        assert_eq!(redact("nothing to do", None), "nothing to do");
        // Too short to be a credential: redacting it would mangle the message.
        assert_eq!(redact("a low bar", Some("a low")), "a low bar");
    }
}
