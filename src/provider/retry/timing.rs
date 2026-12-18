// The duration arithmetic used by retry::delay. Verus checks the executable
// Rust below with the contracts enabled from the marked comments.

/// Sample a wait in the inclusive range [0, ceiling].
#[rustfmt::skip]
pub(super) fn jitter_nanos(sample: u64, ceiling: u64) -> /* verus (result: verus */ u64 /* verus ) verus */
/* verus
    ensures
        result <= ceiling,
        result as int == (sample as int) % (ceiling as int + 1),
        sample <= ceiling ==> result == sample,
verus */
{
    // A sample already in range needs no reduction. This also covers MAX:
    // every u64 fits, and there is no representable u64 divisor of MAX + 1.
    if sample <= ceiling {
        /* verus
        proof {
            vstd::arithmetic::div_mod::lemma_small_mod(sample as nat, (ceiling as nat + 1) as nat);
        }
        verus */
        return sample;
    }
    sample % (ceiling + 1)
}

// A finite wait budget is exact, including when both inputs are large.
#[rustfmt::skip]
pub(super) fn within_budget(
    attempts: u32, cap: u32, total: Option<u128>, spent: u128, wait: u128,
) -> /* verus (fits: verus */ bool /* verus ) verus */
/* verus
    ensures fits == (attempts < cap && match total {
        None => true,
        Some(total) => spent as int + wait as int <= total as int,
    }),
verus */
{
    if attempts >= cap {
        return false;
    }
    match total {
        None => true,
        Some(total) => spent <= total && wait <= total - spent,
    }
}

/* verus
pub(super) open spec fn number_byte(byte: u8) -> bool {
    (48 <= byte <= 57) || byte == 46
}
pub(super) open spec fn letter(byte: u8) -> bool {
    65 <= byte <= 90 || 97 <= byte <= 122
}
pub(super) open spec fn micro_at(bytes: Seq<u8>, at: int) -> bool {
    &&& 0 <= at
    &&& at + 3 <= bytes.len()
    &&& ((bytes[at] == 194 && bytes[at + 1] == 181)
        || (bytes[at] == 206 && bytes[at + 1] == 188))
    &&& bytes[at + 2] == 115
}
verus */

// Delimit one decimal run and its suffix. The caller still owns numeric
// conversion, units and the total cap. Every consumed byte is ASCII except
// for a complete µs/μs suffix, so the offsets are also string boundaries.
// The verifier cannot call the standard library ASCII classifier.
#[allow(clippy::manual_is_ascii_check)]
#[rustfmt::skip]
pub(super) fn duration_span(bytes: &[u8], start: usize) -> /* verus (span: verus */ Option<(usize, usize)> /* verus ) verus */
/* verus
    ensures match span {
        None => start >= bytes@.len() || !number_byte(bytes@[start as int]),
        Some((unit, end)) => {
            &&& start < unit <= end <= bytes@.len()
            &&& forall|i: int| start <= i < unit ==> number_byte(#[trigger] bytes@[i])
            &&& unit == bytes@.len() || !number_byte(bytes@[unit as int])
            &&& if micro_at(bytes@, unit as int) { end as int == unit as int + 3 }
                else {
                    &&& forall|i: int| unit <= i < end ==> letter(#[trigger] bytes@[i])
                    &&& end == bytes@.len() || !letter(bytes@[end as int])
                }
        },
    },
verus */
{
    if start >= bytes.len() {
        return None;
    }
    let mut unit = start;
    while unit < bytes.len() && matches!(bytes[unit], b'0'..=b'9' | b'.')
    /* verus
        invariant start <= unit <= bytes@.len(),
            forall|i: int| start <= i < unit ==> number_byte(#[trigger] bytes@[i]),
        decreases bytes@.len() - unit,
    verus */
    {
        /* verus
        assert forall|i: int| start <= i <= unit implies number_byte(#[trigger] bytes@[i]) by {
            if i < unit { assert(number_byte(bytes@[i])); }
        }
        verus */
        unit += 1;
    }
    if unit == start {
        return None;
    }
    let mut end = unit;
    if bytes.len() - unit >= 3
        && ((bytes[unit] == 0xc2 && bytes[unit + 1] == 0xb5)
            || (bytes[unit] == 0xce && bytes[unit + 1] == 0xbc))
        && bytes[unit + 2] == b's'
    {
        return Some((unit, unit + 3));
    }
    while end < bytes.len() && matches!(bytes[end], b'a'..=b'z' | b'A'..=b'Z')
    /* verus
        invariant start < unit <= end <= bytes@.len(),
            !micro_at(bytes@, unit as int),
            unit == bytes@.len() || !number_byte(bytes@[unit as int]),
            forall|i: int| start <= i < unit ==> number_byte(#[trigger] bytes@[i]),
            forall|i: int| unit <= i < end ==> letter(#[trigger] bytes@[i]),
        decreases bytes@.len() - end,
    verus */
    {
        /* verus
        assert forall|i: int| unit <= i <= end implies letter(#[trigger] bytes@[i]) by {
            if i < end { assert(letter(bytes@[i])); }
        }
        verus */
        end += 1;
    }
    Some((unit, end))
}
