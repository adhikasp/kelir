use serde_json::{Value, json};

use super::*;

const PRICES: Prices = Prices {
    input: 1.0,
    cached: 0.1,
    output: 2.0,
};

fn policy(spec: &str) -> Policy {
    spec.parse().unwrap()
}

/// A first prompt of 10k and then `count` steps of `growth` each, with 100 tokens of output.
fn steps(count: usize, growth: u64) -> Vec<Step> {
    let step = |growth| Step {
        growth,
        output: 100,
        wrote: false,
    };
    std::iter::once(step(10_000))
        .chain(std::iter::repeat_n(step(growth), count))
        .collect()
}

fn events(bodies: Vec<Value>) -> Vec<LogEvent> {
    bodies
        .into_iter()
        .enumerate()
        .map(|(index, body)| LogEvent::new(index as u64, serde_json::from_value(body).unwrap()))
        .collect()
}

#[test]
fn without_a_policy_every_request_reads_the_one_before_from_the_cache() {
    let totals = simulate(&steps(2, 1_000), &policy("none"));
    assert_eq!(
        totals,
        Totals {
            requests: 3,
            checkpoints: 0,
            uncached: 12_000,
            cached: 10_000 + 11_000,
            output: 300,
            peak: 12_000,
        }
    );
    let cost = totals.cost(&PRICES);
    assert!((cost - (12_000.0 + 2_100.0 + 600.0) / 1e6).abs() < 1e-12);
    assert_eq!(simulate(&[], &policy("none")), Totals::default());
}

#[test]
fn a_collapse_replaces_only_the_tail_and_keeps_what_came_before_cached() {
    // Due before the third request, when 10k arrived since the first.
    let totals = simulate(&steps(2, 5_000), &policy("collapse:10k,note=1k"));
    assert_eq!(totals.checkpoints, 1);
    assert_eq!(totals.requests, 4);
    // The checkpoint reads 20k, 15k of it cached; then 10k stays cached under a 1k note.
    assert_eq!(totals.cached, 10_000 + 15_000 + 10_000);
    assert_eq!(totals.uncached, 10_000 + 5_000 + 5_000 + 1_000);
    assert_eq!(totals.output, 300 + 1_000);
    assert_eq!(totals.peak, 20_000);
}

#[test]
fn a_second_collapse_keeps_the_first_note_and_a_whole_compaction_does_not() {
    let steps = steps(4, 5_000);
    let peak = |spec| {
        let totals = simulate(&steps, &policy(spec));
        assert_eq!(totals.checkpoints, 2, "{spec}");
        totals.peak
    };
    // 10k + 10k, then 10k + 1k note + 10k.
    assert_eq!(peak("collapse:10k,note=1k"), 21_000);
    let last = |spec| {
        let mut longer = steps.clone();
        longer.push(Step {
            growth: 0,
            output: 0,
            wrote: false,
        });
        let short = simulate(&steps, &policy(spec));
        let long = simulate(&longer, &policy(spec));
        long.cached - short.cached
    };
    assert_eq!(last("collapse:10k,note=1k"), 12_000);
    assert_eq!(last("compact-every:10k,note=1k"), 11_000);
}

#[test]
fn an_uncached_checkpoint_pays_for_the_whole_context_again() {
    let steps = steps(2, 5_000);
    let warm = simulate(&steps, &policy("compact:20k,note=1k"));
    let cold = simulate(&steps, &policy("compact:20k,note=1k,uncached"));
    assert_eq!(warm.checkpoints, 1);
    assert_eq!(cold.uncached - warm.uncached, 15_000);
    assert_eq!(warm.cached - cold.cached, 15_000);
}

#[test]
fn reading_again_puts_a_share_of_the_tail_back() {
    let steps = steps(2, 5_000);
    let none = simulate(&steps, &policy("collapse:10k"));
    let half = simulate(&steps, &policy("collapse:10k,reread=50%"));
    assert_eq!(half.uncached - none.uncached, 5_000);
}

#[test]
fn a_write_policy_waits_for_a_write_and_for_enough_to_drop() {
    let mut steps = steps(4, 5_000);
    assert_eq!(simulate(&steps, &policy("write:8k")).checkpoints, 0);
    // Too little has arrived after the first write.
    steps[1].wrote = true;
    steps[1].growth = 1_000;
    assert_eq!(simulate(&steps, &policy("write:8k")).checkpoints, 0);
    steps[2].wrote = true;
    assert_eq!(simulate(&steps, &policy("write:8k")).checkpoints, 1);
}

#[test]
fn a_checkpoint_that_would_not_shrink_the_context_is_not_made() {
    let steps = steps(2, 500);
    // A 1k note in place of at most 1k.
    assert_eq!(simulate(&steps, &policy("collapse:500")).checkpoints, 0);
    // The first request alone is over the limit, so compacting never gets below it.
    assert_eq!(simulate(&steps, &policy("compact:9k")).checkpoints, 0);
}

#[test]
fn policies_parse_with_their_options_and_say_what_is_wrong() {
    let parsed = policy("compact:150k,note=3k,reread=25%,uncached");
    assert_eq!(parsed.trigger, Trigger::Context(150_000));
    assert_eq!((parsed.scope, parsed.note), (Scope::Whole, 3_000));
    assert_eq!((parsed.reread, parsed.uncached), (0.25, true));
    assert_eq!(policy("write:8000").trigger, Trigger::Write(8_000));
    assert_eq!(policy("collapse:1m").trigger, Trigger::Tail(1_000_000));
    for spec in Policy::DEFAULTS {
        assert_eq!(&policy(spec).name, spec);
    }
    for (spec, message) in [
        ("shrink:1k", "unknown policy"),
        ("collapse", "needs a size"),
        ("collapse:0", "needs a size"),
        ("none:5k", "takes no size"),
        ("none,uncached", "takes no options"),
        ("collapse:big", "not a token count"),
        ("collapse:5k,reread=120%", "not a share"),
        ("collapse:5k,reread=25", "not a share"),
        ("collapse:5k,fast", "unknown option"),
    ] {
        let error = spec.parse::<Policy>().unwrap_err();
        assert!(error.contains(message), "{spec}: {error}");
    }
}

fn user(from: &str, chars: usize) -> Value {
    json!({"type": "user", "id": "u", "text": "x".repeat(chars), "from": from, "delivery": "turn"})
}

fn assistant(prompt: u64, cached: u64, output: u64, calls: Value) -> Value {
    json!({
        "type": "assistant", "step": 0, "text": "", "tool_calls": calls,
        "usage": {
            "prompt_tokens": prompt, "completion_tokens": output,
            "cached_tokens": cached, "cache_write_tokens": 0,
        },
    })
}

fn step_started(model: &str) -> Value {
    json!({
        "type": "step_started", "step": 0,
        "provider": "p", "model": model, "request_hash": "h",
    })
}

#[test]
fn a_log_becomes_steps_with_measured_growth_and_writes() {
    let call = |id: &str, name: &str| json!([{"id": id, "name": name, "args": "{}"}]);
    let settled = |id: &str, outcome: &str| {
        json!({
            "type": "call_settled", "id": id, "kind": "tool",
            "outcome": outcome, "result": "y".repeat(400),
        })
    };
    let recorded = Recorded::from_events(&events(vec![
        user("cli", 40),
        step_started("m"),
        assistant(1_000, 0, 10, call("c1", "edit")),
        settled("c1", "ok"),
        step_started("m"),
        assistant(1_300, 1_000, 20, call("c2", "edit")),
        settled("c2", "error"),
        step_started("m"),
        assistant(1_500, 1_300, 30, call("c3", "read")),
        settled("c3", "ok"),
    ]));
    assert_eq!(
        recorded.steps,
        [(1_000, 10, true), (300, 20, false), (200, 30, false)].map(|(growth, output, wrote)| {
            Step {
                growth,
                output,
                wrote,
            }
        })
    );
    assert!(recorded.autonomous);
    assert_eq!(recorded.estimated_steps, 0);
    assert_eq!(recorded.measured, 500);
    assert_eq!(
        recorded.used,
        Totals {
            requests: 3,
            checkpoints: 0,
            uncached: 1_000 + 300 + 200,
            cached: 2_300,
            output: 60,
            peak: 1_500,
        }
    );
}

#[test]
fn growth_across_another_model_is_estimated_at_the_sessions_own_rate() {
    let recorded = Recorded::from_events(&events(vec![
        user("cli", 40),
        step_started("m"),
        assistant(1_000, 0, 10, json!([])),
        // 100 estimated tokens that the provider counts as 200.
        user("tui", 400),
        step_started("m"),
        assistant(1_200, 0, 10, json!([])),
        user("tui", 200),
        step_started("other"),
        assistant(9_000, 0, 10, json!([])),
    ]));
    assert_eq!(recorded.steps[1].growth, 200);
    assert_eq!(recorded.steps[2].growth, 100);
    assert_eq!(recorded.estimated_steps, 1);
    assert!(!recorded.autonomous, "a person wrote again");
}
