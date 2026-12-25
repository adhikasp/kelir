//! Chat messages in the OpenAI Chat Completions shape.
//! The fold produces these; the request builder serialises them unchanged, so a request's
//! message prefix is byte-identical from one step to the next.

use std::borrow::Cow;
use std::io;
use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::body::Rope;
use crate::log::event::{LogSlice, Payload};

/// A tool call with its arguments resolved (never spilled): what the loop
/// executes and what the request carries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub args: Value,
}

/// Text in a message: held in memory, or left in the session log with words of kelir's own before
/// it. Which one it is changes nothing for the provider.
#[derive(Debug, Clone)]
pub enum Text {
    Owned(String),
    Logged { prefix: String, slice: LogSlice },
}

impl Text {
    /// A payload's text after `prefix`, reading a blob back if needed.
    pub fn of(payload: &Payload, prefix: &str, session_dir: &Path) -> Result<Self, String> {
        if let Payload::Logged(slice) = payload {
            return Ok(Text::Logged {
                prefix: prefix.to_string(),
                slice: slice.clone(),
            });
        }
        let mut text = payload.resolve_text(session_dir)?;
        text.insert_str(0, prefix);
        Ok(Text::Owned(text))
    }

    /// Tool-call arguments as the wire carries them: a string as it is, anything else as JSON.
    pub fn arguments(args: &Payload, session_dir: &Path) -> Result<Self, String> {
        match args {
            Payload::Blob(_) => args
                .resolve(session_dir)
                .map(|value| Text::Owned(arguments_string(&value))),
            _ => Text::of(args, "", session_dir),
        }
    }

    pub fn is_empty(&self) -> bool {
        // Only a long payload stays in the log.
        matches!(self, Text::Owned(text) if text.is_empty())
    }

    pub fn read(&self) -> io::Result<Cow<'_, str>> {
        match self {
            Text::Owned(text) => Ok(Cow::Borrowed(text)),
            Text::Logged { prefix, slice } => Ok(Cow::Owned(prefix.clone() + &slice.text()?)),
        }
    }
}

impl PartialEq for Text {
    fn eq(&self, other: &Self) -> bool {
        matches!((self.read(), other.read()), (Ok(a), Ok(b)) if a == b)
    }
}

impl From<&str> for Text {
    fn from(text: &str) -> Self {
        Text::Owned(text.to_string())
    }
}

impl From<String> for Text {
    fn from(text: String) -> Self {
        Text::Owned(text)
    }
}

/// A tool call as a request replays it.
#[derive(Debug, Clone, PartialEq)]
pub struct ApiToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Text,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChatMessage {
    pub role: &'static str,
    pub content: Option<Text>,
    pub tool_calls: Vec<ApiToolCall>,
    pub tool_call_id: Option<String>,
    /// Image parts, when this message carries any.
    pub images: Vec<ImagePart>,
    /// An assistant turn's reasoning, kept off the wire unless the provider asks for it back
    /// ([`crate::provider::build_request`] adds it then).
    pub reasoning: Option<Text>,
}

/// One image in a message: a `data:` URL and its MIME type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImagePart {
    pub mime: String,
    /// Shared, because a message is copied into every request and an image is megabytes.
    pub data_url: Arc<str>,
}

impl ImagePart {
    pub fn png(data_url: impl Into<Arc<str>>) -> Self {
        Self {
            mime: "image/png".into(),
            data_url: data_url.into(),
        }
    }
}

impl ChatMessage {
    fn new(role: &'static str, content: Option<Text>) -> Self {
        Self {
            role,
            content,
            tool_calls: Vec::new(),
            tool_call_id: None,
            images: Vec::new(),
            reasoning: None,
        }
    }

    pub fn system(text: &str) -> Self {
        Self::new("system", Some(text.into()))
    }

    pub fn user(text: impl Into<Text>) -> Self {
        Self::new("user", Some(text.into()))
    }

    /// A user message that carries images: the text (when any) and one image
    /// part per attachment.
    pub fn user_with_images(text: &str, images: Vec<ImagePart>) -> Self {
        Self {
            images,
            ..Self::new("user", (!text.is_empty()).then(|| text.into()))
        }
    }

    /// An assistant turn. A turn that only calls tools has no `content`,
    /// which OpenAI-compatible APIs accept and expect.
    pub fn assistant(text: impl Into<Text>, tool_calls: Vec<ApiToolCall>) -> Self {
        let text = text.into();
        let content = (!text.is_empty() || tool_calls.is_empty()).then_some(text);
        Self {
            tool_calls,
            ..Self::new("assistant", content)
        }
    }

    /// An assistant turn with the reasoning that preceded it (empty reasoning is dropped).
    pub fn with_reasoning(mut self, reasoning: impl Into<Text>) -> Self {
        self.reasoning = Some(reasoning.into()).filter(|text| !text.is_empty());
        self
    }

    pub fn tool(call_id: &str, content: impl Into<Text>) -> Self {
        Self {
            tool_call_id: Some(call_id.to_string()),
            ..Self::new("tool", Some(content.into()))
        }
    }

    /// The message's text, when it has any and the log can still be read.
    pub fn text(&self) -> Option<String> {
        Some(self.content.as_ref()?.read().ok()?.into_owned())
    }

    /// Write the message as a Chat Completions object: `content` is a string unless the message
    /// carries images, in which case it is the list of text and image parts that OpenAI-compatible
    /// providers expect. Reasoning goes out under `reasoning_key`, when the provider wants it.
    pub fn write(&self, out: &mut Rope, reasoning_key: Option<&str>) {
        self.write_with(out, reasoning_key, &self.images);
    }

    /// The same without the images: what the text of a message weighs.
    pub fn write_text_only(&self, out: &mut Rope) {
        self.write_with(out, None, &[]);
    }

    fn write_with(&self, out: &mut Rope, reasoning_key: Option<&str>, images: &[ImagePart]) {
        const KEYS: [&str; 4] = ["content", "role", "tool_call_id", "tool_calls"];
        let mut first = true;
        let Some((extra, reasoning)) = reasoning_key.zip(self.reasoning.as_ref()) else {
            for key in KEYS {
                self.write_field(out, &mut first, key, images);
            }
            out.raw("}");
            return;
        };
        // The provider names this key, so it may sort anywhere, or replace a field.
        for key in KEYS.into_iter().filter(|key| *key < extra) {
            self.write_field(out, &mut first, key, images);
        }
        out.key(&mut first, extra);
        out.text(reasoning);
        for key in KEYS.into_iter().filter(|key| *key > extra) {
            self.write_field(out, &mut first, key, images);
        }
        out.raw("}");
    }

    fn write_field(&self, out: &mut Rope, first: &mut bool, key: &str, images: &[ImagePart]) {
        match key {
            "content" if !images.is_empty() => {
                out.key(first, key);
                let mut open = "[";
                if let Some(text) = &self.content {
                    out.raw(r#"[{"text":"#);
                    out.text(text);
                    out.raw(r#","type":"text"}"#);
                    open = ",";
                }
                for image in images {
                    out.raw(std::mem::replace(&mut open, ","));
                    out.raw(r#"{"image_url":{"url":"#);
                    out.shared(&image.data_url);
                    out.raw(r#"},"type":"image_url"}"#);
                }
                out.raw("]");
            }
            "content" => {
                if let Some(text) = &self.content {
                    out.key(first, key);
                    out.text(text);
                }
            }
            "role" => {
                out.key(first, key);
                out.string(self.role);
            }
            "tool_call_id" => {
                if let Some(id) = &self.tool_call_id {
                    out.key(first, key);
                    out.string(id);
                }
            }
            _ if self.tool_calls.is_empty() => {}
            _ => {
                out.key(first, key);
                let mut open = "[";
                for call in &self.tool_calls {
                    out.raw(std::mem::replace(&mut open, ","));
                    out.raw(r#"{"function":{"arguments":"#);
                    out.text(&call.arguments);
                    out.raw(r#","name":"#);
                    out.string(&call.name);
                    out.raw(r#"},"id":"#);
                    out.string(&call.id);
                    out.raw(r#","type":"function"}"#);
                }
                out.raw("]");
            }
        }
    }

    /// The Chat Completions form as a value, for a reader rather than a provider.
    pub fn to_wire(&self) -> io::Result<Value> {
        let mut out = Rope::default();
        self.write(&mut out, None);
        Ok(serde_json::from_slice(&out.to_bytes()?)?)
    }
}

impl From<&ToolCall> for ApiToolCall {
    fn from(call: &ToolCall) -> Self {
        ApiToolCall {
            id: call.id.clone(),
            name: call.name.clone(),
            arguments: arguments_string(&call.args).into(),
        }
    }
}

/// Tool-argument text for the wire: objects are serialised, a string stored
/// as-is (some providers stream arguments as pre-encoded JSON text).
pub fn arguments_string(args: &Value) -> String {
    match args {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Parse streamed argument text into the value we store in the log.
pub fn parse_arguments(raw: &str) -> Value {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Value::Object(serde_json::Map::new());
    }
    serde_json::from_str(trimmed).unwrap_or_else(|_| Value::String(raw.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(id: &str, args: Value) -> ToolCall {
        ToolCall {
            id: id.into(),
            name: "bash".into(),
            args,
        }
    }

    #[test]
    fn assistant_with_only_tools_has_null_content() {
        let msg = ChatMessage::assistant("", vec![(&call("c1", json!({"command": "ls"}))).into()]);
        let value = msg.to_wire().unwrap();
        assert!(value["content"].is_null());
        assert_eq!(value["role"], "assistant");
        assert_eq!(value["tool_calls"][0]["type"], "function");
        assert_eq!(value["tool_calls"][0]["function"]["name"], "bash");
        assert_eq!(
            value["tool_calls"][0]["function"]["arguments"],
            "{\"command\":\"ls\"}"
        );
    }

    #[test]
    fn assistant_with_text_and_calls_keeps_text() {
        let msg = ChatMessage::assistant("working", vec![(&call("c1", json!({}))).into()]);
        assert_eq!(msg.text().as_deref(), Some("working"));
    }

    #[test]
    fn tool_message_carries_call_id() {
        let value = ChatMessage::tool("c9", "ok").to_wire().unwrap();
        assert_eq!(value["role"], "tool");
        assert_eq!(value["tool_call_id"], "c9");
        assert_eq!(value["content"], "ok");
    }

    #[test]
    fn string_arguments_are_not_double_encoded() {
        let c = call("c1", Value::String("{\"command\":\"pwd\"}".into()));
        assert_eq!(arguments_string(&c.args), "{\"command\":\"pwd\"}");
    }

    #[test]
    fn parse_arguments_handles_empty_garbage_and_objects() {
        assert_eq!(parse_arguments(""), json!({}));
        assert_eq!(parse_arguments("   "), json!({}));
        assert_eq!(parse_arguments("{\"a\":1}"), json!({"a": 1}));
        assert_eq!(parse_arguments("not json"), json!("not json"));
    }
}
