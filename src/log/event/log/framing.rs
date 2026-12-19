// The first LF ends this record. EOF either ends an unsealed record or,
// when the caller is already at EOF, produces no new record.
#[rustfmt::skip]
pub(super) fn record_bounds(bytes: &[u8], start: usize) -> /* verus (bounds: verus */ (usize, usize) /* verus ) verus */
/* verus
    requires start < bytes@.len(),
    ensures
        start <= bounds.0 <= bytes@.len(),
        start < bounds.1 <= bytes@.len(),
        if bounds.0 < bytes@.len() {
            bytes@[bounds.0 as int] == 10 && bounds.1 as int == bounds.0 as int + 1
        } else { bounds.1 == bounds.0 },
        forall|j: int| start <= j < bounds.0 ==> #[trigger] bytes@[j] != 10,
verus */
{
    let mut i = start;
    while i < bytes.len()
    /* verus
        invariant
            start <= i <= bytes@.len(),
            start < bytes@.len(),
            forall|j: int| start <= j < i ==> #[trigger] bytes@[j] != 10,
        decreases bytes@.len() - i,
    verus */
    {
        if bytes[i] == b'\n' {
            return (i, i + 1);
        }
        i += 1;
    }
    (i, i)
}

#[derive(PartialEq, Eq)]
pub(super) enum Record {
    Event,
    SealEvent,
    BadLine,
    StashTail,
}

// Decode stays with serde; this is the complete, deterministic repair policy
// for the decoder's result at a known record boundary.
#[rustfmt::skip]
pub(super) fn disposition(sealed: bool, decoded: bool) -> /* verus (result: verus */ Record /* verus ) verus */
/* verus
    ensures
        (result == Record::Event) == (sealed && decoded),
        (result == Record::SealEvent) == (!sealed && decoded),
        (result == Record::BadLine) == (sealed && !decoded),
        (result == Record::StashTail) == (!sealed && !decoded),
verus */
{
    match (sealed, decoded) {
        (true, true) => Record::Event,
        (false, true) => Record::SealEvent,
        (true, false) => Record::BadLine,
        (false, false) => Record::StashTail,
    }
}
