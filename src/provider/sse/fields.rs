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

// Input has already had its trailing CR removed. Only the two exact field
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
