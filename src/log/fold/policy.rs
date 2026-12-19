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

/* verus
pub(super) open spec fn image_cost(bytes: u64) -> int {
    ((bytes as int + 2) / 3) * 4
}

pub(super) open spec fn image_trace(
    sizes: Seq<Option<u64>>, budget: u64, keep: Seq<bool>, spend: Seq<u64>,
) -> bool {
    &&& keep.len() <= sizes.len()
    &&& spend.len() == keep.len() + 1
    &&& spend[0] == 0
    &&& forall|j: int| 0 <= j <= keep.len() ==> #[trigger] spend[j] <= budget
    &&& forall|j: int| 0 <= j < keep.len() ==> match sizes[j] {
        None => (#[trigger] keep[j]) && spend[j + 1] == spend[j],
        Some(bytes) => {
            let next = spend[j] as int + image_cost(bytes);
            ((#[trigger] keep[j]) == (next <= budget))
                && spend[j + 1] as int == if keep[j] { next } else { spend[j] as int }
        },
    }
}
verus */

// Greedy newest-first allocation. Unknown sizes do not spend budget, but
// remain selected so the renderer sees and reports the missing file.
#[rustfmt::skip]
pub(super) fn select_images(sizes: &[Option<u64>], budget: u64) -> /* verus (selected: verus */ Vec<bool> /* verus ) verus */
/* verus
    ensures
        selected@.len() == sizes@.len(),
        exists|spend: Seq<u64>| #[trigger] image_trace(sizes@, budget, selected@, spend),
verus */
{
    let mut keep = Vec::with_capacity(sizes.len());
    let mut spent = 0u64;
    let mut i = 0;
    /* verus let ghost mut spend = seq![0u64]; verus */
    while i < sizes.len()
    /* verus
        invariant i == keep@.len(), i <= sizes@.len(),
            image_trace(sizes@, budget, keep@, spend), spend[i as int] == spent,
        decreases sizes@.len() - i,
    verus */
    {
        /* verus
        let ghost prev_keep = keep@;
        let ghost prev_spend = spend;
        verus */
        let selected = match sizes[i] {
            None => true,
            Some(bytes) => match spend_image_budget(spent, bytes, budget) {
                Some(next) => {
                    spent = next;
                    true
                }
                None => false,
            },
        };
        keep.push(selected);
        /* verus
        proof { spend = prev_spend.push(spent); }
        assert forall|j: int| 0 <= j <= i implies #[trigger] spend[j] <= budget by {
            assert(spend[j] == prev_spend[j]);
        }
        assert forall|j: int| 0 <= j <= i implies match sizes@[j] {
            None => (#[trigger] keep@[j]) && spend[j + 1] == spend[j],
            Some(bytes) => {
                let next = spend[j] as int + image_cost(bytes);
                ((#[trigger] keep@[j]) == (next <= budget))
                    && spend[j + 1] as int == if keep@[j] { next } else { spend[j] as int }
            },
        } by {
            if j < i {
                assert(keep@[j] == prev_keep[j]);
                assert(spend[j + 1] == prev_spend[j + 1]);
            }
        }
        verus */
        i += 1;
    }
    /* verus
    assert(exists|witness: Seq<u64>| #[trigger] image_trace(sizes@, budget, keep@, witness)) by {
        assert(image_trace(sizes@, budget, keep@, spend));
    }
    verus */
    keep
}

// Candidate order is the standing summaries in cutoff order, each followed by
// sequence-ordered pins, and finally sequence-ordered raw events. Only the
// adapter resolves sequence numbers to event slots or loads payloads.
pub(super) enum Render {
    Summary(usize),
    Pin {
        slot: usize,
        seq: u64,
        through: u64,
    },
    Tail {
        slot: usize,
        seq: u64,
        compacted: bool,
    },
}

/* verus
pub(super) open spec fn valid_pin(item: Render, n: nat) -> Option<usize> {
    match item {
        Render::Pin { slot, seq, through } if slot < n && seq <= through => Some(slot),
        _ => None,
    }
}

pub(super) open spec fn seen_pin(items: Seq<Render>, n: nat, before: int, slot: int) -> bool {
    exists|j: int| 0 <= j < before &&
        #[trigger] valid_pin(items[j], n) == Some(slot as usize)
}

pub(super) open spec fn wants(items: Seq<Render>, n: nat, cut: u64, at: int) -> bool {
    match items[at] {
        Render::Summary(_) => true,
        Render::Pin { slot, .. } =>
            valid_pin(items[at], n) == Some(slot) && !seen_pin(items, n, at, slot as int),
        Render::Tail { slot, seq, compacted } => slot < n && !compacted && seq > cut,
    }
}
verus */

// Exactly one decision per candidate, so zipping decisions with candidates
// preserves their order. An out-of-range pin cannot pull a raw-tail event
// forward; an ignored pin does not use up that event's first valid placement.
#[rustfmt::skip]
pub(super) fn plan_render(items: &[Render], events: usize, cut: u64) -> /* verus (keep: verus */ Vec<bool> /* verus ) verus */
/* verus
    ensures keep@.len() == items@.len(),
        forall|k: int| 0 <= k < items@.len() ==>
            (#[trigger] keep@[k]) == wants(items@, events as nat, cut, k),
verus */
{
    let mut seen = vec![false; events];
    let mut keep = Vec::with_capacity(items.len());
    let mut i = 0;
    while i < items.len()
    /* verus
        invariant i <= items@.len(), i == keep@.len(), seen@.len() == events,
            forall|k: int| 0 <= k < i ==>
                (#[trigger] keep@[k]) == wants(items@, events as nat, cut, k),
            forall|slot: int| 0 <= slot < events ==>
                (#[trigger] seen@[slot]) == seen_pin(items@, events as nat, i as int, slot),
        decreases items@.len() - i,
    verus */
    {
        /* verus let ghost before = seen@; let ghost prev = keep@; verus */
        let include = match items[i] {
            Render::Summary(_) => true,
            Render::Pin { slot, seq, through } => {
                if slot >= events || seq > through {
                    false
                } else {
                    let first = !seen[slot];
                    seen[slot] = true;
                    first
                }
            }
            Render::Tail { slot, seq, compacted } => slot < events && !compacted && seq > cut,
        };
        keep.push(include);
        /* verus
        assert(include == wants(items@, events as nat, cut, i as int));
        assert forall|k: int| 0 <= k <= i implies
            (#[trigger] keep@[k]) == wants(items@, events as nat, cut, k) by {
            if k < i { assert(keep@[k] == prev[k]); }
        }
        assert forall|s: int| 0 <= s < events implies
            (#[trigger] seen@[s]) == seen_pin(items@, events as nat, i + 1, s) by {
            let pin = valid_pin(items@[i as int], events as nat);
            assert(seen@[s] == (before[s] || pin == Some(s as usize)));
            if pin == Some(s as usize) {
                assert(seen_pin(items@, events as nat, i + 1, s)) by {
                    assert(valid_pin(items@[i as int], events as nat) == Some(s as usize));
                }
            } else if before[s] {
                let j = choose|j: int| 0 <= j < i &&
                    #[trigger] valid_pin(items@[j], events as nat) == Some(s as usize);
                assert(0 <= j < i + 1);
            } else if seen_pin(items@, events as nat, i + 1, s) {
                let j = choose|j: int| 0 <= j < i + 1 &&
                    #[trigger] valid_pin(items@[j], events as nat) == Some(s as usize);
                assert(j < i);
                assert(seen_pin(items@, events as nat, i as int, s));
            }
        }
        verus */
        i += 1;
    }
    keep
}
