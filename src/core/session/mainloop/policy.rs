pub(super) enum Next {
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
    terminated: bool, failed: bool, keep: bool, resumed: bool,
    retryable: bool, retries: u32, limit: u32,
) -> /* verus (next: verus */ Next /* verus ) verus */
/* verus
    ensures
        match next {
            Next::End => terminated || (failed && !keep
                && !may_retry(resumed, retryable, retries, limit)),
            Next::Retry(count) => !terminated && failed && !keep
                && may_retry(resumed, retryable, retries, limit)
                && count as int == retries as int + 1,
            Next::Drain => !terminated && (!failed || keep),
        },
verus */
{
    if terminated {
        return Next::End;
    }
    if !failed || keep {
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
    resumed: bool, in_flight: bool, has_task: bool, keep: bool,
) -> /* verus (report_only: verus */ bool /* verus ) verus */
/* verus
    ensures report_only == (resumed && !(in_flight || has_task || keep)),
verus */
{
    resumed && !in_flight && !has_task && !keep
}
