// The actual SSE byte scan. Verus proves the returned delimiter is the
// earliest complete one, and that None means there is no complete delimiter.

/* verus
pub(super) open spec fn delimiter_at(buf: Seq<u8>, at: int, width: int) -> bool {
    &&& 0 <= at
    &&& at + width <= buf.len()
    &&& if width == 2 {
        buf[at] == 10 && buf[at + 1] == 10
    } else if width == 4 {
        buf[at] == 13 && buf[at + 1] == 10 && buf[at + 2] == 13 && buf[at + 3] == 10
    } else {
        false
    }
}

pub(super) open spec fn complete(buf: Seq<u8>, at: int) -> bool {
    delimiter_at(buf, at, 2) || delimiter_at(buf, at, 4)
}
verus */

#[rustfmt::skip]
pub(super) fn first_boundary(buf: &[u8]) -> /* verus (result: verus */ Option<(usize, usize)> /* verus ) verus */
/* verus
    ensures
        match result {
            Some((at, width)) =>
                delimiter_at(buf@, at as int, width as int) &&
                forall|j: int| 0 <= j < at ==> !complete(buf@, j),
            None => forall|j: int| 0 <= j < buf@.len() ==> !complete(buf@, j),
        },
verus */
{
    let mut at = 0;
    while at < buf.len()
    /* verus
        invariant
            at <= buf@.len(),
            forall|j: int| 0 <= j < at ==> !complete(buf@, j),
        decreases buf@.len() - at,
    verus */
    {
        let remaining = buf.len() - at;
        if remaining >= 2 && buf[at] == b'\n' && buf[at + 1] == b'\n' {
            return Some((at, 2));
        }
        if remaining >= 4 && buf[at] == b'\r' && buf[at + 1] == b'\n'
            && buf[at + 2] == b'\r' && buf[at + 3] == b'\n'
        {
            return Some((at, 4));
        }
        /* verus assert(!complete(buf@, at as int)); verus */
        at += 1;
    }
    None
}
