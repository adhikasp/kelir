// Executable bounds with Verus contracts. The application builds this as Rust.

/// Reject impossible day numbers before narrowing.
#[rustfmt::skip]
pub fn calendar_day(day: u32) -> /* verus (r: verus */ Option<u8> /* verus ) verus */
/* verus
    ensures match r { Some(d) => 1 <= day <= 31 && d as u32 == day, None => day < 1 || day > 31 },
verus */
{
    match day { 1..=31 => Some(day as u8), _ => None }
}

/// Saturating sum for the serialized token counters.
#[rustfmt::skip]
pub fn token_sum(a: u64, b: u64) -> /* verus (r: verus */ u64 /* verus ) verus */
/* verus
    ensures a <= r && b <= r,
        r as int == if a as int + b as int > u64::MAX { u64::MAX as int } else { a as int + b as int },
verus */
{
    if b > u64::MAX - a { u64::MAX } else { a + b }
}

/// Is the entire field present, not merely its signature?
#[rustfmt::skip]
pub fn field_fits(len: usize, start: usize, size: usize) -> /* verus (r: verus */ bool /* verus ) verus */
/* verus
    ensures r == (start as int + size as int <= len as int),
verus */
{
    start <= len && size <= len - start
}

/// Inclusive display range in one-based coordinates; empty windows have none.
#[rustfmt::skip]
pub fn visible_range(len: usize, top: usize, height: usize) -> /* verus (r: verus */ Option<(usize, usize)> /* verus ) verus */
/* verus
    ensures match r {
        Some((a, b)) => a as int == top as int + 1 && a <= b && b <= len
            && b as int == if top as int + height as int <= len { top as int + height as int } else { len as int },
        None => top >= len || height == 0,
    },
verus */
{
    if top >= len || height == 0 { return None; }
    let remaining = len - top;
    let take = if height < remaining { height } else { remaining };
    Some((top + 1, top + take))
}

/// Skip a partial first line, but keep an already complete line at the cut.
#[rustfmt::skip]
pub fn tail_start(bytes: &[u8], max: usize) -> /* verus (r: verus */ usize /* verus ) verus */
/* verus
    ensures r <= bytes@.len(), bytes@.len() - r <= max,
        bytes@.len() <= max ==> r == 0,
        bytes@.len() > max && bytes@[bytes@.len() - max - 1] == 10 ==> r == bytes@.len() - max,
verus */
{
    if bytes.len() <= max { return 0; }
    let start = bytes.len() - max;
    if bytes[start - 1] == b'\n' { return start; }
    let mut i = start;
    while i < bytes.len()
    /* verus
        invariant start <= i <= bytes@.len(), start == bytes@.len() - max,
            start > 0, bytes@[start - 1] != 10,
        decreases bytes@.len() - i,
    verus */
    {
        if bytes[i] == b'\n' { return i + 1; }
        i += 1;
    }
    start
}

/// First element whose cumulative width cannot fit; never skip an element.
#[rustfmt::skip]
pub fn fitting_prefix(ends: &[usize], room: usize) -> /* verus (r: verus */ usize /* verus ) verus */
/* verus
    ensures r <= ends@.len(),
        forall|j: int| 0 <= j < r ==> #[trigger] ends@[j] <= room,
        r < ends@.len() ==> ends@[r as int] > room,
verus */
{
    let mut i = 0;
    while i < ends.len()
    /* verus
        invariant i <= ends@.len(),
            forall|j: int| 0 <= j < i ==> #[trigger] ends@[j] <= room,
        decreases ends@.len() - i,
    verus */
    {
        if ends[i] > room { return i; }
        i += 1;
    }
    i
}

/// Split a record into nonempty contiguous groups when the pane is narrow.
#[rustfmt::skip]
pub fn group_end(len: usize, start: usize, width: usize) -> /* verus (r: verus */ usize /* verus ) verus */
/* verus
    requires start <= len, width > 0,
    ensures start <= r <= len,
        start < len ==> start < r,
        r as int - start <= width,
        r < len ==> r as int - start == width,
verus */
{
    let remaining = len - start;
    if width < remaining { start + width } else { len }
}

/// Fold English keywords without changing UTF-8 byte positions.
#[rustfmt::skip]
pub fn fold_ascii(byte: u8) -> /* verus (r: verus */ u8 /* verus ) verus */
/* verus
    ensures
        65 <= byte <= 90 ==> r as int == byte as int + 32,
        byte < 65 || byte > 90 ==> r == byte,
verus */
{
    match byte { b'A'..=b'Z' => byte + 32, _ => byte }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokenCounts {
    pub prompt: u64,
    pub completion: u64,
    pub cached: u64,
    pub written: u64,
}

/* verus
pub open spec fn capped_sum(a: u64, b: u64) -> int {
    if a as int + b as int > u64::MAX { u64::MAX as int } else { a as int + b as int }
}
verus */

#[rustfmt::skip]
pub fn add_token_counts(before: TokenCounts, sample: TokenCounts) -> /* verus (total: verus */ TokenCounts /* verus ) verus */
/* verus
    ensures total.prompt as int == capped_sum(before.prompt, sample.prompt),
        total.completion as int == capped_sum(before.completion, sample.completion),
        total.cached as int == capped_sum(before.cached, sample.cached),
        total.written as int == capped_sum(before.written, sample.written),
verus */
{
    TokenCounts {
        prompt: token_sum(before.prompt, sample.prompt),
        completion: token_sum(before.completion, sample.completion),
        cached: token_sum(before.cached, sample.cached),
        written: token_sum(before.written, sample.written),
    }
}

// Auxiliary requests add to the total but do not become the main prompt.
#[rustfmt::skip]
pub fn account_usage(before: TokenCounts, sample: TokenCounts, primary: bool) -> /* verus (usage: verus */ (TokenCounts, Option<TokenCounts>) /* verus ) verus */
/* verus
    ensures usage.0.prompt as int == capped_sum(before.prompt, sample.prompt),
        usage.0.completion as int == capped_sum(before.completion, sample.completion),
        usage.0.cached as int == capped_sum(before.cached, sample.cached),
        usage.0.written as int == capped_sum(before.written, sample.written),
        usage.1 == if primary { Some(sample) } else { None },
verus */
{
    let totals = add_token_counts(before, sample);
    (totals, if primary { Some(sample) } else { None })
}
