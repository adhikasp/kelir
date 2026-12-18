pub(super) struct Message {
    pub seq: u64,
    pub tool_result: bool,
}

/* verus
pub(super) open spec fn desired(len: int, keep: int) -> int {
    if keep < len { len - keep } else { 0 }
}

pub(super) open spec fn tool_at(messages: Seq<Message>, i: int) -> bool {
    0 <= i < messages.len() && messages[i].tool_result
}
verus */

// Retain at least the configured number of messages, extending the tail to
// include the assistant action when the candidate starts on a tool result.
#[rustfmt::skip]
pub(super) fn tail_start(messages: &[Message], keep: usize) -> /* verus (cut: verus */ usize /* verus ) verus */
/* verus
    ensures
        cut <= desired(messages@.len() as int, keep as int),
        cut == 0 || cut == messages@.len() || !messages@[cut as int].tool_result,
        forall|i: int| cut < i <= desired(messages@.len() as int, keep as int) ==>
            #[trigger] tool_at(messages@, i),
verus */
{
    let mut cut = if keep < messages.len() { messages.len() - keep } else { 0 };
    while cut > 0 && cut < messages.len() && messages[cut].tool_result
    /* verus
        invariant
            cut <= desired(messages@.len() as int, keep as int) <= messages@.len(),
            forall|i: int| cut < i <= desired(messages@.len() as int, keep as int) ==>
                #[trigger] tool_at(messages@, i),
        decreases cut,
    verus */
    {
        /* verus let ghost previous = cut as int; verus */
        cut -= 1;
        /* verus
        assert forall|i: int| cut < i <= desired(messages@.len() as int, keep as int)
            implies #[trigger] tool_at(messages@, i) by {
                if i == previous {
                    assert(messages@[previous].tool_result);
                } else {
                    assert(i > previous);
                    assert(tool_at(messages@, i));
                }
            }
        verus */
    }
    /* verus
    assert forall|i: int| cut < i <= desired(messages@.len() as int, keep as int)
        implies #[trigger] tool_at(messages@, i) by {
            assert(tool_at(messages@, i));
        }
    verus */
    cut
}

/* verus
pub(super) open spec fn no_orphan(messages: Seq<Message>, through: u64) -> bool {
    forall|i: int| #![auto] 0 <= i < messages.len()
        && messages[i].seq > through
        && (forall|j: int| 0 <= j < i ==> (#[trigger] messages[j]).seq <= through)
        ==> !messages[i].tool_result
}
verus */

// An existing summary is a floor: if the first surviving message after that
// floor is a tool result, include it in the summary rather than orphaning it.
#[rustfmt::skip]
pub(super) fn extend_past_results(messages: &[Message], floor: u64) -> /* verus (through: verus */ u64 /* verus ) verus */
/* verus
    ensures through >= floor, no_orphan(messages@, through),
verus */
{
    let mut through = floor;
    let mut i = 0;
    while i < messages.len()
    /* verus
        invariant
            i <= messages@.len(),
            through >= floor,
            forall|j: int| 0 <= j < i ==> (#[trigger] messages@[j]).seq <= through,
        decreases messages@.len() - i,
    verus */
    {
        let message = &messages[i];
        if message.seq > through {
            if !message.tool_result {
                /* verus
                assert forall|j: int| #![auto] 0 <= j < messages@.len()
                    && messages@[j].seq > through
                    && (forall|k: int| 0 <= k < j ==> (#[trigger] messages@[k]).seq <= through)
                    implies !messages@[j].tool_result by {
                    if j > i {
                        assert(messages@[i as int].seq <= through);
                    }
                    assert(j == i);
                }
                verus */
                return through;
            }
            through = message.seq;
        }
        i += 1;
    }
    through
}

pub(super) struct PinCandidate {
    pub seq: u64,
    pub human: bool,
}

/* verus
pub(super) open spec fn pins_for(users: Seq<PinCandidate>, i: int) -> Seq<u64>
    recommends 0 <= i <= users.len(),
    decreases i,
{
    if i <= 0 {
        Seq::empty()
    } else {
        let prev = pins_for(users, i - 1);
        if users[i - 1].seq == users[0].seq || users[i - 1].human {
            prev.push(users[i - 1].seq)
        } else {
            prev
        }
    }
}
verus */

// The first user event is the initial task even if it came from a non-human
// source; keep its sequence and every human message in input order.
#[rustfmt::skip]
pub(super) fn pins(users: &[PinCandidate]) -> /* verus (pinned: verus */ Vec<u64> /* verus ) verus */
/* verus ensures pinned@ == pins_for(users@, users@.len() as int), verus */
{
    let mut pinned = Vec::new();
    let mut i = 0;
    while i < users.len()
    /* verus
        invariant
            i <= users@.len(),
            pinned@ == pins_for(users@, i as int),
        decreases users@.len() - i,
    verus */
    {
        let user = &users[i];
        if user.seq == users[0].seq || user.human {
            pinned.push(user.seq);
        }
        /* verus reveal_with_fuel(pins_for, 2); verus */
        i += 1;
    }
    pinned
}
