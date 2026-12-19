// The actual SSE byte scan. Verus proves the returned delimiter is the
// earliest complete one, and that None means there is no complete delimiter.

/* verus
pub(super) open spec fn eol(buf: Seq<u8>, at: int, eof: bool) -> int {
    if at < 0 || at >= buf.len() { 0 }
    else if buf[at] == 10 && (at == 0 || buf[at - 1] != 13) { 1 }
    else if buf[at] == 13 {
        if at + 1 < buf.len() && buf[at + 1] == 10 { 2 }
        else if at + 1 < buf.len() || eof { 1 }
        else { 0 }
    } else { 0 }
}

pub(super) open spec fn delimiter_at(buf: Seq<u8>, at: int, width: int, eof: bool) -> bool {
    let first = eol(buf, at, eof);
    let second = eol(buf, at + first, eof);
    first > 0 && second > 0 && width == first + second
}

pub(super) open spec fn complete(buf: Seq<u8>, at: int, eof: bool) -> bool {
    let first = eol(buf, at, eof);
    first > 0 && eol(buf, at + first, eof) > 0
}
verus */

// Recognize CRLF as one ending, not two. A final CR stays undecided until
// the next byte or a clean EOF; dispatch cannot depend on HTTP chunking.
#[rustfmt::skip]
fn line_ending(buf: &[u8], at: usize, eof: bool) -> /* verus (width: verus */ usize /* verus ) verus */
/* verus
    ensures width as int == eol(buf@, at as int, eof),
        width > 0 ==> at as int + width as int <= buf@.len(),
verus */
{
    if at >= buf.len() {
        return 0;
    }
    let byte = buf[at];
    if byte == b'\n' && (at == 0 || buf[at - 1] != b'\r') {
        1
    } else if byte != b'\r' {
        0
    } else if at + 1 < buf.len() && buf[at + 1] == b'\n' {
        2
    } else if at + 1 < buf.len() || eof {
        1
    } else {
        0
    }
}

#[rustfmt::skip]
pub(super) fn first_boundary(buf: &[u8], eof: bool) -> /* verus (result: verus */ Option<(usize, usize)> /* verus ) verus */
/* verus
    ensures
        match result {
            Some((at, width)) =>
                at as int + width as int <= buf@.len() &&
                delimiter_at(buf@, at as int, width as int, eof) &&
                forall|j: int| 0 <= j < at ==> !complete(buf@, j, eof),
            None => forall|j: int| 0 <= j < buf@.len() ==> !complete(buf@, j, eof),
        },
verus */
{
    let mut at = 0;
    while at < buf.len()
    /* verus
        invariant
            at <= buf@.len(),
            forall|j: int| 0 <= j < at ==> !complete(buf@, j, eof),
        decreases buf@.len() - at,
    verus */
    {
        let first = line_ending(buf, at, eof);
        if first != 0 {
            let second = line_ending(buf, at + first, eof);
            if second != 0 {
                return Some((at, first + second));
            }
        }
        /* verus assert(!complete(buf@, at as int, eof)); verus */
        at += 1;
    }
    None
}

// Return exactly the bytes before the first delimiter, and retain every
// byte after it. A fragmented delimiter can't consume anything.
#[rustfmt::skip]
pub(super) fn take_frame(input: Vec<u8>, eof: bool) -> /* verus (parts: verus */ (Vec<u8>, Option<Vec<u8>>) /* verus ) verus */
/* verus
    ensures match parts.1 {
        None => parts.0@ == input@
            && forall|i: int| 0 <= i < input@.len() ==> !complete(input@, i, eof),
        Some(block) => {
            let prefix = block@.len() as int;
            let width = input@.len() - block@.len() - parts.0@.len();
            &&& delimiter_at(input@, prefix, width as int, eof)
            &&& forall|i: int| 0 <= i < prefix ==> !complete(input@, i, eof)
            &&& block@ == input@.take(prefix)
            &&& parts.0@ == input@.skip(prefix + width as int)
        },
    },
verus */
{
    let Some((at, width)) = first_boundary(input.as_slice(), eof) else {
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
