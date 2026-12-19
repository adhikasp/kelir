// Deterministic decisions after applying a session boundary.

pub(super) enum Phase<R> {
    BeforeStep,
    AfterTools {
        end: bool,
        stopped: Option<R>,
    },
    AfterAnswer {
        messages: usize,
        steps: u32,
        job_cap: Option<u32>,
    },
}

pub(super) enum Decision<R> {
    Continue,
    End,
    Stop(R),
    Pause(u32),
    Done,
}

/* verus
pub(super) open spec fn reached(steps: u32, cap: Option<u32>) -> bool {
    cap.is_some() && steps >= cap.unwrap()
}
verus */

// Ending takes priority over stopping. A stop decided while tools were
// running wins over a later boundary stop; a newly injected message beats
// a completed answer, including one on the last allowed job step.
#[rustfmt::skip]
pub(super) fn decide<R>(
    phase: Phase<R>, end: bool, stopped: Option<R>,
) -> /* verus (decision: verus */ Decision<R> /* verus ) verus */
/* verus
    ensures
        if end {
            decision == Decision::End
        } else {
            match phase {
                Phase::AfterTools { end: batch_end, stopped: batch_stop } =>
                    if batch_end { decision == Decision::End }
                    else if let Some(reason) = batch_stop { decision == Decision::Stop(reason) }
                    else if let Some(reason) = stopped { decision == Decision::Stop(reason) }
                    else { decision == Decision::Continue },
                Phase::BeforeStep =>
                    if let Some(reason) = stopped { decision == Decision::Stop(reason) }
                    else { decision == Decision::Continue },
                Phase::AfterAnswer { messages, steps, job_cap } =>
                    if let Some(reason) = stopped { decision == Decision::Stop(reason) }
                    else if messages > 0 { decision == Decision::Continue }
                    else if reached(steps, job_cap) { decision == Decision::Pause(job_cap.unwrap()) }
                    else { decision == Decision::Done },
            }
        },
verus */
{
    if end {
        return Decision::End;
    }
    match phase {
        Phase::AfterTools { end: true, .. } => return Decision::End,
        Phase::AfterTools { stopped: Some(reason), .. } => return Decision::Stop(reason),
        _ => {}
    }
    if let Some(reason) = stopped {
        return Decision::Stop(reason);
    }
    match phase {
        Phase::AfterAnswer { messages: 0, steps, job_cap } => match job_cap {
            Some(cap) if steps >= cap => Decision::Pause(cap),
            _ => Decision::Done,
        },
        _ => Decision::Continue,
    }
}
