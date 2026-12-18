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
                at as int + width as int <= buf@.len() &&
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

// Return exactly the bytes before the first delimiter, and retain every
// byte after it. A fragmented delimiter can't consume anything.
#[rustfmt::skip]
pub(super) fn take_frame(input: Vec<u8>) -> /* verus (parts: verus */ (Vec<u8>, Option<Vec<u8>>) /* verus ) verus */
/* verus
    ensures match parts.1 {
        None => parts.0@ == input@
            && forall|i: int| 0 <= i < input@.len() ==> !complete(input@, i),
        Some(block) => {
            let prefix = block@.len() as int;
            let width = input@.len() - block@.len() - parts.0@.len();
            &&& delimiter_at(input@, prefix, width as int)
            &&& forall|i: int| 0 <= i < prefix ==> !complete(input@, i)
            &&& block@ == input@.take(prefix)
            &&& parts.0@ == input@.skip(prefix + width as int)
        },
    },
verus */
{
    let Some((at, width)) = first_boundary(input.as_slice()) else {
        return (input, None);
    };
    let len = input.len();
    /* verus assert(at as int + width as int <= len as int); verus */
    let end = at + width;
    let mut block = input;
    let suffix = if end == len { Vec::new() } else { block.split_off(end) };
    block.truncate(at);
    (suffix, Some(block))
}
