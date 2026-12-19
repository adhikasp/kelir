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

#[rustfmt::skip]
fn same_bytes(left: &[u8], right: &[u8]) -> /* verus (same: verus */ bool /* verus ) verus */
/* verus
    ensures same == (left@ == right@),
verus */
{
    if left.len() != right.len() {
        return false;
    }
    let mut i = 0;
    while i < left.len()
    /* verus
        invariant i <= left@.len(), left@.len() == right@.len(),
            forall|j: int| 0 <= j < i ==> (#[trigger] left@[j]) == right@[j],
        decreases left@.len() - i,
    verus */
    {
        if left[i] != right[i] {
            return false;
        }
        i += 1;
    }
    /* verus assert(left@ =~= right@); verus */
    true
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
        if !same_bytes(mark.id, call.id) || !same_bytes(mark.name, call.name) {
            /* verus assert(!agrees(markers@[i as int], terminal@)); verus */
            return false;
        }
        /* verus assert(agrees(markers@[i as int], terminal@)); verus */
        i += 1;
    }
    true
}
