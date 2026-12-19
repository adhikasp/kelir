/* verus
pub(super) open spec fn complete_after(bytes: Seq<u8>, index: int) -> nat
    recommends 0 <= index <= bytes.len(),
    decreases bytes.len() - index,
{
    if index >= bytes.len() {
        0
    } else {
        complete_after(bytes, index + 1) + if bytes[index] == 10 { 1nat } else { 0nat }
    }
}
verus */

/// Return the boundary just after the last line we can commit while keeping
/// the requested number of complete lines in the live area. A partial UTF-8
/// line is never committed; an ASCII newline is a UTF-8 character boundary.
#[rustfmt::skip]
pub(super) fn fence_cut(bytes: &[u8], keep: usize) -> /* verus (cut: verus */ Option<usize> /* verus ) verus */
/* verus
    ensures
        match cut {
            Some(end) => 0 < end <= bytes@.len()
                && bytes@[end as int - 1] == 10
                && complete_after(bytes@, end as int) == keep,
            None => complete_after(bytes@, 0) <= keep,
        },
verus */
{
    let mut index = bytes.len();
    let mut complete = 0;
    while index > 0
    /* verus
        invariant index <= bytes@.len(),
            complete == complete_after(bytes@, index as int),
            complete <= bytes@.len() - index,
            complete <= keep,
        decreases index,
    verus */
    {
        index -= 1;
        /* verus reveal_with_fuel(complete_after, 2); verus */
        if bytes[index] == b'\n' {
            if complete == keep {
                return Some(index + 1);
            }
            complete += 1;
        }
    }
    None
}

/* verus
pub(super) open spec fn item_cut_at(lines: Seq<(usize, bool)>, index: int, keep: usize) -> bool {
    0 < index < lines.len() && keep <= lines.len() - index && lines[index].1
}
verus */

/// Only cut between complete top-level items, keeping `keep` complete lines.
/// The returned offset is the latest safe position in the block.
#[rustfmt::skip]
pub(super) fn list_cut(lines: &[(usize, bool)], keep: usize) -> /* verus (cut: verus */ Option<usize> /* verus ) verus */
/* verus
    requires keep > 0,
    ensures match cut {
        Some(offset) => exists|i: int| #[trigger] item_cut_at(lines@, i, keep)
            && offset == lines@[i].0
            && forall|j: int| i < j < lines@.len() ==> !(#[trigger] item_cut_at(lines@, j, keep)),
        None => forall|i: int| 0 < i < lines@.len() ==> !(#[trigger] item_cut_at(lines@, i, keep)),
    },
verus */
{
    if keep > lines.len() {
        return None;
    }
    let mut index = lines.len() - keep;
    while index > 0
    /* verus
        invariant index <= lines@.len(), keep > 0,
            keep <= lines@.len() - index,
            forall|j: int| index < j < lines@.len() ==> !(#[trigger] item_cut_at(lines@, j, keep)),
        decreases index,
    verus */
    {
        let (offset, starts_item) = lines[index];
        if starts_item {
            /* verus
            assert(exists|i: int| #[trigger] item_cut_at(lines@, i, keep)
                && offset == lines@[i].0
                && forall|j: int| i < j < lines@.len() ==> !(#[trigger] item_cut_at(lines@, j, keep))) by {
                assert(item_cut_at(lines@, index as int, keep));
            }
            verus */
            return Some(offset);
        }
        /* verus
        assert forall|j: int| index <= j < lines@.len() implies !(#[trigger] item_cut_at(lines@, j, keep)) by {
            if j == index { assert(!lines@[j].1); }
            else { assert(!item_cut_at(lines@, j, keep)); }
        }
        verus */
        index -= 1;
    }
    None
}
