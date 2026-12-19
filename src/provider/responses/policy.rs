pub(super) struct Marker<'a> {
    pub index: usize,
    pub id: &'a [u8],
    pub name: &'a [u8],
}

pub(super) struct Terminal<'a, T> {
    pub id: &'a [u8],
    pub name: &'a [u8],
    pub payload: T,
}

/* verus
pub(super) open spec fn has_prefix(prefix: Seq<u8>, whole: Seq<u8>) -> bool {
    prefix.len() <= whole.len() &&
    forall|j: int| 0 <= j < prefix.len() ==> (#[trigger] prefix[j]) == whole[j]
}
verus */

// A byte prefix of two UTF-8 strings ends on a character boundary because
// the prefix is itself a complete string. The caller supplies that type check.
#[rustfmt::skip]
pub(super) fn is_prefix(prefix: &[u8], whole: &[u8]) -> /* verus (matches: verus */ bool /* verus ) verus */
/* verus ensures matches == has_prefix(prefix@, whole@), verus */
{
    if prefix.len() > whole.len() {
        return false;
    }
    let mut i = 0;
    while i < prefix.len()
    /* verus
        invariant i <= prefix@.len() <= whole@.len(),
            forall|j: int| 0 <= j < i ==> (#[trigger] prefix@[j]) == whole@[j],
        decreases prefix@.len() - i,
    verus */
    {
        if prefix[i] != whole[i] {
            return false;
        }
        i += 1;
    }
    true
}

#[rustfmt::skip]
fn same_bytes(left: &[u8], right: &[u8]) -> /* verus (same: verus */ bool /* verus ) verus */
/* verus ensures same == (left@ == right@), verus */
{
    let equal = left.len() == right.len() && is_prefix(left, right);
    /* verus if equal { assert(left@ =~= right@); } verus */
    equal
}

#[rustfmt::skip]
pub fn same_identity(
    old_id: &[u8], old_name: &[u8], new_id: &[u8], new_name: &[u8],
) -> /* verus (identical: verus */ bool /* verus ) verus */
/* verus ensures identical == (old_id@ == new_id@ && old_name@ == new_name@), verus */
{
    same_bytes(old_id, new_id) && same_bytes(old_name, new_name)
}

/* verus
pub(super) open spec fn agrees<T>(mark: Marker, terminal: Seq<Option<Terminal<T>>>) -> bool {
    &&& mark.index < terminal.len()
    &&& match terminal[mark.index as int] {
        Some(call) => mark.id@ == call.id@ && mark.name@ == call.name@,
        None => false,
    }
}
verus */

// A terminal tool item can provide arguments, but may not move, rename, or
// omit a call announced in the live stream. Text occupies a slot too.
#[rustfmt::skip]
pub(super) fn matches_markers<T>(markers: &[Marker<'_>], terminal: &[Option<Terminal<'_, T>>]) -> /* verus (valid: verus */ bool /* verus ) verus */
/* verus
    ensures valid == (forall|j: int| 0 <= j < markers@.len() ==>
        agrees(#[trigger] markers@[j], terminal@)),
verus */
{
    let mut i = 0;
    while i < markers.len()
    /* verus
        invariant i <= markers@.len(),
            forall|j: int| 0 <= j < i ==> agrees(#[trigger] markers@[j], terminal@),
        decreases markers@.len() - i,
    verus */
    {
        let mark = &markers[i];
        if mark.index >= terminal.len() {
            /* verus assert(!agrees(markers@[i as int], terminal@)); verus */
            return false;
        }
        let Some(call) = &terminal[mark.index] else {
            /* verus assert(!agrees(markers@[i as int], terminal@)); verus */
            return false;
        };
        if !same_identity(mark.id, mark.name, call.id, call.name) {
            /* verus assert(!agrees(markers@[i as int], terminal@)); verus */
            return false;
        }
        /* verus assert(agrees(markers@[i as int], terminal@)); verus */
        i += 1;
    }
    true
}
