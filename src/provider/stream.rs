//! Assemble a Chat Completions stream into one assistant turn.
//! Deltas arrive as text, reasoning and tool-call fragments spread across chunks; tool calls are
//! keyed by their `index` and concatenated.
//! The final usage-only chunk (sent because `stream_options.include_usage` is on) is captured
//! here, including the cache fields.

mod policy;

use serde_json::Value;

use crate::provider::chat::{ToolCall, parse_arguments};
use crate::provider::sse::SseEvent;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Usage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cached_tokens: u64,
    pub cache_write_tokens: u64,
    pub cost_usd: Option<f64>,
    pub allowance: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delta {
    Text(String),
    Reasoning(String),
    /// The model began a call of this tool; its arguments are still being written.
    Tool(String),
}

#[derive(Debug, Default)]
struct ToolAcc {
    id: String,
    name: String,
    arguments: String,
}

#[derive(Debug, Default)]
pub struct Assembler {
    pub text: String,
    pub reasoning: String,
    pub finish_reason: Option<String>,
    pub usage: Option<Usage>,
    pub done: bool,
    reasoning_field: Option<String>,
    calls: Vec<policy::Slot<ToolAcc>>,
    /// How much of `text`/`reasoning` a live renderer has already been given.
    emitted_text: usize,
    emitted_reasoning: usize,
    /// How many of `calls` were announced.
    emitted_calls: usize,
}

impl Assembler {
    /// `reasoning_field` comes from the provider config; when unset, both
    /// `reasoning` and `reasoning_content` are tried.
    pub fn new(reasoning_field: Option<String>) -> Self {
        Self {
            reasoning_field,
            ..Default::default()
        }
    }

    /// Feed one SSE event. `[DONE]` marks the end of the stream.
    pub fn feed_event(&mut self, event: &SseEvent) -> Result<(), String> {
        let data = event.data.trim();
        if data.is_empty() {
            return Ok(());
        }
        if data == "[DONE]" {
            self.done = true;
            return Ok(());
        }
        let value: Value = serde_json::from_str(data).map_err(|_| {
            format!(
                "invalid JSON in stream chunk: {}",
                crate::util::truncate_chars(data, 200)
            )
        })?;
        self.feed_json(&value);
        Ok(())
    }

    pub fn feed_json(&mut self, value: &Value) {
        if let Some(usage) = value.get("usage").filter(|u| !u.is_null()) {
            self.usage = Some(parse_usage(usage));
        }

        let Some(choice) = value
            .get("choices")
            .and_then(|c| c.as_array())
            .and_then(|c| c.first())
        else {
            return;
        };

        if let Some(delta) = choice.get("delta") {
            if let Some(text) = text_of(delta.get("content")) {
                self.text.push_str(&text);
            }
            let reasoning = match &self.reasoning_field {
                Some(field) => text_of(delta.get(field)),
                None => text_of(delta.get("reasoning"))
                    .or_else(|| text_of(delta.get("reasoning_content"))),
            };
            if let Some(reasoning) = reasoning {
                self.reasoning.push_str(&reasoning);
            }
            if let Some(calls) = delta.get("tool_calls").and_then(|v| v.as_array()) {
                for (position, call) in calls.iter().enumerate() {
                    let index = call
                        .get("index")
                        .and_then(|v| v.as_u64())
                        .map(|v| v as usize)
                        .unwrap_or(position);
                    self.apply_tool_delta(index, call);
                }
            }
        }

        if let Some(reason) = choice.get("finish_reason").and_then(|v| v.as_str()) {
            self.finish_reason = Some(reason.to_string());
        }
    }

    fn apply_tool_delta(&mut self, index: usize, call: &Value) {
        let index = policy::find_or_insert(&mut self.calls, index, ToolAcc::default());
        let slot = &mut self.calls[index].payload;
        if let Some(id) = call.get("id").and_then(|v| v.as_str())
            && !id.is_empty()
        {
            slot.id.push_str(id);
        }
        if let Some(function) = call.get("function") {
            if let Some(name) = function.get("name").and_then(|v| v.as_str()) {
                slot.name.push_str(name);
            }
            if let Some(arguments) = function.get("arguments").and_then(|v| v.as_str()) {
                slot.arguments.push_str(arguments);
            }
        }
    }

    pub fn tool_calls(&self) -> Vec<ToolCall> {
        self.calls
            .iter()
            .map(|slot| &slot.payload)
            .enumerate()
            .map(|(position, call)| ToolCall {
                id: if call.id.is_empty() {
                    format!("call_{position}")
                } else {
                    call.id.clone()
                },
                name: call.name.clone(),
                args: parse_arguments(&call.arguments),
            })
            .collect()
    }

    pub(super) fn mark_response_call(&mut self, index: usize, id: &str, name: &str) -> bool {
        match self.calls.binary_search_by_key(&index, |slot| slot.index) {
            // A Responses item carries the whole identity, not Chat Completions
            // fragments. Replaying it must not append the same ID or name.
            Ok(at) => {
                let old = &self.calls[at].payload;
                super::responses::policy::same_identity(
                    old.id.as_bytes(),
                    old.name.as_bytes(),
                    id.as_bytes(),
                    name.as_bytes(),
                )
            }
            Err(at) => {
                self.calls.insert(
                    at,
                    policy::Slot {
                        index,
                        payload: ToolAcc {
                            id: id.to_owned(),
                            name: name.to_owned(),
                            arguments: String::new(),
                        },
                    },
                );
                true
            }
        }
    }

    pub(super) fn has_tool_calls(&self) -> bool {
        !self.calls.is_empty()
    }

    pub(super) fn response_tool_markers(&self) -> impl Iterator<Item = (usize, &str, &str)> {
        self.calls.iter().map(|slot| {
            (
                slot.index,
                slot.payload.id.as_str(),
                slot.payload.name.as_str(),
            )
        })
    }

    pub(super) fn set_response_calls<'a>(
        &mut self,
        calls: impl Iterator<Item = (usize, &'a str, &'a str, &'a str)>,
    ) {
        self.calls = calls
            .map(|(index, id, name, arguments)| policy::Slot {
                index,
                payload: ToolAcc {
                    id: id.to_owned(),
                    name: name.to_owned(),
                    arguments: arguments.to_owned(),
                },
            })
            .collect();
    }

    pub fn has_content(&self) -> bool {
        !self.text.is_empty() || !self.reasoning.is_empty() || !self.calls.is_empty()
    }

    /// A tool call has its name by now and was not announced yet.
    pub(super) fn has_new_call(&self) -> bool {
        self.calls
            .get(self.emitted_calls)
            .is_some_and(|call| !call.payload.name.is_empty())
    }

    /// Text appended since the last call, so a UI can render the answer as it
    /// arrives. Each piece is handed out exactly once, in order.
    pub fn take_pending(&mut self) -> Vec<Delta> {
        let mut out = Vec::new();
        if self.emitted_text < self.text.len() {
            out.push(Delta::Text(self.text[self.emitted_text..].to_string()));
            self.emitted_text = self.text.len();
        }
        if self.emitted_reasoning < self.reasoning.len() {
            out.push(Delta::Reasoning(
                self.reasoning[self.emitted_reasoning..].to_string(),
            ));
            self.emitted_reasoning = self.reasoning.len();
        }
        while let Some(call) = self.calls.get(self.emitted_calls)
            && !call.payload.name.is_empty()
        {
            out.push(Delta::Tool(call.payload.name.clone()));
            self.emitted_calls += 1;
        }
        out
    }
}

fn text_of(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(s) => Some(s.clone()),
        Value::Array(parts) => {
            let mut out = String::new();
            for part in parts {
                if let Some(text) = part.get("text").and_then(|v| v.as_str()) {
                    out.push_str(text);
                }
            }
            Some(out)
        }
        Value::Null => None,
        other => Some(other.to_string()),
    }
}

pub(crate) fn parse_usage(usage: &Value) -> Usage {
    let details = usage.get("prompt_tokens_details");
    let cached = details
        .and_then(|d| d.get("cached_tokens"))
        .or_else(|| usage.get("cached_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let cache_write = details
        .and_then(|d| d.get("cache_write_tokens"))
        .or_else(|| usage.get("cache_write_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    Usage {
        prompt_tokens: usage
            .get("prompt_tokens")
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        completion_tokens: usage
            .get("completion_tokens")
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        cached_tokens: cached,
        cache_write_tokens: cache_write,
        cost_usd: usage
            .get("cost")
            .and_then(Value::as_f64)
            .filter(|cost| cost.is_finite() && *cost >= 0.0),
        allowance: usage.get("allowance").filter(|v| !v.is_null()).cloned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn feed(asm: &mut Assembler, value: Value) {
        asm.feed_json(&value);
    }

    #[test]
    fn tool_call_fragments_assemble_across_chunks() {
        let mut asm = Assembler::new(None);
        feed(
            &mut asm,
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"bash","arguments":""}}]}}]}),
        );
        feed(
            &mut asm,
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"comm"}}]}}]}),
        );
        feed(
            &mut asm,
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"and\":\"ls\"}"}}]}}]}),
        );
        let calls = asm.tool_calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "call_1");
        assert_eq!(calls[0].name, "bash");
        assert_eq!(calls[0].args, json!({"command": "ls"}));
    }

    #[test]
    fn interleaved_sparse_call_indices_keep_their_own_fragments() {
        let mut asm = Assembler::new(None);
        for delta in [
            serde_json::json!({"index": 40000, "id": "c1", "function": {"name": "la", "arguments": "{\"v\":"}}),
            serde_json::json!({"index": 2, "id": "c0", "function": {"name": "read", "arguments": "{\"v\":0}"}}),
            serde_json::json!({"index": 40000, "function": {"name": "ter", "arguments": "1}"}}),
        ] {
            feed(
                &mut asm,
                serde_json::json!({"choices":[{"delta":{"tool_calls":[delta]}}]}),
            );
        }
        let calls = asm.tool_calls();
        assert_eq!(calls.len(), 2);
        assert_eq!((&*calls[0].id, &*calls[0].name), ("c0", "read"));
        assert_eq!((&*calls[1].id, &*calls[1].name), ("c1", "later"));
        assert_eq!(calls[0].args, serde_json::json!({"v": 0}));
        assert_eq!(calls[1].args, serde_json::json!({"v": 1}));
    }

    #[test]
    fn canonical_result_order_survives_repeated_reads_and_reverse_fragments() {
        let mut asm = Assembler::new(None);
        let order = [64, 0, 32, 8, 4, 3, 256];
        for index in order {
            asm.apply_tool_delta(
                index,
                &json!({"function":{"name":"read","arguments":"{\"id\":"}}),
            );
        }
        assert_eq!(asm.tool_calls().len(), order.len());
        for index in order.into_iter().rev() {
            asm.apply_tool_delta(
                index,
                &json!({"function":{"arguments":format!("{index}}}")}}),
            );
        }
        for (position, (call, index)) in asm
            .tool_calls()
            .into_iter()
            .zip([0, 3, 4, 8, 32, 64, 256])
            .enumerate()
        {
            assert_eq!(call.id, format!("call_{position}"));
            assert_eq!(call.name, "read");
            assert_eq!(call.args, json!({"id":index}));
        }
    }

    #[test]
    fn name_split_across_chunks_is_joined() {
        let mut asm = Assembler::new(None);
        feed(
            &mut asm,
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"x","function":{"name":"ba"}}]}}]}),
        );
        feed(
            &mut asm,
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"name":"sh","arguments":"{}"}}]}}]}),
        );
        assert_eq!(asm.tool_calls()[0].name, "bash");
    }

    #[test]
    fn finish_reason_is_captured() {
        let mut asm = Assembler::new(None);
        feed(
            &mut asm,
            json!({"choices":[{"delta":{},"finish_reason":"stop"}]}),
        );
        assert_eq!(asm.finish_reason.as_deref(), Some("stop"));
    }

    #[test]
    fn usage_only_final_chunk_is_captured() {
        let mut asm = Assembler::new(None);
        feed(
            &mut asm,
            json!({"choices":[],"usage":{
                "prompt_tokens": 120,
                "completion_tokens": 8,
                "prompt_tokens_details": {"cached_tokens": 96, "cache_write_tokens": 24}
            }}),
        );
        let usage = asm.usage.expect("usage");
        assert_eq!(usage.prompt_tokens, 120);
        assert_eq!(usage.completion_tokens, 8);
        assert_eq!(usage.cached_tokens, 96);
        assert_eq!(usage.cache_write_tokens, 24);
        assert_eq!(asm.text, "");
    }

    #[test]
    fn usage_allowance_is_read() {
        let mut asm = Assembler::new(None);
        feed(
            &mut asm,
            json!({"usage":{"prompt_tokens":1,"completion_tokens":2,"allowance":{"left":3}}}),
        );
        let usage = asm.usage.unwrap();
        assert_eq!(usage.prompt_tokens, 1);
        assert_eq!(usage.allowance, Some(json!({"left": 3})));
    }

    #[test]
    fn provider_reported_cost_is_read_when_present() {
        let usage = parse_usage(&json!({"prompt_tokens": 10, "cost": 0.00125}));
        assert_eq!(usage.cost_usd, Some(0.00125));
        assert_eq!(parse_usage(&json!({"prompt_tokens": 10})).cost_usd, None);
        assert_eq!(parse_usage(&json!({"cost": -1.0})).cost_usd, None);
    }

    #[test]
    fn configured_reasoning_field_wins() {
        let mut asm = Assembler::new(Some("thinking".into()));
        feed(
            &mut asm,
            json!({"choices":[{"delta":{"thinking":"hmm","reasoning":"no"}}]}),
        );
        assert_eq!(asm.reasoning, "hmm");
    }

    #[test]
    fn reasoning_content_fallback() {
        let mut asm = Assembler::new(None);
        feed(
            &mut asm,
            json!({"choices":[{"delta":{"reasoning_content":"deep"}}]}),
        );
        assert_eq!(asm.reasoning, "deep");
    }

    #[test]
    fn done_event_marks_completion() {
        let mut asm = Assembler::new(None);
        let event = SseEvent {
            event: None,
            data: "[DONE]".into(),
        };
        asm.feed_event(&event).unwrap();
        assert!(asm.done);
    }

    #[test]
    fn invalid_json_is_an_error() {
        let event = SseEvent {
            event: None,
            data: "{not json".into(),
        };
        let mut asm = Assembler::new(None);
        assert!(asm.feed_event(&event).is_err());
    }
}
