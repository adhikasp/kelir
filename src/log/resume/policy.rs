// The executable recovery planner; scripts/verify-policies.sh checks this exact
// body with Verus, activating the contracts Rust sees as comments.

pub(super) struct Pending<T> {
    pub key: usize,
    pub payload: T,
    pub started: bool,
}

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
pub(super) open spec fn first_match<T>(open: &[Pending<T>], key: usize, fresh_only: bool, index: int) -> bool {
    &&& 0 <= index < open@.len()
    &&& eligible(open@[index], key, fresh_only)
    &&& forall|j: int| 0 <= j < index ==> !eligible(#[trigger] open@[j], key, fresh_only)
}

pub(super) open spec fn eligible<T>(candidate: Pending<T>, key: usize, fresh_only: bool) -> bool {
    candidate.key == key && (!fresh_only || !candidate.started)
}

pub(super) open spec fn no_match<T>(open: &[Pending<T>], key: usize, fresh_only: bool) -> bool {
    forall|j: int| 0 <= j < open@.len() ==> !eligible(#[trigger] open@[j], key, fresh_only)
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
                Action::MarkStarted { index } => first_match(open, key, true, index as int),
                Action::Append { started } => started && no_match(open, key, true),
                _ => false,
            },
            Event::Settled => match result {
                Action::Remove { index } => first_match(open, key, false, index as int),
                Action::Ignore => no_match(open, key, false),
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
            /* verus assert(first_match(open, key, fresh_only, index as int)); verus */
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
