pub(super) struct Rule<T> {
    pub seq: u64,
    pub through: u64,
    pub body: T,
}

/* verus
pub(super) open spec fn stands<T>(rules: Seq<Rule<T>>, index: int) -> bool {
    forall|j: int| index < j < rules.len() ==>
        (#[trigger] rules[j]).through < rules[index].seq
        && rules[j].through < rules[index].through
}
verus */

// A later summary replaces an earlier one if its range covers the earlier
// cutoff or its event. Track the maximum later cutoff in one backwards pass.
#[rustfmt::skip]
pub(super) fn standing_in_reverse<T>(rules: &[Rule<T>]) -> /* verus (plan: verus */ (Vec<bool>, Option<u64>) /* verus ) verus */
/* verus
    ensures plan.0@.len() == rules@.len(),
        forall|j: int| 0 <= j < rules@.len() ==>
            (#[trigger] plan.0@[rules@.len() - 1 - j]) == stands(rules@, j),
        forall|j: int| 0 <= j < rules@.len() && (#[trigger] stands(rules@, j)) ==>
            plan.1.is_some() && rules@[j].through <= plan.1.unwrap(),
        plan.1.is_some() ==> exists|j: int| 0 <= j < rules@.len()
            && stands(rules@, j) && (#[trigger] rules@[j]).through == plan.1.unwrap(),
verus */
{
    let mut standing = Vec::new();
    let mut cutoff: Option<u64> = None;
    let mut high = 0;
    let mut has_later = false;
    let mut index = rules.len();
    while index > 0
    /* verus
        invariant
            0 <= index <= rules@.len(),
            standing@.len() == rules@.len() - index,
            has_later == (index < rules@.len()),
            forall|j: int| index <= j < rules@.len() ==> (#[trigger] rules@[j]).through <= high,
            has_later ==> exists|j: int| index <= j < rules@.len() && (#[trigger] rules@[j]).through == high,
            forall|j: int| index <= j < rules@.len() ==>
                (#[trigger] standing@[rules@.len() - 1 - j]) == stands(rules@, j),
            forall|j: int| index <= j < rules@.len() && (#[trigger] stands(rules@, j)) ==>
                cutoff.is_some() && rules@[j].through <= cutoff.unwrap(),
            cutoff.is_some() ==> exists|j: int| index <= j < rules@.len()
                && stands(rules@, j) && (#[trigger] rules@[j]).through == cutoff.unwrap(),
        decreases index,
    verus */
    {
        index -= 1;
        let rule = &rules[index];
        let survives = !has_later || (high < rule.seq && high < rule.through);
        /* verus
        assert(survives == stands(rules@, index as int)) by {
            if survives {
                assert forall|j: int| index < j < rules@.len() implies
                    (#[trigger] rules@[j]).through < rule.seq && rules@[j].through < rule.through by {
                        assert(rules@[j].through <= high);
                    }
            } else {
                let witness = choose|j: int| index < j < rules@.len() && (#[trigger] rules@[j]).through == high;
                if stands(rules@, index as int) {
                    assert(rules@[witness].through < rule.seq && rules@[witness].through < rule.through);
                }
            }
        }
        let ghost before = standing@;
        verus */
        standing.push(survives);
        if survives {
            cutoff = Some(rule.through);
        }
        /* verus
        assert forall|j: int| index <= j < rules@.len() implies
            (#[trigger] standing@[rules@.len() - 1 - j]) == stands(rules@, j) by {
                if j > index {
                    assert(before[rules@.len() - 1 - j] == stands(rules@, j));
                }
            }
        verus */
        if !has_later || rule.through > high {
            high = rule.through;
            /* verus assert(exists|j: int| index <= j < rules@.len() && (#[trigger] rules@[j]).through == high) by {
                assert(rules@[index as int].through == high);
            } verus */
        }
        has_later = true;
    }
    /* verus
    assert(index == 0);
    assert forall|j: int| 0 <= j < rules@.len() && (#[trigger] stands(rules@, j)) implies
        cutoff.is_some() && rules@[j].through <= cutoff.unwrap() by {
        assert(index <= j);
    }
    verus */
    (standing, cutoff)
}

/// Advance only past summaries whose cutoff is strictly before this event.
/// The caller emits that contiguous span, then resumes from its end.
#[rustfmt::skip]
pub(super) fn summaries_before<T>(rules: &[Rule<T>], first: usize, seq: u64) -> /* verus (next: verus */ usize /* verus ) verus */
/* verus
    requires first <= rules@.len(),
    ensures first <= next <= rules@.len(),
        forall|j: int| first <= j < next ==> (#[trigger] rules@[j]).through < seq,
        next < rules@.len() ==> rules@[next as int].through >= seq,
verus */
{
    let mut next = first;
    while next < rules.len() && rules[next].through < seq
    /* verus
        invariant first <= next <= rules@.len(),
            forall|j: int| first <= j < next ==> (#[trigger] rules@[j]).through < seq,
        decreases rules@.len() - next,
    verus */
    {
        next += 1;
    }
    next
}

// Four wire bytes per three file bytes, rounded up. Compare by subtraction
// and division before multiplying so sparse-file sizes cannot wrap.
#[rustfmt::skip]
pub(super) fn spend_image_budget(spent: u64, bytes: u64, budget: u64) -> /* verus (next: verus */ Option<u64> /* verus ) verus */
/* verus
    ensures match next {
        Some(total) =>
            total as int == spent as int + ((bytes as int + 2) / 3) * 4 && total <= budget,
        None => spent as int + ((bytes as int + 2) / 3) * 4 > budget,
    },
verus */
{
    if spent > budget {
        return None;
    }
    let blocks = bytes / 3 + if bytes.is_multiple_of(3) { 0 } else { 1 };
    /* verus assert(blocks as int == (bytes as int + 2) / 3); verus */
    let remaining = budget - spent;
    if blocks > remaining / 4 {
        return None;
    }
    Some(spent + blocks * 4)
}
