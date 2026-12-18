pub(super) struct Entry<T> {
    pub take: bool,
    pub payload: T,
}

/* verus
use vstd::std_specs::iter::IteratorSpec;

pub(super) open spec fn prefix<T>(input: Seq<Entry<T>>, take: bool, len: int) -> Seq<T>
    recommends 0 <= len <= input.len(),
    decreases len,
{
    if len <= 0 {
        Seq::empty()
    } else {
        let before = prefix(input, take, len - 1);
        let item = input[len - 1];
        if item.take == take { before.push(item.payload) } else { before }
    }
}
verus */

// Split the live command queue without dropping a command, issuing it twice,
// or reordering either the commands applied now or the ones held back.
#[rustfmt::skip]
pub(super) fn split<T>(input: Vec<Entry<T>>) -> /* verus (result: verus */ (Vec<T>, Vec<T>) /* verus ) verus */
/* verus
    ensures
        result.0@ == prefix(input@, true, input@.len() as int),
        result.1@ == prefix(input@, false, input@.len() as int),
        result.0@.len() + result.1@.len() == input@.len(),
verus */
{
    let mut taken = Vec::new();
    let mut retained = Vec::new();
    /* verus let ghost original = input@; verus */
    let mut iter = input.into_iter();
    loop
    /* verus
        invariant
            original == input@,
            iter.obeys_prophetic_iter_laws(),
            taken@.len() + retained@.len() <= original.len(),
            ({
                let n = taken@.len() + retained@.len();
                &&& iter.remaining() == original.skip(n as int)
                &&& taken@ == prefix(original, true, n as int)
                &&& retained@ == prefix(original, false, n as int)
            }),
        decreases iter.remaining().len(),
    verus */
    {
        /* verus let ghost n = taken@.len() + retained@.len(); verus */
        let Some(entry) = iter.next() else {
            /* verus assert(n == original.len()); verus */
            return (taken, retained);
        };
        /* verus
        assert(entry == original[n as int]);
        assert(iter.remaining() =~= original.skip(n as int + 1));
        reveal_with_fuel(prefix, 2);
        verus */
        if entry.take {
            taken.push(entry.payload);
        } else {
            retained.push(entry.payload);
        }
    }
}
