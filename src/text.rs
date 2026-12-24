//! Turn selected text (Markdown, web pages, PDFs, terminal output) into text worth reading aloud.

pub fn clean(input: &str) -> String {
    let plain = strip_ansi(input);
    let lines: Vec<&str> = plain.lines().collect();
    let mut out: Vec<String> = Vec::new();
    // The last pushed line is running prose that the next line may continue.
    let mut open = false;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim();
        i += 1;
        if let Some(fence) = ["```", "~~~"].into_iter().find(|f| line.starts_with(f)) {
            // Without a closing fence (half a selection), keep the text that follows.
            if let Some(end) = lines[i..].iter().position(|l| l.trim().starts_with(fence)) {
                out.push("Code block.".into());
                i += end + 1;
            }
            open = false;
            continue;
        }
        if line.is_empty() || is_rule(line) {
            open = false;
            continue;
        }
        if let Some(row) = table_row(line) {
            out.extend(row.map(|r| inline(&r)));
            open = false;
            continue;
        }
        let (body, block) = strip_block(line);
        let text = inline(body);
        if text.is_empty() {
            continue;
        }
        let continues = block == Block::Plain && text.starts_with(char::is_lowercase);
        match out.last_mut() {
            Some(prev) if open && continues => join(prev, &text),
            _ => out.push(text),
        }
        open = block != Block::Heading && !out.last().is_some_and(|l| ends_sentence(l));
    }
    out.join("\n")
}

/// Join a hard-wrapped line, undoing a hyphenated word break ("infor-" + "mation").
fn join(prev: &mut String, next: &str) {
    let hyphenated = prev
        .strip_suffix('-')
        .is_some_and(|p| p.ends_with(char::is_alphabetic));
    if hyphenated {
        prev.pop();
    } else {
        prev.push(' ');
    }
    prev.push_str(next);
}

fn ends_sentence(line: &str) -> bool {
    line.ends_with(['.', '!', '?', ':', ';', '。', '！', '？'])
}

#[derive(PartialEq)]
enum Block {
    Plain,
    Item,
    Heading,
}

/// Remove the quote, heading, bullet and task-box markers at the start of a line.
fn strip_block(mut line: &str) -> (&str, Block) {
    while let Some(rest) = line.strip_prefix('>') {
        line = rest.trim_start();
    }
    let hashes = line.len() - line.trim_start_matches('#').len();
    if (1..=6).contains(&hashes) && line[hashes..].starts_with(' ') {
        return (line[hashes..].trim_start(), Block::Heading);
    }
    let Some(rest) = ["- ", "* ", "+ ", "• "]
        .iter()
        .find_map(|m| line.strip_prefix(m))
    else {
        let number = line.len() - line.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        let item = number > 0 && line[number..].starts_with(['.', ')']);
        return (line, if item { Block::Item } else { Block::Plain });
    };
    let rest = rest.trim_start();
    let rest = ["[ ] ", "[x] ", "[X] "]
        .iter()
        .find_map(|b| rest.strip_prefix(b))
        .unwrap_or(rest);
    (rest, Block::Item)
}

/// `---`, `***`, `===` and similar separator lines.
fn is_rule(line: &str) -> bool {
    let mut marks = line.chars().filter(|c| !c.is_whitespace());
    let Some(first) = marks.next() else {
        return false;
    };
    "-*_=".contains(first) && marks.clone().count() >= 2 && marks.all(|c| c == first)
}

/// A `| a | b |` row as "a, b."; the `|---|---|` row under a header gives no text.
fn table_row(line: &str) -> Option<Option<String>> {
    let inner = line.strip_prefix('|')?.strip_suffix('|')?;
    if inner.chars().all(|c| "|-: ".contains(c)) {
        return Some(None);
    }
    let cells: Vec<&str> = inner
        .split('|')
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .collect();
    Some(Some(format!("{}.", cells.join(", "))))
}

/// Links, URLs, inline code, HTML tags, entities, emphasis and emoji.
fn inline(line: &str) -> String {
    let mut out = String::new();
    // Text inside backticks is kept as written: "__init__" and "a*b" are names there.
    for (i, part) in line.split('`').enumerate() {
        if i % 2 == 1 {
            out.push_str(part);
        } else {
            out.push_str(&emphasis(&urls(&tags(&links(part)))));
        }
    }
    let out = entities(&out);
    let words: Vec<String> = out
        .split_whitespace()
        .map(|w| w.chars().filter(|&c| !is_emoji(c)).collect::<String>())
        .filter(|w| !w.is_empty())
        .collect();
    words.join(" ")
}

/// `[label](target)` and `![alt](target)` become the label.
fn links(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(mid) = rest.find("](") {
        let (head, tail) = (&rest[..mid], &rest[mid + 2..]);
        let (Some(open), Some(close)) = (head.rfind('['), closing_paren(tail)) else {
            out.push_str(&rest[..mid + 2]);
            rest = tail;
            continue;
        };
        let before = &head[..open];
        out.push_str(before.strip_suffix('!').unwrap_or(before));
        out.push_str(&head[open + 1..]);
        rest = &tail[close + 1..];
    }
    out.push_str(rest);
    out
}

fn closing_paren(s: &str) -> Option<usize> {
    let mut depth = 0;
    for (i, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' if depth == 0 => return Some(i),
            ')' => depth -= 1,
            _ => {}
        }
    }
    None
}

/// Read a web address as its host name only.
fn urls(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = ["https://", "http://"]
        .iter()
        .filter_map(|p| rest.find(p))
        .min()
    {
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        let end = tail
            .find(|c: char| c.is_whitespace() || "<>\"".contains(c))
            .unwrap_or(tail.len());
        let url = tail[..end].trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']']);
        let address = url.split_once("://").map_or("", |(_, a)| a);
        let host = address.split(['/', '?', '#']).next().unwrap_or("");
        out.push_str(host.strip_prefix("www.").unwrap_or(host));
        rest = &tail[url.len()..];
    }
    out.push_str(rest);
    out
}

/// Drop known HTML tags only, so "2 < 3" and `Vec<String>` stay.
fn tags(s: &str) -> String {
    const NAMES: &[&str] = &[
        "a",
        "b",
        "blockquote",
        "br",
        "code",
        "div",
        "em",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "hr",
        "i",
        "img",
        "li",
        "ol",
        "p",
        "pre",
        "span",
        "strong",
        "sub",
        "sup",
        "table",
        "tbody",
        "td",
        "th",
        "thead",
        "tr",
        "u",
        "ul",
    ];
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find('<') {
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        let name: String = tail[1..]
            .trim_start_matches('/')
            .chars()
            .take_while(char::is_ascii_alphanumeric)
            .collect();
        let after = tail[1..].trim_start_matches('/')[name.len()..]
            .chars()
            .next();
        let known = NAMES.contains(&name.to_ascii_lowercase().as_str())
            && after.is_some_and(|c| c == '>' || c == '/' || c == ' ');
        match tail.find('>') {
            Some(end) if known => {
                out.push(' ');
                rest = &tail[end + 1..];
            }
            // "<https://…>": drop both brackets and leave the address for `urls`.
            Some(end) if tail.starts_with("<http") => {
                out.push_str(&tail[1..end]);
                rest = &tail[end + 1..];
            }
            _ => {
                out.push('<');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    // A removed tag must not leave a space before punctuation.
    out.replace(" .", ".").replace(" ,", ",")
}

fn entities(s: &str) -> String {
    s.replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

/// Remove `**`, `__`, `~~` and paired `*` markers; a lone `*` (as in "5 * 3") stays.
fn emphasis(s: &str) -> String {
    let mut s = s.to_string();
    for mark in ["**", "__", "~~"] {
        if s.matches(mark).count() >= 2 {
            s = s.replace(mark, "");
        }
    }
    let chars: Vec<char> = s.chars().collect();
    let word = |i: Option<usize>| {
        i.and_then(|i| chars.get(i))
            .is_some_and(|c| c.is_alphanumeric())
    };
    let solid = |i: Option<usize>| {
        i.and_then(|i| chars.get(i))
            .is_some_and(|c| !c.is_whitespace())
    };
    let mut drop = Vec::new();
    let mut opened = None;
    for (i, _) in chars.iter().enumerate().filter(|(_, c)| **c == '*') {
        let (before, after) = (i.checked_sub(1), Some(i + 1));
        match opened {
            Some(start) if solid(before) && !word(after) => {
                drop.extend([start, i]);
                opened = None;
            }
            _ if !word(before) && solid(after) => opened = Some(i),
            _ => {}
        }
    }
    chars
        .iter()
        .enumerate()
        .filter(|(i, _)| !drop.contains(i))
        .map(|(_, c)| *c)
        .collect()
}

fn is_emoji(c: char) -> bool {
    matches!(c as u32,
        0x1F000..=0x1FAFF | 0x2600..=0x27BF | 0x2B00..=0x2BFF | 0xFE00..=0xFE0F | 0x200D | 0x20E3)
}

/// Remove terminal colour and cursor codes, and other control characters.
fn strip_ansi(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.next() == Some('[') {
                chars.by_ref().find(|c| ('@'..='~').contains(c));
            }
        } else if !c.is_control() || c == '\n' || c == '\t' {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::clean;

    #[test]
    fn keeps_text_that_only_looks_like_markup() {
        for text in [
            "5 * 3 * 2 is 30.",
            "2 < 3 and 4 > 1.",
            "I like C# and F#.",
            "-5 degrees today.",
            "Rename snake_case_name now.",
            "Use Vec<String> here.",
            "See [1] and (2).",
            "#hashtag stays.",
        ] {
            assert_eq!(clean(text), text);
        }
        assert_eq!(
            clean("Call `__init__` and `a*b`."),
            "Call __init__ and a*b."
        );
    }

    #[test]
    fn removes_markdown_and_web_noise() {
        assert_eq!(clean("## A **bold** *move*"), "A bold move");
        assert_eq!(
            clean("> - [x] Read [the guide](https://a.io/x_(y))"),
            "Read the guide"
        );
        assert_eq!(
            clean("Go to <https://www.example.com/a?b=1>."),
            "Go to example.com."
        );
        assert_eq!(clean("Fish &amp; chips \u{1f35f}"), "Fish & chips");
        assert_eq!(clean("\u{1b}[1;31mfailed\u{1b}[0m"), "failed");
        assert_eq!(clean("| a | b |\n|---|---|\n| 1 | 2 |"), "a, b.\n1, 2.");
    }

    #[test]
    fn code_fences_need_both_ends() {
        assert_eq!(clean("A.\n```\nx = 1\n```\nB."), "A.\nCode block.\nB.");
        assert_eq!(clean("```\nstill read this"), "still read this");
    }

    #[test]
    fn joins_wrapped_prose_but_not_lists_or_headings() {
        assert_eq!(clean("an infor-\nmation desk"), "an information desk");
        assert_eq!(clean("one long\nline."), "one long line.");
        assert_eq!(clean("# Title\nbody"), "Title\nbody");
        assert_eq!(clean("- first\n- second"), "first\nsecond");
        assert_eq!(clean("Done.\nnext"), "Done.\nnext");
        assert_eq!(clean("para\n\nother"), "para\nother");
    }

    #[test]
    fn empty_and_markup_only_input_gives_nothing() {
        assert_eq!(clean(""), "");
        assert_eq!(clean("---\n\n🎉\n|---|\n"), "");
    }
}
