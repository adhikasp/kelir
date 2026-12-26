//! The compaction defaults a config file overrides.

/// The summary prompt, embedded; `[compaction] prompt` in the config (or
/// `compact.md` in the config dir) replaces it.
pub const DEFAULT_COMPACT_PROMPT: &str = "\
You are now compacting the conversation above, which belongs to an autonomous coding \
agent, so it can keep working in a smaller context. Do not call any tool.

Write a dense, factual summary of the conversation above: the task and \
its constraints, what was decided, what was changed and where, what was verified \
and how, what failed and why, and what is still open. Keep file paths, command \
lines and identifiers exact; do not invent anything. Do not address the agent, do \
not add advice, and do not use headings — plain prose, under 400 words.";

/// Compaction is triggered when the context passes this fraction of the window.
pub const AUTO_FRACTION: f64 = 0.8;
/// Messages kept verbatim after the summary, so the model still sees what it was
/// doing; `[compaction] keep` in the config overrides it.
pub const DEFAULT_KEEP: usize = 4;

/// Compaction is triggered once the context passes this many tokens, whatever the window is — unless
/// the window-based trigger is smaller.
pub const DEFAULT_SOFT_TARGET: u64 = 150_000;

/// The fraction of the automatic threshold at which the summary starts in the background, so the
/// turn rarely waits for it: by the time the context reaches the threshold the summary is usually
/// in. `[compaction] background_at` overrides it; `0` turns it off.
pub const DEFAULT_BACKGROUND_AT: f64 = 0.9;

/// Compaction is also triggered once the request body the fold builds passes this many bytes, whatever
/// its token count says.
///
/// The provider's `prompt_tokens` counts an image cheaply, so a context that is 124k tokens by its own
/// count can still be a request body a gateway refuses (48 MiB decoded, met on OpenCode Go): 107
/// screenshots cost 131 MB of base64 and almost no tokens, so the token trigger never fires. This one
/// measures the bytes actually sent, and it is set well under the smallest cap met in practice so a
/// summary starts before a request is refused rather than after.
pub const DEFAULT_AT_BYTES: u64 = 24 * 1024 * 1024;
