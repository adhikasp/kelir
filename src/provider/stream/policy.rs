#[derive(Debug, Clone)]
pub(super) struct Slot<T> {
    pub index: usize,
    pub payload: T,
}

/* verus
pub(super) open spec fn absent_before<T>(slots: Seq<Slot<T>>, key: usize, end: int) -> bool {
    forall|i: int| 0 <= i < end ==> (#[trigger] slots[i]).index != key
}
verus */

// Route all fragments with the same provider index to one accumulator;
// inserting a new call cannot change any fragments already received.
#[rustfmt::skip]
pub(super) fn find_or_append<T>(slots: &mut Vec<Slot<T>>, key: usize, initial: T) -> /* verus (index: verus */ usize /* verus ) verus */
/* verus
    ensures
        index < final(slots)@.len(),
        final(slots)@[index as int].index == key,
        absent_before(old(slots)@, key, index as int),
        if index < old(slots)@.len() {
            final(slots)@ == old(slots)@
        } else {
            index == old(slots)@.len()
            && final(slots)@ == old(slots)@.push(Slot { index: key, payload: initial })
        },
verus */
{
    let mut index = 0;
    while index < slots.len()
    /* verus
        invariant
            slots@ == old(slots)@,
            index <= slots@.len(),
            absent_before(slots@, key, index as int),
        decreases slots@.len() - index,
    verus */
    {
        if slots[index].index == key {
            return index;
        }
        /* verus
        assert forall|i: int| 0 <= i <= index implies
            (#[trigger] slots@[i]).index != key by {
                if i < index { assert(slots@[i].index != key); }
            }
        verus */
        index += 1;
    }
    slots.push(Slot { index: key, payload: initial });
    index
}
