// The executable recovery planner; scripts/verify-policies.sh checks this exact
// body with Verus, activating the contracts Rust sees as comments.

pub(super) struct Pending<T> {
    pub key: usize,
    pub payload: T,
    pub started: bool,
}

#[derive(Clone, Copy)]
pub(super) enum Event {
    Requested,
    Started,
    Settled,
}

pub(super) enum Action {
    Append { started: bool },
    MarkStarted { index: usize },
    Remove { index: usize },
    Ignore,
}

/* verus
pub(super) open spec fn first_match<T>(open: Seq<Pending<T>>, key: usize, fresh_only: bool, index: int) -> bool {
    &&& 0 <= index < open.len()
    &&& eligible(open[index], key, fresh_only)
    &&& forall|j: int| 0 <= j < index ==> !eligible(#[trigger] open[j], key, fresh_only)
}

pub(super) open spec fn eligible<T>(candidate: Pending<T>, key: usize, fresh_only: bool) -> bool {
    candidate.key == key && (!fresh_only || !candidate.started)
}

pub(super) open spec fn no_match<T>(open: Seq<Pending<T>>, key: usize, fresh_only: bool) -> bool {
    forall|j: int| 0 <= j < open.len() ==> !eligible(#[trigger] open[j], key, fresh_only)
}
verus */

/// Choose the first eligible pending occurrence, preserving log order even when
/// a provider reuses an id. A settlement never creates a pending occurrence.
#[rustfmt::skip]
pub(super) fn plan<T>(open: &[Pending<T>], key: usize, event: Event) -> /* verus (result: verus */ Action /* verus ) verus */
/* verus
    ensures
        match event {
            Event::Requested => match result {
                Action::Append { started } => !started,
                _ => false,
            },
            Event::Started => match result {
                Action::MarkStarted { index } => first_match(open@, key, true, index as int),
                Action::Append { started } => started && no_match(open@, key, true),
                _ => false,
            },
            Event::Settled => match result {
                Action::Remove { index } => first_match(open@, key, false, index as int),
                Action::Ignore => no_match(open@, key, false),
                _ => false,
            },
        },
verus */
{
    let fresh_only = match event {
        Event::Requested => return Action::Append { started: false },
        Event::Started => true,
        Event::Settled => false,
    };
    let mut index = 0;
    while index < open.len()
    /* verus
        invariant
            index <= open@.len(),
            match event { Event::Started => fresh_only, Event::Settled => !fresh_only, _ => false },
            forall|j: int| 0 <= j < index ==> !eligible(#[trigger] open@[j], key, fresh_only),
        decreases open@.len() - index,
    verus */
    {
        let candidate = &open[index];
        if candidate.key == key && (!fresh_only || !candidate.started) {
            /* verus assert(first_match(open@, key, fresh_only, index as int)); verus */
            return if fresh_only {
                Action::MarkStarted { index }
            } else {
                Action::Remove { index }
            };
        }
        index += 1;
    }
    if fresh_only {
        Action::Append { started: true }
    } else {
        Action::Ignore
    }
}

/* verus
pub(super) open spec fn removal<T>(before: Seq<Pending<T>>, after: Seq<Pending<T>>, key: usize) -> bool {
    if no_match(before, key, false) {
        after == before
    } else {
        exists|i: int| #[trigger] first_match(before, key, false, i)
            && after == before.remove(i)
    }
}

pub(super) open spec fn starting<T>(before: Seq<Pending<T>>, after: Seq<Pending<T>>, key: usize, payload: T) -> bool {
    if no_match(before, key, true) {
        after == before.push(Pending { key, payload, started: true })
    } else {
        exists|i: int| #[trigger] first_match(before, key, true, i)
            && after == before.update(i, Pending { key, payload: before[i].payload, started: true })
    }
}
verus */

// Apply the production recovery plan without reordering sibling calls or
// allowing a duplicate settlement to create another unresolved occurrence.
#[rustfmt::skip]
pub(super) fn replay_one<T>(open: &mut Vec<Pending<T>>, key: usize, event: Event, payload: T) /* verus -> (result: ()) verus */
/* verus
    ensures match event {
        Event::Requested =>
            final(open)@ == old(open)@.push(Pending { key, payload, started: false }),
        Event::Started => starting(old(open)@, final(open)@, key, payload),
        Event::Settled => removal(old(open)@, final(open)@, key),
    },
verus */
{
    match plan(open, key, event) {
        Action::Append { started } => open.push(Pending { key, payload, started }),
        Action::MarkStarted { index } => {
            open[index].started = true;
            /* verus assert(starting(old(open)@, open@, key, payload)) by {
                assert(first_match(old(open)@, key, true, index as int));
            } verus */
        }
        Action::Remove { index } => {
            open.remove(index);
            /* verus assert(removal(old(open)@, open@, key)) by {
                assert(first_match(old(open)@, key, false, index as int));
            } verus */
        }
        Action::Ignore => {}
    }
}

pub(super) enum Journal<T> {
    Tool {
        key: usize,
        event: Event,
        payload: T,
    },
    Position(Marker),
}

/* verus
pub(super) open spec fn matches_replay<T>(
    before: (Seq<Pending<T>>, Position), after: (Seq<Pending<T>>, Position), command: Journal<T>,
) -> bool {
    match command {
        Journal::Tool { key, event, payload } => after.1 == before.1 && match event {
            Event::Requested =>
                after.0 == before.0.push(Pending { key, payload, started: false }),
            Event::Started => starting(before.0, after.0, key, payload),
            Event::Settled => removal(before.0, after.0, key),
        },
        Journal::Position(marker) => after.0 == before.0 && after.1 == advance(before.1, marker),
    }
}

pub(super) open spec fn exact_trace<T>(
    commands: Seq<Journal<T>>, trace: Seq<(Seq<Pending<T>>, Position)>, count: int,
    input: (Seq<Pending<T>>, Position), output: (Seq<Pending<T>>, Position),
) -> bool {
    &&& 0 <= count <= commands.len()
    &&& trace.len() == count + 1
    &&& trace[0] == input
    &&& trace[count] == output
    &&& forall|j: int| 0 <= j < count ==>
        matches_replay(trace[j], trace[j + 1], #[trigger] commands[j])
}
verus */

// Both the tool occurrences and the resume cursor are reduced in journal order.
// The result of one bounded chunk is the input to the next.
#[rustfmt::skip]
pub(super) fn replay<T: Copy>(
    open: &mut Vec<Pending<T>>, position: &mut Position, commands: &[Journal<T>],
) /* verus -> (result: ()) verus */
/* verus
    ensures exists|trace: Seq<(Seq<Pending<T>>, Position)>|
        #[trigger] exact_trace(commands@, trace, commands@.len() as int,
            (old(open)@, *old(position)), (final(open)@, *final(position))),
verus */
{
    let mut i = 0;
    /* verus let ghost mut trace = seq![(old(open)@, *old(position))]; verus */
    while i < commands.len()
    /* verus
        invariant exact_trace(commands@, trace, i as int,
            (old(open)@, *old(position)), (open@, *position)),
        decreases commands@.len() - i,
    verus */
    {
        /* verus
        let ghost prior = trace;
        let ghost before = (open@, *position);
        verus */
        match &commands[i] {
            Journal::Tool { key, event, payload } => replay_one(open, *key, *event, *payload),
            Journal::Position(marker) => note(position, *marker),
        }
        /* verus
        assert(matches_replay(before, (open@, *position), commands@[i as int]));
        proof { trace = prior.push((open@, *position)); }
        assert forall|j: int| 0 <= j <= i implies
            matches_replay(trace[j], trace[j + 1], #[trigger] commands@[j]) by {
            if j < i {
                assert(matches_replay(prior[j], prior[j + 1], commands@[j]));
            }
        }
        verus */
        i += 1;
    }
    /* verus
    assert(exists|witness: Seq<(Seq<Pending<T>>, Position)>|
        #[trigger] exact_trace(commands@, witness, commands@.len() as int,
            (old(open)@, *old(position)), (open@, *position))) by {
        assert(i == commands@.len());
        assert(exact_trace(commands@, trace, commands@.len() as int,
            (old(open)@, *old(position)), (open@, *position)));
    }
    verus */
}

#[derive(Clone, Copy)]
pub(super) enum Marker {
    Activity,
    Step(u32),
    TurnEnded { resumable: bool },
    SessionEnded,
}

#[derive(Default)]
pub(super) struct Position {
    pub step: u32,
    pub turns: u32,
    pub active: bool,
    pub last_resumable: bool,
    pub closed: bool,
}

/* verus
pub(super) open spec fn advance(before: Position, marker: Marker) -> Position {
    match marker {
        Marker::Step(number) => Position {
            active: true,
            step: if number > before.step { number } else { before.step },
            ..before
        },
        Marker::Activity => Position { active: true, ..before },
        Marker::TurnEnded { resumable } => Position {
            turns: if before.turns == u32::MAX { 0 } else { (before.turns + 1) as u32 },
            active: false,
            last_resumable: resumable,
            ..before
        },
        Marker::SessionEnded => Position { closed: true, ..before },
    }
}
verus */

// The resume decision, highest provider step, and count of completed turns
// are derived together from the same ordered journal.
#[rustfmt::skip]
pub(super) fn note(position: &mut Position, marker: Marker) /* verus -> (result: ()) verus */
/* verus
    ensures *final(position) == advance(*old(position), marker),
verus */
{
    match marker {
        Marker::Step(number) => {
            position.step = position.step.max(number);
            position.active = true;
        }
        Marker::Activity => position.active = true,
        Marker::TurnEnded { resumable } => {
            position.turns = if position.turns == u32::MAX { 0 } else { position.turns + 1 };
            position.active = false;
            position.last_resumable = resumable;
        }
        Marker::SessionEnded => position.closed = true,
    }
}
