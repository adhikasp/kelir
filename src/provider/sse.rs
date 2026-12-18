//! Incremental Server-Sent Events parser.
//! Bytes arrive in arbitrary pieces, so the parser buffers until a full event block is present.
//! Both `\n\n` and `\r\n\r\n` framing are accepted, `data:` lines are joined with `\n`, and
//! comment/keepalive blocks are skipped.

mod fields;
mod framing;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
}

#[derive(Debug, Default)]
pub struct SseParser {
    buf: Vec<u8>,
}

impl SseParser {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, chunk: &[u8]) {
        self.buf.extend_from_slice(chunk);
    }

    pub fn has_pending(&self) -> bool {
        !self.buf.is_empty()
    }

    /// The next complete event, if one has arrived.
    pub fn next_event(&mut self) -> Option<SseEvent> {
        loop {
            let (remaining, block) = framing::take_frame(std::mem::take(&mut self.buf));
            self.buf = remaining;
            let block = block?;
            if let Some(event) = parse_block(&block) {
                return Some(event);
            }
            // Comment-only or empty block: try the next one.
        }
    }

    /// Drain the rest, for diagnostics when a stream ends mid-block.
    pub fn take_remainder(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.buf)
    }
}

fn parse_block(block: &[u8]) -> Option<SseEvent> {
    let text = String::from_utf8_lossy(block);
    let mut event = None;
    let mut data: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        match fields::parse_field(line.as_bytes()) {
            Some(fields::Field::Data(start)) => data.push(line[start..].to_string()),
            Some(fields::Field::Event(start)) => event = Some(line[start..].to_string()),
            None => {}
        }
    }
    if data.is_empty() {
        return None;
    }
    Some(SseEvent {
        event,
        data: data.join("\n"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(parser: &mut SseParser) -> Vec<SseEvent> {
        let mut out = Vec::new();
        while let Some(event) = parser.next_event() {
            out.push(event);
        }
        out
    }

    #[test]
    fn framing_matches_the_original_search_for_all_short_buffers() {
        let alphabet = b"\r\n:x";
        for len in 0..=7 {
            for mut encoded in 0..4_usize.pow(len) {
                let bytes: Vec<u8> = (0..len)
                    .map(|_| {
                        let byte = alphabet[encoded % 4];
                        encoded /= 4;
                        byte
                    })
                    .collect();
                let expected = bytes
                    .windows(4)
                    .position(|window| window == b"\r\n\r\n")
                    .map(|at| (at, 4))
                    .into_iter()
                    .chain(
                        bytes
                            .windows(2)
                            .position(|window| window == b"\n\n")
                            .map(|at| (at, 2)),
                    )
                    .min();
                assert_eq!(framing::first_boundary(&bytes), expected, "{bytes:?}");
                let (remaining, frame) = framing::take_frame(bytes.clone());
                match expected {
                    Some((at, width)) => {
                        assert_eq!(frame.as_deref(), Some(&bytes[..at]));
                        assert_eq!(remaining, bytes[at + width..]);
                    }
                    None => {
                        assert_eq!(frame, None);
                        assert_eq!(remaining, bytes);
                    }
                }
            }
        }
    }

    #[test]
    fn framing_is_independent_of_network_chunk_boundaries() {
        let stream = b": ping\r\n\r\nevent: delta\r\ndata: first\r\n\r\ndata: second\n\n";
        for split in 0..=stream.len() {
            let mut parser = SseParser::new();
            parser.push(&stream[..split]);
            let mut events = collect(&mut parser);
            parser.push(&stream[split..]);
            events.extend(collect(&mut parser));
            assert_eq!(events.len(), 2, "split at {split}");
            assert_eq!(events[0].event.as_deref(), Some("delta"));
            assert_eq!(events[0].data, "first");
            assert_eq!(events[1].data, "second");
        }
    }

    #[test]
    fn several_events_in_one_chunk() {
        let mut p = SseParser::new();
        p.push(b"data: a\n\ndata: b\n\ndata: [DONE]\n\n");
        p.push(b"event: delta\r\ndata: x\r\n\r\n");
        let events = collect(&mut p);
        assert_eq!(events.len(), 4);
        assert_eq!(events[1].data, "b");
        assert_eq!(events[2].data, "[DONE]");
        assert_eq!(events[3].event.as_deref(), Some("delta"));
        assert_eq!(events[3].data, "x");
    }

    #[test]
    fn value_without_space_is_kept_verbatim() {
        let mut p = SseParser::new();
        p.push(b"data:{\"a\": 1}\n\n");
        assert_eq!(p.next_event().unwrap().data, "{\"a\": 1}");
    }

    #[test]
    fn field_names_are_exact_and_only_one_leading_space_is_removed() {
        let mut p = SseParser::new();
        p.push("datax: dropped\neventx: dropped\nevent: δ\ndata:  🌙:x\ndata\n\n".as_bytes());
        let event = p.next_event().unwrap();
        assert_eq!(event.event.as_deref(), Some("δ"));
        assert_eq!(event.data, " 🌙:x\n");
        assert!(!p.has_pending());
    }

    #[test]
    fn leftover_without_blank_line_yields_nothing() {
        let mut p = SseParser::new();
        p.push(b"data: torn");
        assert_eq!(p.next_event(), None);
        assert_eq!(p.take_remainder(), b"data: torn".to_vec());
    }

    #[test]
    fn unknown_fields_and_ids_are_ignored() {
        let mut p = SseParser::new();
        p.push(b"id: 7\nretry: 100\ndata: z\n\n");
        assert_eq!(p.next_event().unwrap().data, "z");
    }

    #[test]
    fn comments_and_keepalives_are_skipped() {
        let mut p = SseParser::new();
        p.push(b": keepalive\n\n");
        assert_eq!(p.next_event(), None);
        p.push(b"data: real\n\n");
        assert_eq!(p.next_event().unwrap().data, "real");
    }
}
