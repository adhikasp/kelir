use super::policy::{Rule, spend_image_budget, standing_in_reverse, summaries_before};

#[test]
fn one_pass_supersession_matches_the_pairwise_rule() {
    for len in 0..=5 {
        for mut encoded in 0..9_usize.pow(len) {
            let rules: Vec<_> = (0..len)
                .map(|_| {
                    let rule = Rule {
                        seq: (encoded % 3) as u64,
                        through: (encoded / 3 % 3) as u64,
                        body: (),
                    };
                    encoded /= 9;
                    rule
                })
                .collect();
            let old: Vec<_> = rules
                .iter()
                .enumerate()
                .map(|(i, rule)| {
                    !rules[i + 1..]
                        .iter()
                        .any(|later| later.through >= rule.through || later.through >= rule.seq)
                })
                .collect();
            let (mut actual, cutoff) = standing_in_reverse(&rules);
            let expected_cutoff = rules
                .iter()
                .zip(&old)
                .filter_map(|(rule, keep)| keep.then_some(rule.through))
                .max();
            assert_eq!(cutoff, expected_cutoff);
            actual.reverse();
            assert_eq!(actual, old);
        }
    }
}

#[test]
fn image_budget_matches_wide_arithmetic_even_for_large_file_sizes() {
    let values = [0, 1, 2, 3, 4, 7, 8, 9, u64::MAX / 2, u64::MAX - 1, u64::MAX];
    for spent in values {
        for bytes in values {
            for budget in values {
                let total = u128::from(spent) + u128::from(bytes).div_ceil(3) * 4;
                let expected = (total <= u128::from(budget)).then(|| u64::try_from(total).unwrap());
                assert_eq!(spend_image_budget(spent, bytes, budget), expected);
            }
        }
    }
}

#[test]
fn summary_cursor_keeps_cutoff_ties_and_emits_each_range_once() {
    let rules: Vec<_> = [0, 1, 1, 5, 12, u64::MAX]
        .into_iter()
        .enumerate()
        .map(|(i, through)| Rule {
            seq: i as u64,
            through,
            body: (),
        })
        .collect();
    let mut next = 0;
    let mut emitted = Vec::new();
    for seq in [0, 1, 1, 2, 5, 8, 12, u64::MAX] {
        let end = summaries_before(&rules, next, seq);
        assert_eq!(end, rules.partition_point(|rule| rule.through < seq));
        emitted.extend(next..end);
        next = end;
    }
    emitted.extend(next..rules.len());
    assert_eq!(emitted, (0..rules.len()).collect::<Vec<_>>());
}
