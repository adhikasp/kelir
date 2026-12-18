#[derive(Debug)]
pub(super) struct Slot<T> {
    pub index: usize,
    pub payload: T,
}

/* verus
pub(super) open spec fn ordered<T>(slots: Seq<Slot<T>>) -> bool {
    forall|i: int, j: int| 0 <= i < j < slots.len() ==>
        (#[trigger] slots[i]).index < (#[trigger] slots[j]).index
}
verus */

// Keep the accumulators in provider index order as the stream arrives.
// An existing index keeps its accumulator; a new index inserts one slot,
// without changing the identity or fragments of any existing call.
#[rustfmt::skip]
pub(super) fn find_or_insert<T>(slots: &mut Vec<Slot<T>>, key: usize, initial: T) -> /* verus (index: verus */ usize /* verus ) verus */
/* verus
    requires ordered(old(slots)@),
    ensures
        ordered(final(slots)@),
        index < final(slots)@.len(),
        final(slots)@[index as int].index == key,
        if exists|i: int| 0 <= i < old(slots)@.len() && (#[trigger] old(slots)@[i]).index == key {
            final(slots)@ == old(slots)@
        } else {
            final(slots)@ == old(slots)@.insert(index as int, Slot { index: key, payload: initial })
        },
verus */
{
    let mut lo = 0;
    let mut hi = slots.len();
    while lo < hi
    /* verus
        invariant slots@ == old(slots)@,
            ordered(slots@),
            lo <= hi <= slots@.len(),
            forall|i: int| 0 <= i < lo ==> (#[trigger] slots@[i]).index < key,
            forall|i: int| hi <= i < slots@.len() ==> (#[trigger] slots@[i]).index > key,
        decreases hi - lo,
    verus */
    {
        let mid = lo + (hi - lo) / 2;
        let candidate = slots[mid].index;
        if candidate == key {
            /* verus
            assert(exists|i: int| 0 <= i < old(slots)@.len() && (#[trigger] old(slots)@[i]).index == key) by {
                assert(old(slots)@[mid as int].index == key);
            }
            verus */
            return mid;
        }
        if candidate < key {
            /* verus
            assert forall|i: int| lo <= i <= mid implies (#[trigger] slots@[i]).index < key by {
                if i < mid { assert(slots@[i].index < slots@[mid as int].index); }
            }
            verus */
            lo = mid + 1;
        } else {
            /* verus
            assert forall|i: int| mid <= i < hi implies (#[trigger] slots@[i]).index > key by {
                if mid < i { assert(slots@[mid as int].index < slots@[i].index); }
            }
            verus */
            hi = mid;
        }
    }
    /* verus
    let ghost before = slots@;
    assert forall|i: int| 0 <= i < before.len() implies (#[trigger] before[i]).index != key by {
        if i < lo { assert(slots@[i].index < key); }
        else { assert(slots@[i].index > key); }
    }
    verus */
    slots.insert(lo, Slot { index: key, payload: initial });
    /* verus
    assert forall|i: int, j: int| 0 <= i < j < slots@.len() implies
        (#[trigger] slots@[i]).index < (#[trigger] slots@[j]).index by {
        if j < lo {
            assert(before[i].index < before[j].index);
        } else if i > lo {
            assert(before[i - 1].index < before[j - 1].index);
        } else if j == lo {
            assert(before[i].index < key);
        } else if i == lo {
            assert(key < before[j - 1].index);
        } else {
            assert(before[i].index < key < before[j - 1].index);
        }
    }
    verus */
    lo
}
