//! The decision half of the `timebox` gate: what one call asks, how an answer is
//! read, and the two implementations (the real Decisions API call and a scripted
//! one for tests).
//!
//! Split out of `timebox.rs` for the file-length rule: the gate and the reader are
//! two jobs, and the reader is where the interesting failure modes live (a refusal,
//! a made-up bucket key, an endpoint that answers 404).

use std::time::Duration;

use super::{MAX_MESSAGE, Message, Reading};

/// What one decision call is asked: the turn's human messages, what it produced,
/// what tools it already ran, and the moves a denial may name.
pub struct JudgeInput {
    pub messages: Vec<Message>,
    pub final_text: String,
    pub tools: Vec<String>,
    pub moves: Option<Vec<(String, String)>>,
}

/// The decision call, behind a trait so a unit test can answer it from a script.
pub trait Judge: Send + Sync {
    fn read<'a>(&'a self, input: &'a JudgeInput) -> BoxFuture<'a, Result<Reading, String>>;

    /// The usage the last call reported, taken once.
    fn take_usage(&self) -> Option<crate::provider::stream::Usage> {
        None
    }
}

type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// The budget buckets a prompt's clock is read into. Fixed, so the answer is a
/// key a person can recognise in a log, not a number the model invented.
pub const BUCKETS: &[(&str, &str, u64)] = &[
    ("n2", "1 to 2 minutes.", 120),
    ("n3", "3 minutes.", 180),
    ("n5", "5 minutes.", 300),
    ("n8", "8 minutes.", 480),
    ("n10", "10 minutes.", 600),
    ("n15", "15 minutes.", 900),
    ("n20", "20 minutes.", 1200),
    ("n30", "30 minutes.", 1800),
    ("n45", "45 minutes.", 2700),
    ("n60", "1 hour.", 3600),
    ("n90", "1 hour 30 minutes.", 5400),
    ("n120", "2 hours.", 7200),
    ("n180", "3 hours.", 10800),
    ("n240", "4 hours.", 14400),
    ("n360", "6 hours.", 21600),
    ("n480", "8 hours.", 28800),
    ("n720", "12 hours or more.", 43200),
];

/// A bucket's seconds; `None` for a key that is not one.
pub fn bucket_seconds(key: &str) -> Option<u64> {
    BUCKETS
        .iter()
        .find(|(name, _, _)| *name == key)
        .map(|(_, _, seconds)| *seconds)
}

/// The one request a `turn_end` makes: which message governs the clock, how long
/// that budget is, whether stopping now is reasonable, and which move to name.
///
/// Public so a test can see exactly what the model is shown: the human messages
/// and the answer, never the tools' output.
pub fn body(model: &str, input: &JudgeInput) -> serde_json::Value {
    let mut criteria = serde_json::Map::new();
    criteria.insert(
        "none".into(),
        serde_json::json!("No message tells the agent how long it may work."),
    );
    for (index, _) in input.messages.iter().enumerate() {
        criteria.insert(
            format!("m{}", index + 1),
            serde_json::json!(format!(
                "Message {} tells the agent how long it may work.",
                index + 1
            )),
        );
    }
    let mut state = String::new();
    for (index, message) in input.messages.iter().enumerate() {
        // Bounded here, not only in `turn_messages`: the request builder is the
        // one place that guarantees what leaves this process.
        let text = crate::util::truncate_chars(&message.text, MAX_MESSAGE);
        state.push_str(&format!("[message {}] {}\n", index + 1, text));
    }
    if !input.tools.is_empty() {
        state.push_str(&format!("[tools run] {}\n", input.tools.join(", ")));
    }
    state.push_str(&format!(
        "[answer just given] {}\n",
        crate::util::truncate_chars(input.final_text.trim(), MAX_MESSAGE)
    ));
    let budgets: serde_json::Map<String, serde_json::Value> = BUCKETS
        .iter()
        .map(|(key, text, _)| ((*key).to_string(), serde_json::json!(text)))
        .collect();
    let mut questions = serde_json::Map::new();
    questions.insert(
        "governs".into(),
        serde_json::json!({
            "type": "choice",
            "instructions": "A time budget is the person telling the agent how long it may keep working (for example \"you have 30 minutes\" or \"timebox 1 hour\"). Which message, if any, states the budget that governs now? A duration that is part of the task's subject (a video timestamp, a clip or excerpt length such as \"truncate the first 1 minute 30s\", a rule name, a price, a count, \"the last 24h\") is NOT a time budget on the work. A later message that states its own budget replaces an earlier one; a later message that only steers, corrects or adds context keeps the earlier budget running.",
            "criteria": criteria,
        }),
    );
    questions.insert(
        "budget".into(),
        serde_json::json!({
            "type": "choice",
            "instructions": "How long is the time budget that governs? Choose the bucket for the stated budget only. Money amounts, counts, versions, product names and durations that are part of the task's subject are not durations of the work.",
            "criteria": budgets,
        }),
    );
    questions.insert(
        "done".into(),
        serde_json::json!({
            "type": "noul",
            "instructions": "The agent has just tried to stop and deliver this answer. Is stopping now a reasonable end to the work the person asked for?",
            "criteria": {
                "true": "The answer covers what was asked and the person is likely satisfied.",
                "false": "A part of the question is untouched, or the answer is a summary where the work was to read, inspect or verify something.",
            },
        }),
    );
    if let Some(moves) = &input.moves {
        let table: serde_json::Map<String, serde_json::Value> = moves
            .iter()
            .map(|(key, text)| (key.clone(), serde_json::json!(text)))
            .collect();
        questions.insert(
            "move".into(),
            serde_json::json!({
                "type": "choice",
                "instructions": "The agent must keep working. Which move would most improve the answer next? Pick the one that addresses what is actually missing.",
                "criteria": table,
            }),
        );
    }
    serde_json::json!({
        "model": model,
        "state": state,
        "questions": questions,
    })
}

/// Read one decisions answer into a [`Reading`]. A missing, refused or untyped
/// answer is "not answered", never a verdict, and so is a choice the model was
/// not sure of: the API always names some choice key even when the question does
/// not apply (a flat spread over seventeen buckets for a prompt with no clock).
pub const MIN_CHOICE_CONFIDENCE: f64 = 0.5;

pub fn parse_answers(value: &serde_json::Value) -> Reading {
    let answers = value.get("answers");
    let choice = |question: &str| -> Option<(String, f64)> {
        let answer = answers?.get(question)?;
        if answer.get("type").and_then(serde_json::Value::as_str) == Some("refusal") {
            return None;
        }
        let pick = answer.get("choice")?.as_str()?.to_string();
        let p = answer
            .get("probabilities")
            .and_then(|map| map.get(&pick))
            .and_then(serde_json::Value::as_f64)
            .or_else(|| answer.get("confidence").and_then(serde_json::Value::as_f64))
            .unwrap_or(0.0);
        Some((pick, p))
    };
    let governs = choice("governs").filter(|(_, p)| *p >= MIN_CHOICE_CONFIDENCE);
    let budget = choice("budget").filter(|(_, p)| *p >= MIN_CHOICE_CONFIDENCE);
    let movement = choice("move").map(|(pick, _)| pick);
    let done = answers
        .and_then(|a| a.get("done"))
        .filter(|answer| answer.get("type").and_then(serde_json::Value::as_str) != Some("refusal"))
        .and_then(|answer| answer.get("noul"))
        .and_then(serde_json::Value::as_f64);
    let source = governs.as_ref().and_then(|(pick, _)| {
        pick.strip_prefix('m')
            .and_then(|index| index.parse::<usize>().ok())
    });
    let governs_any = governs.as_ref().is_some_and(|(pick, _)| pick != "none");
    Reading {
        budget: budget
            .filter(|_| governs_any)
            .and_then(|(pick, _)| bucket_seconds(&pick))
            .map(Duration::from_secs),
        // The index is 1-based among the messages the call was shown; the caller
        // maps it back to the message's own seq.
        source: source.map(|index| index as u64),
        done,
        movement,
    }
}

/// The real judge: one non-streaming POST to the Decisions API.
pub struct ProviderJudge {
    http: reqwest::Client,
    url: String,
    headers: Vec<(String, String)>,
    model: String,
    usage: std::sync::Mutex<Option<crate::provider::stream::Usage>>,
}

impl ProviderJudge {
    pub fn new(
        client: &crate::provider::Client,
        provider: &crate::provider::settings::ProviderConfig,
        model: &str,
        url: String,
    ) -> ProviderJudge {
        ProviderJudge {
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(5))
                .redirect(crate::provider::provider_redirects(provider))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
            headers: crate::provider::request_headers(provider, client.session_id(), None),
            url,
            model: model.to_string(),
            usage: std::sync::Mutex::new(None),
        }
    }
}

impl Judge for ProviderJudge {
    fn read<'a>(&'a self, input: &'a JudgeInput) -> BoxFuture<'a, Result<Reading, String>> {
        Box::pin(async move {
            let mut request = self.http.post(&self.url);
            for (name, value) in &self.headers {
                request = request.header(name.as_str(), value.as_str());
            }
            let response = request
                .json(&body(&self.model, input))
                .send()
                .await
                .map_err(|_| "the decision call could not be reached".to_string())?;
            let status = response.status();
            if !status.is_success() {
                return Err(format!(
                    "the decision call answered http {}",
                    status.as_u16()
                ));
            }
            let text = response
                .text()
                .await
                .map_err(|_| "the decision answer was cut off".to_string())?;
            let value: serde_json::Value = serde_json::from_str(&text)
                .map_err(|_| "the decision answer was not JSON".to_string())?;
            if let Some(usage) = value.get("usage").filter(|usage| usage.is_object())
                && let Ok(mut slot) = self.usage.lock()
            {
                *slot = Some(crate::provider::stream::parse_usage(usage));
            }
            Ok(parse_answers(&value))
        })
    }

    fn take_usage(&self) -> Option<crate::provider::stream::Usage> {
        self.usage.lock().ok().and_then(|mut slot| slot.take())
    }
}

// --------------------------------------------------------------- the test one

/// A judge for tests: answers from a script, optionally slowly or with an error.
pub struct Scripted {
    pub answers: Vec<(String, Result<Reading, String>)>,
    pub delay: Option<Duration>,
}

impl Judge for Scripted {
    fn read<'a>(&'a self, input: &'a JudgeInput) -> BoxFuture<'a, Result<Reading, String>> {
        Box::pin(async move {
            if let Some(delay) = self.delay {
                tokio::time::sleep(delay).await;
            }
            let newest = input.messages.last().ok_or("no messages")?.text.clone();
            match self
                .answers
                .iter()
                .find(|(needle, _)| newest.contains(needle.as_str()))
            {
                Some((_, answer)) => answer.clone(),
                None => Ok(Reading {
                    budget: None,
                    source: None,
                    done: None,
                    movement: None,
                }),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::gates::builtin::timebox::default_moves;

    // ------------------------------------------------------- the request body

    fn judge_input(messages: &[&str], moves: bool) -> JudgeInput {
        JudgeInput {
            messages: messages
                .iter()
                .enumerate()
                .map(|(index, text)| Message {
                    seq: index as u64 + 1,
                    ts: "2026-12-01T10:00:00Z".into(),
                    text: (*text).to_string(),
                })
                .collect(),
            final_text: "the answer".into(),
            tools: vec!["bash".into(), "edit".into()],
            moves: moves.then(default_moves),
        }
    }

    #[test]
    fn one_message_is_one_question_key() {
        let input = judge_input(&["research it, you have 10m", "also indonesia"], false);
        let body = body("m/model", &input);
        let questions = body["questions"].as_object().expect("questions");
        let criteria = questions["governs"]["criteria"]
            .as_object()
            .expect("criteria");
        assert!(criteria.contains_key("none"));
        assert!(criteria.contains_key("m1"));
        assert!(criteria.contains_key("m2"), "one key per message");
        assert!(!criteria.contains_key("m3"));
        assert_eq!(
            body["state"].as_str().unwrap().matches("[message ").count(),
            2
        );
        // No move table, no move question: the call asks only what it can use.
        assert!(!questions.contains_key("move"));
        assert!(questions.contains_key("done"));
        assert_eq!(body["model"], "m/model");
    }

    #[test]
    fn the_question_carries_the_rule_the_gate_used_to_hard_code() {
        // The steering rule is not repeated in the gate: the model is told that a
        // later message stating its own budget replaces an earlier one, and one
        // that only steers keeps the earlier clock running.
        let body = body(
            "m/model",
            &judge_input(&["a, 10m", "the charger is elsewhere"], true),
        );
        let governs = body["questions"]["governs"]["instructions"]
            .as_str()
            .unwrap_or_default();
        assert!(governs.contains("replaces"), "{governs}");
        assert!(governs.contains("only steers"), "{governs}");
        assert!(
            governs.contains("NOT a time budget"),
            "a duration in the task's subject is not a clock: {governs}"
        );
        let budget = body["questions"]["budget"]["instructions"]
            .as_str()
            .unwrap_or_default();
        assert!(budget.contains("Money"), "{budget}");
        // Every bucket is offered, and the state is the messages, not the tools'
        // output.
        let criteria = body["questions"]["budget"]["criteria"].as_object().unwrap();
        assert_eq!(criteria.len(), BUCKETS.len());
        assert!(criteria.contains_key("n10"));
        assert!(body["state"].as_str().unwrap().contains("the charger"));
        assert!(
            body["state"]
                .as_str()
                .unwrap()
                .contains("[tools run] bash, edit")
        );
        assert!(body["questions"].get("move").is_some());
    }

    #[test]
    fn a_long_message_is_cut_before_it_is_sent() {
        let long = "x".repeat(MAX_MESSAGE * 2);
        let input = judge_input(&[&long], false);
        let body = body("m/model", &input);
        let state = body["state"].as_str().unwrap();
        assert!(
            state.chars().count() < MAX_MESSAGE + 200,
            "{} chars were sent",
            state.chars().count()
        );
    }

    // ---------------------------------------------------------- the answers

    fn answers(value: serde_json::Value) -> Reading {
        parse_answers(&value)
    }

    #[test]
    fn the_answer_names_the_message_and_the_bucket() {
        let reading = answers(serde_json::json!({
            "answers": {
                "governs": {"type": "choice", "choice": "m2",
                            "probabilities": {"m2": 0.97, "none": 0.02, "m1": 0.01}},
                "budget": {"type": "choice", "choice": "n30",
                           "probabilities": {"n30": 0.98}},
                "done": {"type": "noul", "noul": 0.9},
                "move": {"type": "choice", "choice": "check",
                         "probabilities": {"check": 0.7}}
            }
        }));
        assert_eq!(reading.budget, Some(Duration::from_secs(1800)));
        assert_eq!(reading.source, Some(2));
        assert_eq!(reading.done, Some(0.9));
        assert_eq!(reading.movement.as_deref(), Some("check"));
    }

    #[test]
    fn no_budget_and_a_refusal_both_read_as_no_window() {
        // `none` governs: the person set no clock.
        let none = answers(serde_json::json!({
            "answers": {
                "governs": {"type": "choice", "choice": "none",
                            "probabilities": {"none": 0.9}},
                "budget": {"type": "choice", "choice": "n10",
                           "probabilities": {"n10": 0.9}}
            }
        }));
        assert_eq!(
            none.budget, None,
            "a budget with no governing message is no clock"
        );
        assert_eq!(none.source, None);
        // A refusal is no answer at all, not a verdict.
        let refused = answers(serde_json::json!({
            "answers": {
                "governs": {"type": "refusal"},
                "budget": {"type": "refusal"},
                "done": {"type": "refusal"}
            }
        }));
        assert_eq!(
            refused,
            Reading {
                budget: None,
                source: None,
                done: None,
                movement: None
            }
        );
        // An empty or malformed body is the same.
        assert_eq!(answers(serde_json::json!({})).budget, None);
        assert_eq!(answers(serde_json::json!({"answers": 3})).budget, None);
    }

    #[test]
    fn a_bucket_key_is_read_to_seconds_and_nothing_else_is() {
        assert_eq!(bucket_seconds("n10"), Some(600));
        assert_eq!(bucket_seconds("n720"), Some(43200));
        assert_eq!(bucket_seconds("n11"), None);
        assert_eq!(bucket_seconds("600"), None);
        // A key the model made up supplies no window, so the parser decides.
        let made_up = answers(serde_json::json!({
            "answers": {
                "governs": {"type": "choice", "choice": "m1",
                            "probabilities": {"m1": 0.9}},
                "budget": {"type": "choice", "choice": "twelve_minutes"}
            }
        }));
        assert_eq!(made_up.budget, None);
        assert_eq!(made_up.source, Some(1));
    }

    #[test]
    fn a_unsure_or_flat_answer_is_no_window() {
        // The free decider always names a bucket even when no message set a
        // clock; on this turn its top bucket held only 0.18 of the spread and
        // the gate still made it a 4h/90m/12h timebox. A choice below half
        // probability is not an answer.
        let flat = answers(serde_json::json!({
            "answers": {
                "governs": {"type": "choice", "choice": "m1",
                            "probabilities": {"m1": 0.84, "none": 0.16}},
                "budget": {"type": "choice", "choice": "n60",
                           "probabilities": {"n60": 0.18, "n90": 0.10},
                           "confidence": 0.13}
            }
        }));
        assert_eq!(flat.budget, None, "a flat budget spread is no clock");
        // An unsure "this message sets the budget" is no answer either.
        let unsure = answers(serde_json::json!({
            "answers": {
                "governs": {"type": "choice", "choice": "m1",
                            "probabilities": {"m1": 0.35, "none": 0.65}},
                "budget": {"type": "choice", "choice": "n30",
                           "probabilities": {"n30": 0.99}}
            }
        }));
        assert_eq!(unsure.source, None);
        assert_eq!(unsure.budget, None);
    }
}
