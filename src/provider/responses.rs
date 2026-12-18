//! ChatGPT-plan inference through the public Responses endpoint. The session
//! continues to own its history and tool execution; this module only maps wire formats.

use serde_json::{Value, json};

use super::ProviderError;
use super::chat::ChatMessage;
use super::sse::SseEvent;
use super::stream::{Assembler, Usage};

pub(super) fn build_request(
    model: &str,
    messages: &[ChatMessage],
    tools: &[Value],
    effort: Option<&str>,
    parallel_calls: bool,
) -> Value {
    let mut input = Vec::new();
    let functions: Vec<_> = tools
        .iter()
        .filter(|tool| tool["type"] == "function")
        .filter_map(|tool| {
            let mut function = tool["function"].as_object()?.clone();
            function.insert("type".into(), json!("function"));
            // Kelir's schemas are not necessarily OpenAI strict schemas.
            function.insert("strict".into(), json!(false));
            Some(Value::Object(function))
        })
        .collect();
    if !functions.is_empty() {
        input.push(json!({"type": "additional_tools", "role": "developer", "tools": functions}));
    }
    for message in messages {
        match message.role.as_str() {
            "tool" => {
                if let Some(call_id) = &message.tool_call_id {
                    input.push(json!({
                        "type": "function_call_output",
                        "call_id": call_id,
                        "output": message.content.as_deref().unwrap_or_default()
                    }));
                }
            }
            "assistant" => {
                if let Some(text) = message.content.as_deref().filter(|text| !text.is_empty()) {
                    input.push(json!({"role": "assistant", "content": text}));
                }
                for call in message.tool_calls.iter().flatten() {
                    input.push(json!({
                        "type": "function_call",
                        "call_id": call.id,
                        "name": call.function.name,
                        "arguments": call.function.arguments
                    }));
                }
            }
            "user" if !message.images.is_empty() => {
                let mut parts = Vec::new();
                if let Some(text) = &message.content {
                    parts.push(json!({"type": "input_text", "text": text}));
                }
                parts.extend(message.images.iter().map(|image| {
                    json!({"type": "input_image", "image_url": image.data_url, "detail": "auto"})
                }));
                input.push(json!({"role": "user", "content": parts}));
            }
            role => {
                if let Some(text) = &message.content {
                    // The preview rejects system messages. Developer items preserve the
                    // position of Kelir's instructions in the replayable input sequence.
                    let role = if role == "system" { "developer" } else { role };
                    input.push(json!({"role": role, "content": text}));
                }
            }
        }
    }

    let mut body = json!({"model": model, "input": input, "store": false, "stream": true});
    if !tools.is_empty() && parallel_calls {
        body["parallel_tool_calls"] = json!(true);
    }
    if let Some(effort) = effort.filter(|effort| !effort.is_empty()) {
        body["reasoning"] = json!({"effort": effort});
    }
    body
}

pub(super) fn feed_event(assembler: &mut Assembler, event: &SseEvent) -> Result<(), ProviderError> {
    let data = event.data.trim();
    // Unlike Chat Completions, [DONE] cannot stand in for response.completed.
    if data.is_empty() || data == "[DONE]" {
        return Ok(());
    }
    let value: Value = serde_json::from_str(data)
        .map_err(|_| stream_error(assembler, "invalid JSON in Responses stream", true))?;
    let kind = value["type"].as_str().or(event.event.as_deref());
    match kind {
        Some("response.output_text.delta" | "response.refusal.delta") => {
            if let Some(delta) = value["delta"].as_str() {
                assembler.text.push_str(delta);
            }
        }
        Some("response.reasoning_summary_text.delta") => {
            if let Some(delta) = value["delta"].as_str() {
                assembler.reasoning.push_str(delta);
            }
        }
        Some("response.output_item.added") if value["item"]["type"] == "function_call" => {
            let item = &value["item"];
            let (Some(index), Some(id), Some(name)) = (
                value["output_index"].as_u64(),
                item["call_id"].as_str().filter(|s| !s.is_empty()),
                item["name"].as_str().filter(|s| !s.is_empty()),
            ) else {
                return Err(stream_error(
                    assembler,
                    "invalid Responses function call",
                    false,
                ));
            };
            // Remember that a call started so an interrupted stream is not resent.
            // The terminal response is authoritative for the complete arguments.
            assembler.feed_json(&json!({"choices":[{"delta":{"tool_calls":[
                {"index":index,"id":id,"function":{"name":name}}
            ]}}]}));
        }
        Some("response.completed") => complete(assembler, &value["response"])?,
        Some("response.failed" | "error") => {
            let error = match kind {
                Some("response.failed") => &value["response"]["error"],
                _ => &value,
            };
            return Err(response_error(assembler, error));
        }
        Some("response.incomplete") => {
            let reason = value["response"]["incomplete_details"]["reason"].as_str();
            let message = match reason {
                Some("max_output_tokens") => "ChatGPT stopped before completing the output",
                Some("content_filter") => {
                    "ChatGPT did not complete the response because of a content filter"
                }
                _ => "ChatGPT did not complete the response",
            };
            return Err(stream_error(assembler, message, false));
        }
        _ => {}
    }
    Ok(())
}

fn complete(assembler: &mut Assembler, response: &Value) -> Result<(), ProviderError> {
    let mut final_text = String::new();
    let mut calls = Vec::new();
    let output = response["output"]
        .as_array()
        .ok_or_else(|| stream_error(assembler, "Responses completion omitted its output", true))?;
    for (index, item) in output.iter().enumerate() {
        match item["type"].as_str() {
            Some("function_call") => {
                let (Some(id), Some(name), Some(arguments)) = (
                    item["call_id"].as_str().filter(|s| !s.is_empty()),
                    item["name"].as_str().filter(|s| !s.is_empty()),
                    item["arguments"].as_str(),
                ) else {
                    return Err(stream_error(
                        assembler,
                        "invalid completed Responses function call",
                        false,
                    ));
                };
                calls.push(json!({
                    "index":index,"id":id,"function":{"name":name,"arguments":arguments}
                }));
            }
            Some("message") => {
                for part in item["content"].as_array().into_iter().flatten() {
                    let text = match part["type"].as_str() {
                        Some("output_text") => part["text"].as_str(),
                        Some("refusal") => part["refusal"].as_str(),
                        _ => None,
                    };
                    if let Some(text) = text {
                        final_text.push_str(text);
                    }
                }
            }
            _ => {}
        }
    }
    // A terminal frame can supply text that was not separately sent as a delta.
    // Never replace text already delivered to the UI while tracking live byte offsets.
    if final_text.starts_with(&assembler.text) {
        assembler.text.push_str(&final_text[assembler.text.len()..]);
    } else {
        return Err(stream_error(
            assembler,
            "Responses text disagreed with completion",
            false,
        ));
    }
    // Fill in-progress markers from the authoritative terminal output. Output
    // indices are global (including text and reasoning), not tool ordinals.
    let started = assembler.tool_calls();
    if started.is_empty() {
        assembler.feed_json(&json!({"choices":[{"delta":{"tool_calls":calls}}]}));
    } else {
        let mut delta = Vec::new();
        for call in &calls {
            let id = call["id"].as_str().unwrap_or_default();
            let existing = started.iter().find(|existing| existing.id == id);
            if let Some(existing) = existing {
                if Some(existing.name.as_str()) != call["function"]["name"].as_str() {
                    return Err(stream_error(
                        assembler,
                        "Responses function name changed during completion",
                        false,
                    ));
                }
                delta.push(json!({"index": call["index"], "function":{"arguments": call["function"]["arguments"]}}));
            } else {
                delta.push(call.clone());
            }
        }
        if started
            .iter()
            .any(|existing| !calls.iter().any(|call| call["id"] == existing.id))
        {
            return Err(stream_error(
                assembler,
                "Responses completion omitted a started function call",
                false,
            ));
        }
        assembler.feed_json(&json!({"choices":[{"delta":{"tool_calls":delta}}]}));
        let assembled = assembler.tool_calls();
        if assembled.len() != calls.len()
            || assembled.iter().zip(&calls).any(|(actual, expected)| {
                expected["id"] != actual.id
                    || expected["function"]["name"] != actual.name
                    || expected["function"]["arguments"]
                        .as_str()
                        .map(super::chat::parse_arguments)
                        .as_ref()
                        != Some(&actual.args)
            })
        {
            return Err(stream_error(
                assembler,
                "Responses completion rearranged function calls",
                false,
            ));
        }
    }

    if let Some(usage) = response["usage"].as_object() {
        let count = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or_default();
        assembler.usage = Some(Usage {
            prompt_tokens: count("input_tokens"),
            completion_tokens: count("output_tokens"),
            cached_tokens: usage
                .get("input_tokens_details")
                .and_then(|value| value["cached_tokens"].as_u64())
                .unwrap_or_default(),
            ..Usage::default()
        });
    }
    assembler.finish_reason = Some(
        if calls.is_empty() {
            "stop"
        } else {
            "tool_calls"
        }
        .into(),
    );
    assembler.done = true;
    Ok(())
}

fn response_error(assembler: &Assembler, error: &Value) -> ProviderError {
    // Do not log raw event text: it can quote user material or credentials.
    let mut result = match error["code"].as_str() {
        Some("subscription_sharing_usage_limit_exceeded") => ProviderError {
            status: Some(429),
            ..ProviderError::new(
                format!(
                    "ChatGPT plan usage limit reached. Manage usage: {}",
                    super::siwc::USAGE_URL
                ),
                false,
            )
        },
        Some("subscription_sharing_user_not_eligible") => ProviderError::http(
            403,
            "ChatGPT plan usage is not available for this account or workspace",
            None,
        ),
        Some("subscription_sharing_usage_unavailable") => ProviderError::http(
            503,
            "ChatGPT could not check plan usage; retry shortly",
            None,
        ),
        Some("context_length_exceeded") => ProviderError::http(
            400,
            "context_length_exceeded: ChatGPT refused the input length",
            None,
        ),
        _ => ProviderError::new("ChatGPT Responses request failed", false),
    };
    if !assembler.tool_calls().is_empty() {
        result.tool_call_started = true;
        result.retryable = false;
    }
    result
}

fn stream_error(assembler: &Assembler, message: &str, retryable: bool) -> ProviderError {
    let tool_call_started = !assembler.tool_calls().is_empty();
    let mut result = ProviderError::new(message, retryable && !tool_call_started);
    result.tool_call_started = tool_call_started;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{
        chat::{ImagePart, ToolCall},
        stream::Delta,
    };

    fn event(assembler: &mut Assembler, value: Value) -> Result<(), ProviderError> {
        feed_event(
            assembler,
            &SseEvent {
                event: None,
                data: value.to_string(),
            },
        )
    }

    #[test]
    fn request_uses_stateless_input_and_supported_local_tool_declarations() {
        let call = ToolCall {
            id: "call_1".into(),
            name: "bash".into(),
            args: json!({"command": "pwd"}),
        };
        let messages = [
            ChatMessage::system("developer instruction"),
            ChatMessage::user_with_images(
                "what is this?",
                vec![ImagePart::png("data:image/png;base64,dGVzdA==")],
            ),
            ChatMessage::assistant("I'll check.", &[call]),
            ChatMessage::tool("call_1", "/workspace"),
        ];
        let tools = [
            json!({"type":"function","function":{"name":"bash","description":"Run a command","parameters":{"type":"object","properties":{"command":{"type":"string"}},"required":["command"]}}}),
        ];
        let body = build_request("m", &messages, &tools, Some("high"), true);
        assert_eq!(body["model"], "m");
        assert_eq!(body["store"], false);
        assert_eq!(body["stream"], true);
        for field in [
            "messages",
            "previous_response_id",
            "tools",
            "stream_options",
        ] {
            assert!(!body.as_object().unwrap().contains_key(field), "{field}");
        }
        assert_eq!(body["reasoning"], json!({"effort": "high"}));
        assert_eq!(body["parallel_tool_calls"], true);
        let input = body["input"].as_array().unwrap();
        assert_eq!(input[0]["role"], "developer");
        assert_eq!(input[0]["type"], "additional_tools");
        assert_eq!(input[0]["tools"][0]["name"], "bash");
        assert_eq!(input[0]["tools"][0]["strict"], false);
        assert_eq!(
            input[1],
            json!({"role":"developer","content":"developer instruction"})
        );
        assert_eq!(
            input[2]["content"][1],
            json!({"type":"input_image", "detail":"auto","image_url":"data:image/png;base64,dGVzdA=="})
        );
        assert_eq!(
            input[3],
            json!({"role":"assistant","content":"I'll check."})
        );
        assert_eq!(
            input[4],
            json!({"type":"function_call","call_id":"call_1","name":"bash","arguments":"{\"command\":\"pwd\"}"})
        );
        assert_eq!(
            input[5],
            json!({"type":"function_call_output","call_id":"call_1","output":"/workspace"})
        );
    }

    #[test]
    fn live_text_and_terminal_tools_and_usage_are_not_duplicated() {
        let mut assembler = Assembler::new(None);
        event(
            &mut assembler,
            json!({"type":"response.output_text.delta","delta":"Checking…"}),
        )
        .unwrap();
        assert_eq!(
            assembler.take_pending(),
            vec![Delta::Text("Checking…".into())]
        );
        event(&mut assembler, json!({"type":"response.output_item.added","output_index":1,"item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"bash","arguments":""}})).unwrap();
        event(&mut assembler, json!({"type":"response.function_call_arguments.delta","output_index":1,"delta":"{\"command\":"})).unwrap();
        assert!(!assembler.done);
        event(&mut assembler, json!({"type":"response.completed","response":{"usage":{"input_tokens":12,"output_tokens":3,"input_tokens_details":{"cached_tokens":8}},"output":[
            {"type":"message","content":[{"type":"output_text","text":"Checking…"}]},
            {"type":"function_call","id":"fc_1","call_id":"call_1","name":"bash","arguments":"{\"command\":\"pwd\"}"}
        ]}})).unwrap();
        assert!(assembler.done);
        assert!(assembler.take_pending().is_empty());
        assert_eq!(assembler.finish_reason.as_deref(), Some("tool_calls"));
        let calls = assembler.tool_calls();
        assert_eq!(calls[0].id, "call_1");
        assert_eq!(calls[0].args, json!({"command": "pwd"}));
        let usage = assembler.usage.unwrap();
        assert_eq!(
            (
                usage.prompt_tokens,
                usage.completion_tokens,
                usage.cached_tokens
            ),
            (12, 3, 8)
        );
    }

    #[test]
    fn explicit_errors_and_done_sentinel_are_not_success() {
        let mut assembler = Assembler::new(None);
        feed_event(
            &mut assembler,
            &SseEvent {
                event: None,
                data: "[DONE]".into(),
            },
        )
        .unwrap();
        assert!(!assembler.done);
        let error = event(&mut assembler, json!({"type":"response.failed","response":{"error":{"code":"subscription_sharing_usage_limit_exceeded","message":"do not expose"}}})).unwrap_err();
        assert!(!error.retryable);
        assert!(!error.message.contains("do not expose"));
        let error = event(&mut assembler, json!({"type":"response.incomplete","response":{"incomplete_details":{"reason":"max_output_tokens"}}})).unwrap_err();
        assert!(!error.retryable);
        assert!(!assembler.done);
    }

    #[test]
    fn malformed_stream_after_tool_marker_does_not_retry() {
        let mut assembler = Assembler::new(None);
        event(&mut assembler, json!({"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","call_id":"call_1","name":"bash"}})).unwrap();
        let error = feed_event(
            &mut assembler,
            &SseEvent {
                event: None,
                data: "{invalid".into(),
            },
        )
        .unwrap_err();
        assert!(error.tool_call_started);
        assert!(!error.retryable);
        assert!(!assembler.done);
    }
}
