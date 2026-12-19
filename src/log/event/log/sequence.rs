// Journal numbering is independent of the JSON decoder and tail repair.
#[derive(Clone, Copy)]
pub(super) enum Audit {
    Increasing(u64),
    Bad { previous: u64, current: u64 },
}

// Zero is the initial sentinel only. A bad decoded sequence is sticky.
#[rustfmt::skip]
pub(super) fn inspect(state: Audit, current: u64) -> /* verus (next: verus */ Audit /* verus ) verus */
/* verus
    ensures match state {
        Audit::Increasing(previous) =>
            if current > previous { next == Audit::Increasing(current) }
            else { next == Audit::Bad { previous, current } },
        Audit::Bad { .. } => next == state,
    },
verus */
{
    match state {
        Audit::Increasing(previous) if current > previous => Audit::Increasing(current),
        Audit::Increasing(previous) => Audit::Bad { previous, current },
        Audit::Bad { .. } => state,
    }
}

#[rustfmt::skip]
pub(super) fn following(last: u64) -> /* verus (next: verus */ Option<u64> /* verus ) verus */
/* verus
    ensures match next {
        Some(next) => next as int == last as int + 1,
        None => last == u64::MAX,
    },
verus */
{
    if last == u64::MAX { None } else { Some(last + 1) }
}

// The preview is the next append's ID. The final ID is usable once, then
// the allocator stays exhausted instead of returning to an earlier number.
#[rustfmt::skip]
pub(super) fn reserve(next: &mut Option<u64>) -> /* verus (current: verus */ Option<u64> /* verus ) verus */
/* verus
    ensures current == *old(next),
        match current {
            Some(current) => match *final(next) {
                Some(next) => next as int == current as int + 1,
                None => current == u64::MAX,
            },
            None => final(next).is_none(),
        },
verus */
{
    let current = *next;
    if let Some(seq) = current {
        *next = following(seq);
    }
    current
}
