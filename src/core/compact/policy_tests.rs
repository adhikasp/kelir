use super::policy::*;

#[test]
fn matches_previous_compaction_boundary_across_small_histories() {
    for len in 0..=5 {
        // Include duplicate and unordered sequence numbers: the kernel does not
        // assume the decoder has already rejected or repaired the history.
        for mut encoded in 0..6_usize.pow(len) {
            let messages: Vec<_> = (0..len)
                .map(|_| {
                    let message = Message {
                        seq: (encoded % 3) as u64,
                        tool_result: encoded % 6 >= 3,
                    };
                    encoded /= 6;
                    message
                })
                .collect();
            for keep in 0..=len as usize + 1 {
                for floor in 0..=3 {
                    let mut old_cut = messages.len().saturating_sub(keep);
                    while old_cut > 0 && old_cut < messages.len() && messages[old_cut].tool_result {
                        old_cut -= 1;
                    }
                    let cut = tail_start(&messages, keep);
                    assert_eq!(cut, old_cut);
                    if cut != 0 {
                        let start = messages[cut - 1].seq.max(floor);
                        let mut old_through = start;
                        while let Some(next) = messages.iter().find(|m| m.seq > old_through) {
                            if !next.tool_result {
                                break;
                            }
                            old_through = next.seq;
                        }
                        assert_eq!(extend_past_results(&messages, start), old_through);
                    }
                }
            }
        }
    }
}

#[test]
fn keeps_the_first_task_and_each_human_prompt_in_log_order() {
    let users = [
        PinCandidate {
            seq: 2,
            human: false,
        },
        PinCandidate {
            seq: 3,
            human: false,
        },
        PinCandidate {
            seq: 5,
            human: true,
        },
        PinCandidate {
            seq: 7,
            human: true,
        },
    ];
    assert_eq!(pins(&[]), Vec::<u64>::new());
    assert_eq!(pins(&users), vec![2, 5, 7]);
}
