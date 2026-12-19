pub(super) enum Field {
    Data(usize),
    Event(usize),
}

/* verus
pub(super) open spec fn exact_field(line: Seq<u8>, name: Seq<u8>) -> bool {
    name.len() <= line.len()
    && line.take(name.len() as int) == name
    && (line.len() == name.len() || line[name.len() as int] == 58)
}

pub(super) open spec fn payload_start(line: Seq<u8>, name_len: int) -> int {
    if line.len() == name_len { name_len }
    else if line.len() > name_len + 1 && line[name_len + 1] == 32 { name_len + 2 }
    else { name_len + 1 }
}
verus */

// Input is one line without the line ending. Only the two exact field
// names carry data. The payload starts after the colon and at most one space.
#[rustfmt::skip]
pub(super) fn parse_field(line: &[u8]) -> /* verus (field: verus */ Option<Field> /* verus ) verus */
/* verus
    ensures
        match field {
            Some(Field::Data(at)) =>
                at <= line@.len() && exact_field(line@, seq![100u8, 97u8, 116u8, 97u8])
                && at as int == payload_start(line@, 4),
            Some(Field::Event(at)) =>
                at <= line@.len() && exact_field(line@, seq![101u8, 118u8, 101u8, 110u8, 116u8])
                && at as int == payload_start(line@, 5),
            None => !exact_field(line@, seq![100u8, 97u8, 116u8, 97u8])
                && !exact_field(line@, seq![101u8, 118u8, 101u8, 110u8, 116u8]),
        },
verus */
{
    let len = line.len();
    let data = len >= 4
        && line[0] == b'd'
        && line[1] == b'a'
        && line[2] == b't'
        && line[3] == b'a'
        && (len == 4 || line[4] == b':');
    let event = len >= 5
        && line[0] == b'e'
        && line[1] == b'v'
        && line[2] == b'e'
        && line[3] == b'n'
        && line[4] == b't'
        && (len == 5 || line[5] == b':');
    /* verus
    if len >= 4 {
        assert((line@.take(4) =~= seq![100u8, 97u8, 116u8, 97u8])
            == (line@[0] == 100 && line@[1] == 97 && line@[2] == 116 && line@[3] == 97)) by {
            if line@[0] == 100 && line@[1] == 97 && line@[2] == 116 && line@[3] == 97 {
                vstd::assert_seqs_equal!(line@.take(4), seq![100u8, 97u8, 116u8, 97u8]);
            }
        }
    }
    if len >= 5 {
        assert((line@.take(5) =~= seq![101u8, 118u8, 101u8, 110u8, 116u8])
            == (line@[0] == 101 && line@[1] == 118 && line@[2] == 101 && line@[3] == 110 && line@[4] == 116)) by {
            if line@[0] == 101 && line@[1] == 118 && line@[2] == 101 && line@[3] == 110 && line@[4] == 116 {
                vstd::assert_seqs_equal!(line@.take(5), seq![101u8, 118u8, 101u8, 110u8, 116u8]);
            }
        }
    }
    verus */
    if !data && !event {
        return None;
    }
    let name_end = if data { 4 } else { 5 };
    let start = if len == name_end {
        name_end
    } else {
        let after_colon = name_end + 1;
        if after_colon < len && line[after_colon] == b' ' {
            after_colon + 1
        } else {
            after_colon
        }
    };
    Some(if data { Field::Data(start) } else { Field::Event(start) })
}

// WHATWG UTF-8 decoding ignores at most one signature, only at stream start.
#[rustfmt::skip]
pub(super) fn bom_end(block: &[u8], first: bool) -> /* verus (offset: verus */ usize /* verus ) verus */
/* verus
    ensures offset <= block@.len(),
        offset == if first && block@.len() >= 3
            && block@[0] == 239 && block@[1] == 187 && block@[2] == 191 { 3usize } else { 0usize },
verus */
{
    if first && block.len() >= 3 && block[0] == 0xef && block[1] == 0xbb && block[2] == 0xbf {
        3
    } else {
        0
    }
}

pub(super) struct Projection {
    pub data: Vec<(usize, usize)>,
    pub event: Option<(usize, usize)>,
}

/* verus
pub(super) open spec fn is_data(line: Seq<u8>) -> bool {
    exact_field(line, seq![100u8, 97u8, 116u8, 97u8])
}

pub(super) open spec fn is_event(line: Seq<u8>) -> bool {
    exact_field(line, seq![101u8, 118u8, 101u8, 110u8, 116u8])
}

pub(super) open spec fn projected(lines: Seq<&[u8]>, data: Seq<(usize, usize)>,
    event: Option<(usize, usize)>, through: int) -> bool
{
    &&& 0 <= through <= lines.len()
    &&& forall|k: int| 0 <= k < data.len() ==> {
        let (line, start) = #[trigger] data[k];
        &&& line < through
        &&& is_data(lines[line as int]@)
        &&& start as int == payload_start(lines[line as int]@, 4)
        &&& start <= lines[line as int]@.len()
    }
    &&& forall|j: int| 0 <= j < through && #[trigger] is_data(lines[j]@)
        ==> exists|k: int| 0 <= k < data.len() && (#[trigger] data[k]).0 == j
    &&& forall|k: int, j: int| 0 <= k < j < data.len()
        ==> (#[trigger] data[k]).0 < (#[trigger] data[j]).0
    &&& match event {
        None => forall|j: int| 0 <= j < through ==> !#[trigger] is_event(lines[j]@),
        Some((line, start)) => {
            &&& line < through
            &&& is_event(lines[line as int]@)
            &&& start as int == payload_start(lines[line as int]@, 5)
            &&& start <= lines[line as int]@.len()
            &&& forall|j: int| line < j < through ==> !#[trigger] is_event(lines[j]@)
        },
    }
}
verus */

// For a complete block, select each data slice exactly once and in wire order.
// Empty values still count; the last event field wins. No copies of the bytes.
#[rustfmt::skip]
pub(super) fn project(lines: &[&[u8]]) -> /* verus (parts: verus */ Projection /* verus ) verus */
/* verus
    ensures projected(lines@, parts.data@, parts.event, lines@.len() as int),
verus */
{
    let mut parts = Projection { data: Vec::new(), event: None };
    let mut index = 0;
    while index < lines.len()
    /* verus
        invariant projected(lines@, parts.data@, parts.event, index as int),
        decreases lines@.len() - index,
    verus */
    {
        /* verus
        let ghost data_before = parts.data@;
        let ghost event_before = parts.event;
        verus */
        let line = lines[index];
        let field = parse_field(line);
        match field {
            Some(Field::Data(start)) => parts.data.push((index, start)),
            Some(Field::Event(start)) => parts.event = Some((index, start)),
            None => {}
        }
        /* verus
        assert(!(is_data(line@) && is_event(line@))) by {
            if is_data(line@) && is_event(line@) {
                assert(line@.take(4)[0] == line@[0]);
                assert(line@.take(5)[0] == line@[0]);
            }
        }
        assert forall|k: int| 0 <= k < parts.data@.len() implies {
            let (at, start) = #[trigger] parts.data@[k];
            &&& at < index + 1
            &&& is_data(lines@[at as int]@)
            &&& start as int == payload_start(lines@[at as int]@, 4)
            &&& start <= lines@[at as int]@.len()
        } by {
            if k < data_before.len() { assert(parts.data@[k] == data_before[k]); }
        }
        assert forall|j: int| 0 <= j < index + 1 && #[trigger] is_data(lines@[j]@)
            implies exists|k: int| 0 <= k < parts.data@.len() && (#[trigger] parts.data@[k]).0 == j by {
            if j < index {
                let k = choose|k: int| 0 <= k < data_before.len() && (#[trigger] data_before[k]).0 == j;
                assert(parts.data@[k] == data_before[k]);
            } else {
                assert(parts.data@[data_before.len() as int].0 == j);
            }
        }
        assert forall|k: int, j: int| 0 <= k < j < parts.data@.len()
            implies (#[trigger] parts.data@[k]).0 < (#[trigger] parts.data@[j]).0 by {
            assert(parts.data@[k] == data_before[k]);
            if j < data_before.len() { assert(parts.data@[j] == data_before[j]); }
        }
        assert(!is_event(line@) ==> parts.event == event_before);
        assert(projected(lines@, parts.data@, parts.event, index as int + 1));
        verus */
        index += 1;
    }
    parts
}
