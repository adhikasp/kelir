//! The `[image: attachments/…]` pointers a saved prompt carries in place of a pasted image.

/// Keep the question in the title even when a pasted image fills the first line.
pub fn prompt_subject(text: &str) -> String {
    let subject = replace_pointers(text, |_| " ".into());
    if subject.trim().is_empty() && !text.trim().is_empty() {
        "Image".into()
    } else {
        subject
    }
}

/// `text` with every image pointer replaced by `label(its number)`; ordinary bracketed prose stays.
pub fn replace_pointers(text: &str, label: impl Fn(u32) -> String) -> String {
    const PREFIX: &str = "[image: attachments/";
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once(PREFIX) {
        out.push_str(before);
        let end = after.find(['[', ']', '\n']).unwrap_or(after.len());
        let (body, suffix) = after.split_at(end);
        if let Some(tail) = suffix.strip_prefix(']')
            && let Some((number, file)) = body.split_once('-')
            && let Ok(seq) = number.parse::<u32>()
            && !file.is_empty()
        {
            out.push_str(&label(seq));
            rest = tail;
        } else {
            out.push_str(PREFIX);
            out.push_str(body);
            rest = suffix;
        }
    }
    out.push_str(rest);
    out
}
