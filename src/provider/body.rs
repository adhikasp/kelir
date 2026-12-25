//! A request body that does not hold the conversation in memory.
//!
//! The message list is nearly all of a request, and nearly all of the list is tool output the
//! session log already holds. [`Rope`] keeps the JSON between those payloads and a [`LogSlice`]
//! for each of them; [`Stream`] reads them from the log while the request is being sent. The bytes
//! are exactly those `serde_json` writes for the same request, so a cached prefix stays cached.
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use bytes::Bytes;
use http_body::{Frame, SizeHint};
use serde_json::{Map, Value};

use super::chat::Text;
use crate::log::event::LogSlice;
use crate::util::{hash64, mix64};

/// A body up to this size is sent from memory, where the HTTP client can replay it on a redirect.
const IN_MEMORY: u64 = 1024 * 1024;

/// How much of a streamed body is in memory at a time.
const CHUNK: usize = 64 * 1024;

/// Bytes a [`Rope`] refers to instead of holding.
#[derive(Debug, Clone)]
enum Piece {
    /// The inside of a JSON string, in the session log.
    Logged(LogSlice),
    /// Base64, which JSON leaves as it is.
    Shared(Arc<str>),
}

impl Piece {
    fn len(&self) -> usize {
        match self {
            Piece::Logged(slice) => slice.escaped_len(),
            Piece::Shared(text) => text.len(),
        }
    }

    fn hash(&self) -> u64 {
        match self {
            Piece::Logged(slice) => slice.hash(),
            Piece::Shared(text) => hash64(text.as_bytes()),
        }
    }

    fn append(&self, out: &mut Vec<u8>) -> io::Result<()> {
        match self {
            Piece::Logged(slice) => slice.append_escaped(out),
            Piece::Shared(text) => {
                out.extend_from_slice(text.as_bytes());
                Ok(())
            }
        }
    }
}

/// JSON text with pieces from elsewhere at some positions.
#[derive(Debug, Clone, Default)]
pub struct Rope {
    text: Vec<u8>,
    /// Where in `text` each piece goes, in order.
    cuts: Vec<(usize, Piece)>,
    pieces: u64,
}

impl Rope {
    pub fn len(&self) -> u64 {
        self.text.len() as u64 + self.pieces
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn raw(&mut self, json: &str) {
        self.text.extend_from_slice(json.as_bytes());
    }

    /// `text` as a JSON string.
    pub fn string(&mut self, text: &str) {
        // Writing to a `Vec` and serialising a `str` cannot fail.
        let _ = serde_json::to_writer(&mut self.text, text);
    }

    /// A message's text as a JSON string.
    pub fn text(&mut self, text: &Text) {
        match text {
            Text::Owned(text) => self.string(text),
            Text::Logged { prefix, slice } => {
                self.string(prefix);
                self.text.pop();
                self.piece(Piece::Logged(slice.clone()));
                self.raw("\"");
            }
        }
    }

    /// A `data:` URL as a JSON string.
    pub fn shared(&mut self, url: &Arc<str>) {
        self.raw("\"");
        self.piece(Piece::Shared(Arc::clone(url)));
        self.raw("\"");
    }

    fn piece(&mut self, piece: Piece) {
        self.pieces += piece.len() as u64;
        self.cuts.push((self.text.len(), piece));
    }

    pub fn to_bytes(&self) -> io::Result<Vec<u8>> {
        let mut out = Vec::with_capacity(usize::try_from(self.len()).unwrap_or_default());
        let mut at = 0;
        for (cut, piece) in &self.cuts {
            out.extend_from_slice(&self.text[at..*cut]);
            piece.append(&mut out)?;
            at = *cut;
        }
        out.extend_from_slice(&self.text[at..]);
        Ok(out)
    }

    /// `"key":`, after a comma when this is not the first field of its object.
    pub fn key(&mut self, first: &mut bool, key: &str) {
        self.raw(if std::mem::take(first) { "{" } else { "," });
        self.string(key);
        self.raw(":");
    }

    fn hash(&self, seed: u64) -> u64 {
        let mut hash = seed;
        let mut at = 0;
        for (cut, piece) in &self.cuts {
            hash = mix64(hash, hash64(&self.text[at..*cut]));
            hash = mix64(hash, piece.hash());
            at = *cut;
        }
        mix64(hash, hash64(&self.text[at..]))
    }
}

/// The JSON object sent to a provider: ordinary fields, and one list held as a [`Rope`].
#[derive(Debug, Clone)]
pub struct Body {
    fields: Map<String, Value>,
    list_key: &'static str,
    /// List items before the conversation (the Responses API takes its tools there).
    lead: Vec<Value>,
    /// The conversation's items, comma separated.
    list: Arc<Rope>,
}

impl Body {
    pub fn new(list_key: &'static str, lead: Vec<Value>, list: Rope) -> Self {
        Self {
            fields: Map::new(),
            list_key,
            lead,
            list: Arc::new(list),
        }
    }

    pub fn get(&self, field: &str) -> Option<&Value> {
        self.fields.get(field)
    }

    pub fn set(&mut self, field: &str, value: Value) {
        self.fields.insert(field.to_string(), value);
    }

    pub fn remove(&mut self, field: &str) {
        self.fields.remove(field);
    }

    /// Drop the list items that come before the conversation.
    pub fn clear_lead(&mut self) {
        self.lead.clear();
    }

    /// The JSON before and after the conversation's items. Keys are in the order `serde_json`
    /// gives them, which is sorted.
    fn frame(&self) -> (Vec<u8>, Vec<u8>) {
        let mut head = Rope::default();
        let mut first = true;
        let field = |rope: &mut Rope, first: &mut bool, key: &str, value: &Value| {
            rope.key(first, key);
            let _ = serde_json::to_writer(&mut rope.text, value);
        };
        let split = |key: &str| key < self.list_key;
        for (key, value) in self.fields.iter().filter(|(key, _)| split(key)) {
            field(&mut head, &mut first, key, value);
        }
        head.key(&mut first, self.list_key);
        head.raw("[");
        for (index, item) in self.lead.iter().enumerate() {
            if index > 0 {
                head.raw(",");
            }
            let _ = serde_json::to_writer(&mut head.text, item);
        }
        if !self.lead.is_empty() && !self.list.is_empty() {
            head.raw(",");
        }
        let mut tail = Rope::default();
        tail.raw("]");
        for (key, value) in self.fields.iter().filter(|(key, _)| !split(key)) {
            field(&mut tail, &mut first, key, value);
        }
        tail.raw("}");
        (head.text, tail.text)
    }

    /// The exact number of bytes on the wire, and a fingerprint of them. Neither reads the log.
    pub fn measure(&self) -> (u64, String) {
        let (head, tail) = self.frame();
        let hash = mix64(self.list.hash(hash64(&head)), hash64(&tail));
        let len = head.len() as u64 + self.list.len() + tail.len() as u64;
        (len, format!("{hash:016x}"))
    }

    pub fn stream(&self) -> Stream {
        let (head, tail) = self.frame();
        Stream {
            left: head.len() as u64 + self.list.len() + tail.len() as u64,
            head: Some(head),
            list: Arc::clone(&self.list),
            text_at: 0,
            cut_at: 0,
            tail: Some(tail),
        }
    }

    pub fn to_bytes(&self) -> io::Result<Vec<u8>> {
        let mut stream = self.stream();
        let mut out = Vec::with_capacity(usize::try_from(stream.left).unwrap_or_default());
        while stream.fill(&mut out, usize::MAX)? {}
        Ok(out)
    }

    /// The body as a JSON value, for a reader that wants to look inside.
    pub fn to_value(&self) -> io::Result<Value> {
        Ok(serde_json::from_slice(&self.to_bytes()?)?)
    }

    /// What to hand the HTTP client, and whether it can only be sent once.
    pub fn to_http(&self) -> io::Result<(reqwest::Body, bool)> {
        let stream = self.stream();
        if stream.left <= IN_MEMORY {
            Ok((self.to_bytes()?.into(), false))
        } else {
            Ok((reqwest::Body::wrap(stream), true))
        }
    }
}

/// A body on its way out, a chunk at a time.
#[derive(Debug)]
pub struct Stream {
    head: Option<Vec<u8>>,
    list: Arc<Rope>,
    text_at: usize,
    cut_at: usize,
    tail: Option<Vec<u8>>,
    left: u64,
}

impl Stream {
    /// Append at least `want` more bytes to `out`, or all that is left. False once nothing is.
    fn fill(&mut self, out: &mut Vec<u8>, want: usize) -> io::Result<bool> {
        let start = out.len();
        if let Some(head) = self.head.take() {
            out.extend_from_slice(&head);
        }
        while self.tail.is_some() && out.len() - start < want {
            let cut = self.list.cuts.get(self.cut_at);
            let end = cut.map_or(self.list.text.len(), |(at, _)| *at);
            // The text between two payloads is short, except when little of the context is in
            // the log, so it is split too.
            let stop = end.min(self.text_at.saturating_add(CHUNK));
            out.extend_from_slice(&self.list.text[self.text_at..stop]);
            self.text_at = stop;
            if stop < end {
                continue;
            }
            if let Some((_, piece)) = cut {
                piece.append(out)?;
                self.cut_at += 1;
            } else if let Some(tail) = self.tail.take() {
                out.extend_from_slice(&tail);
            }
        }
        self.left = self.left.saturating_sub((out.len() - start) as u64);
        Ok(out.len() > start)
    }
}

impl http_body::Body for Stream {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        let mut chunk = Vec::with_capacity(CHUNK + CHUNK / 4);
        // The log is a local file and was just read or written, so this is a copy from memory.
        Poll::Ready(match self.fill(&mut chunk, CHUNK) {
            Ok(true) => Some(Ok(Frame::data(chunk.into()))),
            Ok(false) => None,
            Err(error) => Some(Err(error)),
        })
    }

    fn is_end_stream(&self) -> bool {
        self.tail.is_none()
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.left)
    }
}

#[cfg(test)]
mod tests;
