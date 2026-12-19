pub(crate) struct Slot<T, R, D> {
    pub result: Option<T>,
    pub forced: Option<R>,
    pub deadline: Option<D>,
}

impl<T, R, D> Slot<T, R, D> {
    pub(super) fn empty() -> Self {
        Self {
            result: None,
            forced: None,
            deadline: None,
        }
    }
}

// Completion and timeout compete for one result. A late completion cannot
// overwrite the timeout, double-settle a call or change its stop reason.
#[rustfmt::skip]
pub(super) fn settle<T, R, D>(slot: &mut Slot<T, R, D>, result: T) -> /* verus (changed: verus */ bool /* verus ) verus */
/* verus
    ensures
        changed == old(slot).result.is_none(),
        final(slot).forced == old(slot).forced,
        if changed { final(slot).result == Some(result) && final(slot).deadline.is_none() }
        else { *final(slot) == *old(slot) },
verus */
{
    if slot.result.is_some() {
        return false;
    }
    slot.result = Some(result);
    slot.deadline = None;
    true
}

// Pending calls can get a grace period even before a process appears.
// A repeated stop may update the deadline but not the first stop reason.
#[rustfmt::skip]
pub(super) fn request_stop<T, R, D>(slot: &mut Slot<T, R, D>, reason: Option<R>, deadline: D) -> /* verus (changed: verus */ bool /* verus ) verus */
/* verus
    ensures
        changed == old(slot).result.is_none(),
        final(slot).result == old(slot).result,
        if changed {
            final(slot).deadline == Some(deadline)
            && final(slot).forced == if old(slot).forced.is_some() { old(slot).forced } else { reason }
        } else { *final(slot) == *old(slot) },
verus */
{
    if slot.result.is_some() {
        return false;
    }
    if slot.forced.is_none() {
        slot.forced = reason;
    }
    slot.deadline = Some(deadline);
    true
}

// Catch a child that only registered its process after the cancellation.
#[rustfmt::skip]
pub(super) fn force_pending<T, R, D>(slot: &mut Slot<T, R, D>, reason: R) -> /* verus (changed: verus */ bool /* verus ) verus */
/* verus
    ensures
        changed == (old(slot).result.is_none() && old(slot).deadline.is_some()
                     && old(slot).forced.is_none()),
        final(slot).result == old(slot).result,
        final(slot).deadline == old(slot).deadline,
        final(slot).forced == if changed { Some(reason) } else { old(slot).forced },
verus */
{
    if slot.result.is_some() || slot.deadline.is_none() || slot.forced.is_some() {
        return false;
    }
    slot.forced = Some(reason);
    true
}

// Continue polling only while there is a result left to settle.
#[rustfmt::skip]
pub(super) fn has_pending<T, R, D>(slots: &[Slot<T, R, D>]) -> /* verus (pending: verus */ bool /* verus ) verus */
/* verus
    ensures pending == (exists|i: int| 0 <= i < slots@.len() && (#[trigger] slots@[i]).result.is_none()),
verus */
{
    let mut i = 0;
    while i < slots.len()
    /* verus
        invariant i <= slots@.len(),
            forall|j: int| 0 <= j < i ==> (#[trigger] slots@[j]).result.is_some(),
        decreases slots@.len() - i,
    verus */
    {
        if slots[i].result.is_none() {
            /* verus assert(exists|j: int| 0 <= j < slots@.len() && (#[trigger] slots@[j]).result.is_none()) by {
                assert(slots@[i as int].result.is_none());
            } verus */
            return true;
        }
        i += 1;
    }
    false
}

pub(super) enum Report<'a, T, R> {
    Finished(T),
    Forced(R, Option<T>),
    Skipped(&'a R),
    Missing,
}

// One consumed slot yields one report. Running calls retain their first
// stop reason, even if an ordinary completion won the worker race.
#[rustfmt::skip]
pub(super) fn into_report<'a, T, R, D>(slot: Slot<T, R, D>, batch_stop: Option<&'a R>) -> /* verus (report: verus */ Report<'a, T, R> /* verus ) verus */
/* verus
    ensures report == if let Some(reason) = slot.forced { Report::Forced(reason, slot.result) }
                      else if let Some(result) = slot.result { Report::Finished(result) }
                      else if let Some(reason) = batch_stop { Report::Skipped(reason) }
                      else { Report::Missing },
verus */
{
    if let Some(reason) = slot.forced {
        Report::Forced(reason, slot.result)
    } else if let Some(result) = slot.result {
        Report::Finished(result)
    } else if let Some(reason) = batch_stop {
        Report::Skipped(reason)
    } else {
        Report::Missing
    }
}
