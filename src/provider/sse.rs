//! Incremental Server-Sent Events parser.
//! Bytes arrive in arbitrary pieces, so the parser buffers until a full event block is present.
//! LF, CRLF, and bare CR line endings may be mixed. Data lines are joined with LF;
//! comment and keepalive blocks are skipped.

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
    eof: bool,
    consumed_block: bool,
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

    /// Resolve a trailing CR on clean EOF without dispatching an unsealed event.
    pub fn finish(&mut self) {
        self.eof = true;
    }

    /// The next complete event, if one has arrived.
    pub fn next_event(&mut self) -> Option<SseEvent> {
        loop {
            let (remaining, block) = framing::take_frame(std::mem::take(&mut self.buf), self.eof);
            self.buf = remaining;
            let block = block?;
            let offset = fields::bom_end(&block, !self.consumed_block);
            self.consumed_block = true;
            if let Some(event) = parse_block(&block[offset..]) {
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
    let lines: Vec<_> = block.split(|byte| matches!(byte, b'\r' | b'\n')).collect();
    let parts = fields::project(&lines);
    if parts.data.is_empty() {
        return None;
    }
    let event = parts
        .event
        .map(|(line, start)| String::from_utf8_lossy(&lines[line][start..]).into_owned());
    let mut data = String::new();
    for (index, (line, start)) in parts.data.into_iter().enumerate() {
        if index != 0 {
            data.push('\n');
        }
        data.push_str(&String::from_utf8_lossy(&lines[line][start..]));
    }
    Some(SseEvent { event, data })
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
    fn framing_matches_a_line_tokenizer_for_all_short_buffers() {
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
                for eof in [false, true] {
                    let mut endings: Vec<(usize, usize)> = Vec::new();
                    let mut cursor = 0;
                    while cursor < bytes.len() {
                        let width = match &bytes[cursor..] {
                            [b'\r', b'\n', ..] => 2,
                            [b'\r'] if !eof => break,
                            [b'\r' | b'\n', ..] => 1,
                            _ => {
                                cursor += 1;
                                continue;
                            }
                        };
                        endings.push((cursor, width));
                        cursor += width;
                    }
                    let expected = endings.windows(2).find_map(|pair| {
                        let [(at, first), (next, second)] = pair else {
                            unreachable!()
                        };
                        (at + first == *next).then_some((*at, first + second))
                    });
                    assert_eq!(
                        framing::first_boundary(&bytes, eof),
                        expected,
                        "{bytes:?} eof={eof}"
                    );
                    let (remaining, frame) = framing::take_frame(bytes.clone(), eof);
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
    }

    #[test]
    fn mixed_endings_and_a_final_bare_cr_work_at_every_split() {
        let stream = "event: delta\rdata: café\r\ndata: 🍋\n\r\ndata: last\r\r".as_bytes();
        for split in 0..=stream.len() {
            let mut parser = SseParser::new();
            parser.push(&stream[..split]);
            let mut events = collect(&mut parser);
            parser.push(&stream[split..]);
            events.extend(collect(&mut parser));
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].event.as_deref(), Some("delta"));
            assert_eq!(events[0].data, "café\n🍋");
            parser.finish();
            let tail = collect(&mut parser);
            assert_eq!(tail.len(), 1);
            assert_eq!(tail[0].data, "last");
        }
    }

    #[test]
    fn a_single_initial_bom_is_ignored_at_every_split() {
        let bytes = "\u{feff}data: first\r\n\r\n\u{feff}data: ignored\n\n\
                     data: \u{feff}inside\n\n"
            .as_bytes();
        for split in 0..=bytes.len() {
            let mut parser = SseParser::new();
            parser.push(&bytes[..split]);
            let mut out = collect(&mut parser);
            parser.push(&bytes[split..]);
            out.extend(collect(&mut parser));
            assert_eq!(
                out.iter()
                    .map(|event| event.data.as_str())
                    .collect::<Vec<_>>(),
                ["first", "\u{feff}inside"],
                "split at {split}"
            );
        }
    }

    #[test]
    fn event_projection_matches_an_independent_line_reader() {
        let options: &[&[u8]] = &[
            b"",
            b": comment",
            b"data",
            b"data:  first",
            b"data: \xff\xef\xbb\xbf",
            b"event: first",
            b"event:",
            b"event: \xcf\x80",
            b"datax: ignored",
        ];
        for a in options {
            for b in options {
                for c in options {
                    let block = [*a, b"\r\n", *b, b"\n", *c].concat();
                    let text = String::from_utf8_lossy(&block);
                    let mut event = None;
                    let mut data = Vec::new();
                    for line in text.lines() {
                        let (name, value) = line.split_once(':').unwrap_or((line, ""));
                        let value = value.strip_prefix(' ').unwrap_or(value);
                        match name {
                            "event" => event = Some(value.into()),
                            "data" => data.push(value),
                            _ => {}
                        }
                    }
                    let expected = (!data.is_empty()).then(|| SseEvent {
                        event,
                        data: data.join("\n"),
                    });
                    assert_eq!(parse_block(&block), expected, "{block:?}");
                }
            }
        }
    }

    #[test]
    fn two_initial_boms_are_not_both_ignored() {
        let mut parser = SseParser::new();
        parser.push(
            "\u{feff}\u{feff}data: ignored\n\n\
                     event: not carried forward\n\n\
                     data:\n\n"
                .as_bytes(),
        );
        assert_eq!(collect(&mut parser), [SseEvent::default()]);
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
    fn clean_eof_does_not_dispatch_after_only_one_line_ending() {
        let mut parser = SseParser::new();
        parser.push(b"data: incomplete\r");
        parser.finish();
        assert_eq!(parser.next_event(), None);
        assert_eq!(parser.take_remainder(), b"data: incomplete\r");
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
