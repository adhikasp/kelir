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

#[derive(Clone, Copy)]
pub(super) struct Request<T> {
    pub id: usize,
    pub compact: Option<T>,
}

pub(super) enum QueueEvent<T> {
    Requested(Request<T>),
    Settled { id: usize, queued: bool },
    Applied,
}

type Recovery<T> = (Vec<Request<T>>, Option<T>);

/* verus
pub(super) open spec fn first_request<T>(requests: Seq<Request<T>>, id: usize, i: int) -> bool {
    &&& 0 <= i < requests.len()
    &&& requests[i].id == id
    &&& forall|j: int| 0 <= j < i ==> (#[trigger] requests[j]).id != id
}
verus */

#[rustfmt::skip]
fn find_request<T>(requests: &[Request<T>], id: usize) -> /* verus (found: verus */ Option<usize> /* verus ) verus */
/* verus
    ensures match found {
        Some(i) => first_request(requests@, id, i as int),
        None => forall|j: int| 0 <= j < requests@.len() ==> (#[trigger] requests@[j]).id != id,
    },
verus */
{
    let mut i = 0;
    while i < requests.len()
    /* verus
        invariant i <= requests@.len(),
            forall|j: int| 0 <= j < i ==> (#[trigger] requests@[j]).id != id,
        decreases requests@.len() - i,
    verus */
    {
        if requests[i].id == id {
            return Some(i);
        }
        i += 1;
    }
    None
}

/* verus
pub(super) open spec fn queue_step<T>(
    before: (Seq<Request<T>>, Option<T>),
    after: (Seq<Request<T>>, Option<T>),
    command: QueueEvent<T>,
) -> bool {
    match command {
        QueueEvent::Requested(request) => after.0 == before.0.push(request) && after.1 == before.1,
        QueueEvent::Applied => after.0 == before.0 && after.1.is_none(),
        QueueEvent::Settled { id, queued } => {
            if exists|i: int| #[trigger] first_request(before.0, id, i) {
                exists|i: int| #[trigger] first_request(before.0, id, i)
                    && after.0 == before.0.remove(i)
                    && after.1 == if queued && before.0[i].compact.is_some() {
                        before.0[i].compact
                    } else { before.1 }
            } else { after == before }
        },
    }
}
verus */

// A settle consumes exactly one matching occurrence, even on failure.
// A late duplicate must not resurrect a compaction already applied.
#[rustfmt::skip]
fn apply_queue_event<T: Copy>(
    state: &mut Recovery<T>, command: &QueueEvent<T>,
) /* verus -> (result: ()) verus */
/* verus
    ensures queue_step((old(state).0@, old(state).1), (final(state).0@, final(state).1), *command),
verus */
{
    match command {
        QueueEvent::Requested(request) => state.0.push(*request),
        QueueEvent::Applied => state.1 = None,
        QueueEvent::Settled { id, queued } => {
            if let Some(i) = find_request(&state.0, *id) {
                let request = state.0.remove(i);
                if *queued && request.compact.is_some() {
                    state.1 = request.compact;
                }
                /* verus
                assert(exists|j: int| #[trigger] first_request(old(state).0@, *id, j)
                    && state.0@ == old(state).0@.remove(j)
                    && state.1 == if *queued && old(state).0@[j].compact.is_some() {
                        old(state).0@[j].compact
                    } else { old(state).1 }) by {
                    assert(first_request(old(state).0@, *id, i as int));
                }
                verus */
            }
        }
    }
}

/* verus
pub(super) open spec fn queue_trace<T>(
    commands: Seq<QueueEvent<T>>, trace: Seq<(Seq<Request<T>>, Option<T>)>,
    count: int, start: (Seq<Request<T>>, Option<T>), end: (Seq<Request<T>>, Option<T>),
) -> bool {
    &&& 0 <= count <= commands.len()
    &&& trace.len() == count + 1
    &&& trace[0] == start
    &&& trace[count] == end
    &&& forall|j: int| 0 <= j < count ==> queue_step(trace[j], trace[j + 1], #[trigger] commands[j])
}
verus */

#[rustfmt::skip]
pub(super) fn replay_queue<T: Copy>(
    state: &mut Recovery<T>, commands: &[QueueEvent<T>],
) /* verus -> (result: ()) verus */
/* verus
    ensures exists|trace: Seq<(Seq<Request<T>>, Option<T>)>|
        #[trigger] queue_trace(commands@, trace, commands@.len() as int,
            (old(state).0@, old(state).1), (final(state).0@, final(state).1)),
verus */
{
    let mut i = 0;
    /* verus let ghost mut trace = seq![(old(state).0@, old(state).1)]; verus */
    while i < commands.len()
    /* verus
        invariant queue_trace(commands@, trace, i as int,
            (old(state).0@, old(state).1), (state.0@, state.1)),
        decreases commands@.len() - i,
    verus */
    {
        /* verus let ghost prior = trace; verus */
        apply_queue_event(state, &commands[i]);
        /* verus
        proof { trace = prior.push((state.0@, state.1)); }
        assert forall|j: int| 0 <= j <= i implies
            queue_step(trace[j], trace[j + 1], #[trigger] commands[j]) by {
            if j < i {
                assert(queue_step(prior[j], prior[j + 1], commands@[j]));
            }
        }
        verus */
        i += 1;
    }
    /* verus
    assert(exists|witness: Seq<(Seq<Request<T>>, Option<T>)>|
        #[trigger] queue_trace(commands@, witness, commands@.len() as int,
            (old(state).0@, old(state).1), (state.0@, state.1))) by {
        assert(i == commands@.len());
        assert(queue_trace(commands@, trace, commands@.len() as int,
            (old(state).0@, old(state).1), (state.0@, state.1)));
    }
    verus */
}
