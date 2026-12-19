pub(super) enum TurnStatus {
    Terminated,
    Failed { retryable: bool },
    Complete,
}

pub(super) enum Next {
    JournalFailure,
    End,
    Retry(u32),
    Drain,
}

/* verus
pub(super) open spec fn may_retry(resumed: bool, retryable: bool, retries: u32, limit: u32) -> bool {
    resumed && retryable && retries as int + 1 < limit as int
}
verus */

// Stop wins over retry. A failed foreground turn is only replayed after
// resume, for retryable failures and while the attempt budget permits.
#[rustfmt::skip]
pub(super) fn after_turn(
    status: TurnStatus, saved: bool, keep: bool, resumed: bool, retries: u32, limit: u32,
) -> /* verus (next: verus */ Next /* verus ) verus */
/* verus
    ensures
        matches!(next, Next::JournalFailure) == !saved,
        saved ==> match status {
            TurnStatus::Terminated => matches!(next, Next::End),
            TurnStatus::Complete => matches!(next, Next::Drain),
            TurnStatus::Failed { retryable } => match next {
                Next::JournalFailure => false,
                Next::End => !keep && !may_retry(resumed, retryable, retries, limit),
                Next::Retry(count) => !keep && may_retry(resumed, retryable, retries, limit)
                    && count as int == retries as int + 1,
                Next::Drain => keep,
            },
        },
verus */
{
    if !saved {
        return Next::JournalFailure;
    }
    let retryable = match status {
        TurnStatus::Terminated => return Next::End,
        TurnStatus::Complete => return Next::Drain,
        TurnStatus::Failed { retryable } => retryable,
    };
    if keep {
        return Next::Drain;
    }
    // Comparing against the final slot first also handles an exhausted
    // integer counter or a one-attempt policy without computing retries + 1.
    if resumed && retryable && limit > 0 && retries < limit - 1 {
        return Next::Retry(retries + 1);
    }
    Next::End
}

#[rustfmt::skip]
pub(super) fn finished_resume(
    resumed: bool, has_work: bool, keep: bool,
) -> /* verus (report_only: verus */ bool /* verus ) verus */
/* verus
    ensures report_only == (resumed && !(has_work || keep)),
verus */
{
    resumed && !has_work && !keep
}
