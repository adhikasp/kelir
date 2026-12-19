use super::policy::*;

#[test]
fn a_late_completion_cannot_replace_a_settled_result_or_stop_a_sibling() {
    let mut slots: [Slot<&str, &str, u32>; 2] = [Slot::empty(), Slot::empty()];
    assert!(has_pending(&slots));
    assert!(request_stop(&mut slots[0], Some("first reason"), 10));
    assert!(request_stop(&mut slots[0], Some("repeated"), 12));
    assert_eq!(slots[0].forced, Some("first reason"));
    assert_eq!(slots[0].deadline, Some(12));
    assert!(settle(&mut slots[0], "timed out"));
    assert!(!settle(&mut slots[0], "late success"));
    assert!(!request_stop(&mut slots[0], Some("too late"), 13));
    assert_eq!(slots[0].result, Some("timed out"));
    assert_eq!(slots[0].deadline, None);
    assert_eq!(slots[1].forced, None);
    assert_eq!(slots[1].deadline, None);
    assert!(has_pending(&slots));
    assert!(settle(&mut slots[1], "normal success"));
    assert!(!has_pending(&slots));
}

#[test]
fn a_late_process_can_only_be_stopped_with_an_existing_pending_deadline() {
    let mut slot: Slot<&str, &str, u32> = Slot::empty();
    assert!(!force_pending(&mut slot, "unrequested"));
    assert!(request_stop(&mut slot, None, 3));
    assert!(force_pending(&mut slot, "late process"));
    assert!(!force_pending(&mut slot, "different reason"));
    assert!(settle(&mut slot, "stopped"));
    assert!(!force_pending(&mut slot, "settled"));
    assert_eq!(slot.forced, Some("late process"));
}

#[test]
fn publishing_preserves_terminal_result_and_stop_precedence() {
    for completed in [None, Some(42)] {
        for forced in [None, Some("stop this call")] {
            for batch_stop in [None, Some("stop the batch")] {
                let slot = Slot {
                    result: completed,
                    forced,
                    deadline: Some(17),
                };
                match into_report(slot, batch_stop.as_ref()) {
                    Report::Forced(reason, result) => {
                        assert_eq!(Some(reason), forced);
                        assert_eq!(result, completed);
                    }
                    Report::Finished(result) => {
                        assert!(forced.is_none());
                        assert_eq!(Some(result), completed);
                    }
                    Report::Skipped(reason) => {
                        assert!(forced.is_none() && completed.is_none());
                        assert_eq!(Some(*reason), batch_stop);
                    }
                    Report::Missing => {
                        assert!(forced.is_none() && completed.is_none() && batch_stop.is_none());
                    }
                }
            }
        }
    }
}
