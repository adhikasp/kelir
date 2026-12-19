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
// cutoff or its event. A standing rule has a strictly larger cutoff than all
// later ones, so the backwards pass emits standing indices in cutoff order.
#[rustfmt::skip]
pub(super) fn standing_by_cutoff<T>(rules: &[Rule<T>]) -> /* verus (plan: verus */ (Vec<usize>, Option<u64>) /* verus ) verus */
/* verus
    ensures
        forall|k: int| 0 <= k < plan.0@.len() ==>
            0 <= (#[trigger] plan.0@[k]) < rules@.len() && stands(rules@, plan.0@[k] as int),
        forall|j: int| 0 <= j < rules@.len() && (#[trigger] stands(rules@, j)) ==>
            exists|k: int| 0 <= k < plan.0@.len() && (#[trigger] plan.0@[k]) == j,
        forall|k: int, l: int| 0 <= k < l < plan.0@.len() ==>
            (#[trigger] plan.0@[k]) > (#[trigger] plan.0@[l])
            && rules@[plan.0@[k] as int].through < rules@[plan.0@[l] as int].through,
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
            forall|k: int| 0 <= k < standing@.len() ==>
                index <= (#[trigger] standing@[k]) < rules@.len() && stands(rules@, standing@[k] as int),
            forall|k: int, l: int| 0 <= k < l < standing@.len() ==>
                (#[trigger] standing@[k]) > (#[trigger] standing@[l])
                && rules@[standing@[k] as int].through < rules@[standing@[l] as int].through,
            has_later == (index < rules@.len()),
            forall|j: int| index <= j < rules@.len() ==> (#[trigger] rules@[j]).through <= high,
            has_later ==> exists|j: int| index <= j < rules@.len() && (#[trigger] rules@[j]).through == high,
            forall|j: int| index <= j < rules@.len() && (#[trigger] stands(rules@, j)) ==>
                exists|k: int| 0 <= k < standing@.len() && (#[trigger] standing@[k]) == j,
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
        if survives {
            standing.push(index);
            cutoff = Some(rule.through);
        }
        /* verus
        assert forall|k: int| 0 <= k < standing@.len() implies
            index <= (#[trigger] standing@[k]) < rules@.len() && stands(rules@, standing@[k] as int) by {
            if k < before.len() { assert(standing@[k] == before[k]); }
        }
        assert forall|k: int, l: int| 0 <= k < l < standing@.len() implies
            (#[trigger] standing@[k]) > (#[trigger] standing@[l])
            && rules@[standing@[k] as int].through < rules@[standing@[l] as int].through by {
            if l < before.len() {
                assert(before[k] > before[l]);
                assert(rules@[before[k] as int].through < rules@[before[l] as int].through);
            } else {
                assert(standing@[l] == index);
                assert(before[k] > index);
                assert(rules@[before[k] as int].through < rule.through);
            }
        }
        assert forall|j: int| index <= j < rules@.len() && (#[trigger] stands(rules@, j)) implies
            exists|k: int| 0 <= k < standing@.len() && (#[trigger] standing@[k]) == j by {
            if j == index {
                assert(standing@[standing@.len() - 1] == j);
            } else {
                let k = choose|k: int| 0 <= k < before.len() && (#[trigger] before[k]) == j;
                assert(standing@[k] == j);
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
