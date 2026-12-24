//! The context policies a replay can run, and how one is written on the command line.
use std::str::FromStr;

/// What a checkpoint writes when the policy does not say: a note about one segment.
const NOTE: u64 = 1_000;
/// The same for a whole-context summary: its text plus the newest messages kept beside it.
const SUMMARY: u64 = 5_000;

/// When a checkpoint is due. It is only ever made between two steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    Never,
    /// The context reached this size.
    Context(u64),
    /// This much arrived since the last checkpoint.
    Tail(u64),
    /// The step before wrote a file, and at least this much arrived since the last checkpoint.
    Write(u64),
}

/// What a checkpoint replaces with its note.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// Everything after the first request.
    Whole,
    /// Only what arrived since the last checkpoint, so everything before it stays cached.
    Tail,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Policy {
    /// As written on the command line.
    pub name: String,
    pub trigger: Trigger,
    pub scope: Scope,
    /// Tokens a checkpoint writes and leaves in the context.
    pub note: u64,
    /// The share of the replaced tokens the agent reads again afterwards.
    pub reread: f64,
    /// The checkpoint's own request misses the cache.
    pub uncached: bool,
}

impl Policy {
    /// The policies compared when none is given.
    pub const DEFAULTS: &'static [&'static str] = &[
        "none",
        "compact:150k,uncached",
        "compact:150k",
        "compact-every:40k,note=3k",
        "collapse:15k",
        "collapse:25k",
        "collapse:40k",
        "collapse:25k,reread=25%",
        "collapse:25k,reread=50%",
        "write:8k",
        "write:8k,reread=25%",
    ];
}

impl FromStr for Policy {
    type Err = String;

    fn from_str(spec: &str) -> Result<Self, String> {
        let mut parts = spec.trim().split(',');
        let head = parts.next().unwrap_or_default();
        let (kind, size) = match head.split_once(':') {
            Some((kind, size)) => (kind, Some(tokens(size)?)),
            None => (head, None),
        };
        let sized = || {
            size.filter(|size| *size > 0)
                .ok_or_else(|| format!("`{kind}` needs a size, for example `{kind}:25k`"))
        };
        let (trigger, scope, note) = match kind {
            "none" if size.is_none() => (Trigger::Never, Scope::Whole, 0),
            "none" => return Err("`none` takes no size".into()),
            "compact" => (Trigger::Context(sized()?), Scope::Whole, SUMMARY),
            "compact-every" => (Trigger::Tail(sized()?), Scope::Whole, SUMMARY),
            "collapse" => (Trigger::Tail(sized()?), Scope::Tail, NOTE),
            "write" => (Trigger::Write(sized()?), Scope::Tail, NOTE),
            _ => {
                return Err(format!(
                    "unknown policy `{kind}` (none, compact, compact-every, collapse, write)"
                ));
            }
        };
        let mut policy = Policy {
            name: spec.trim().to_string(),
            trigger,
            scope,
            note,
            reread: 0.0,
            uncached: false,
        };
        for option in parts {
            match option.split_once('=') {
                _ if trigger == Trigger::Never => return Err("`none` takes no options".into()),
                Some(("note", value)) => policy.note = tokens(value)?,
                Some(("reread", value)) => policy.reread = share(value)?,
                None if option == "uncached" => policy.uncached = true,
                _ => {
                    return Err(format!(
                        "unknown option `{option}` in `{spec}` (note=1k, reread=25%, uncached)"
                    ));
                }
            }
        }
        Ok(policy)
    }
}

/// `25000`, `25k` or `1m`.
fn tokens(text: &str) -> Result<u64, String> {
    let lower = text.trim().to_ascii_lowercase();
    let (digits, unit) = match lower.strip_suffix('k') {
        Some(digits) => (digits, 1_000),
        None => match lower.strip_suffix('m') {
            Some(digits) => (digits, 1_000_000),
            None => (lower.as_str(), 1),
        },
    };
    digits
        .parse::<u64>()
        .ok()
        .and_then(|count| count.checked_mul(unit))
        .ok_or_else(|| format!("`{text}` is not a token count (25000, 25k, 1m)"))
}

/// `25%`, from 0 to 100.
fn share(text: &str) -> Result<f64, String> {
    text.trim()
        .strip_suffix('%')
        .and_then(|digits| digits.parse::<f64>().ok())
        .filter(|percent| (0.0..=100.0).contains(percent))
        .map(|percent| percent / 100.0)
        .ok_or_else(|| format!("`{text}` is not a share (0% to 100%)"))
}
