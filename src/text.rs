//! Turn selected text (Markdown, web pages, PDFs, terminal output) into text worth reading aloud.
//! Every pass is linear or bounded per character: a selection can be a whole large page.

/// Longest link target or HTML tag looked for; keeps unclosed ones from rescanning the line.
const MAX_MARKUP: usize = 1 << 20;
/// Unclosed links or tags allowed per line before the rest is left as written.
const MAX_FAILED_SCANS: usize = 16;
/// Inline code is swapped for one private-use character while the line is cleaned.
const FIRST_SLOT: u32 = 0xE000;
const LAST_SLOT: u32 = 0xF8FF;

pub fn clean(input: &str) -> String {
    let plain = strip_controls(input);
    let lines: Vec<&str> = plain.lines().collect();
    let closers = fence_closers(&lines);
    let mut out: Vec<String> = Vec::new();
    // The last pushed line is running prose that the next line may continue.
    let mut open = false;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim();
        let at = i;
        i += 1;
        if fence_run(line).is_some() {
            // A fence with no partner (half a selection) is dropped and its text kept.
            if let Some(end) = closers[at] {
                out.push("Code block.".into());
                i = end + 1;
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
        // shortcut: only a lowercase start continues a line, so "in the / United States" stays
        // split; joining more needs a way to tell a wrapped line from a short list.
        let continues = block == Block::Plain && text.starts_with(char::is_lowercase);
        match out.last_mut() {
            Some(prev) if open && continues => join(prev, &text),
            _ => out.push(text),
        }
        open = block != Block::Heading && !out.last().is_some_and(|l| ends_line(l));
    }
    out.join("\n")
}

/// The ``` or ~~~ run that opens a fence line; None for inline ```code``` in a sentence.
fn fence_run(line: &str) -> Option<&str> {
    let mark = line.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let run = &line[..line.len() - line.trim_start_matches(mark).len()];
    let inline = mark == '`' && line[run.len()..].contains('`');
    (run.len() >= 3 && !inline).then_some(run)
}

/// For each line that opens a code block, the line that closes it: the next fence of the same
/// character that is at least as long, if it is bare. One with a language name there means the
/// first fence was stray.
fn fence_closers(lines: &[&str]) -> Vec<Option<usize>> {
    let mut closers = vec![None; lines.len()];
    // Walking backwards, `next` holds the following fences of each character, nearest last,
    // with shorter ones removed as they can never close a longer opener.
    let mut next = std::collections::HashMap::<u8, Vec<(usize, usize, bool)>>::new();
    for (i, line) in lines.iter().enumerate().rev() {
        let line = line.trim();
        if let Some(run) = fence_run(line) {
            let stack = next.entry(run.as_bytes()[0]).or_default();
            while stack.last().is_some_and(|(_, len, _)| *len < run.len()) {
                stack.pop();
            }
            closers[i] = stack.last().filter(|(_, _, bare)| *bare).map(|(j, ..)| *j);
            stack.push((i, run.len(), line == run));
        }
    }
    closers
}

/// Join a hard-wrapped line, undoing a hyphenated word break ("infor-" + "mation").
fn join(prev: &mut String, next: &str) {
    // shortcut: a real hyphen at a line end ("well-/known") is lost too; telling them apart
    // needs a dictionary.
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

/// Whether text ends a sentence, also when a quote or bracket closes after the punctuation.
pub fn ends_sentence(text: &str) -> bool {
    text.trim_end_matches(['"', '”', '’', '\'', ')'])
        .ends_with(['.', '!', '?', '。', '！', '？'])
}

fn ends_line(line: &str) -> bool {
    ends_sentence(line) || line.ends_with([':', ';'])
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
        return (line, Block::Plain);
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
    // Code is kept as written ("a*b" is a name there), but links and emphasis can wrap it.
    let parts: Vec<&str> = line.split('`').collect();
    let mut masked = String::new();
    let mut code = Vec::new();
    for (i, part) in parts.iter().enumerate() {
        let slot = FIRST_SLOT + code.len() as u32;
        match char::from_u32(slot) {
            Some(c) if i % 2 == 1 && i + 1 < parts.len() && slot <= LAST_SLOT => {
                masked.push(c);
                code.push(urls(part));
            }
            _ => masked.push_str(part),
        }
    }
    let mut out = emphasis(&urls(&tags(&links(&masked))));
    out = entities(&out);
    if !code.is_empty() {
        out = out.chars().fold(String::new(), |mut s, c| {
            match (c as u32)
                .checked_sub(FIRST_SLOT)
                .and_then(|i| code.get(i as usize))
            {
                Some(text) => s.push_str(text),
                None => s.push(c),
            }
            s
        });
    }
    let words: Vec<String> = out
        .split_whitespace()
        .map(|w| w.chars().filter(|&c| !is_emoji(c)).collect::<String>())
        .filter(|w| !w.is_empty())
        .collect();
    words.join(" ")
}

/// Byte offset of the first `close` that is not paired with an `open`, within `MAX_MARKUP`.
fn closing(s: &str, open: char, close: char) -> Option<usize> {
    let mut depth = 0;
    for (i, c) in s.char_indices().take_while(|(i, _)| *i < MAX_MARKUP) {
        if c == close && depth == 0 {
            return Some(i);
        } else if c == close {
            depth -= 1;
        } else if c == open {
            depth += 1;
        }
    }
    None
}

/// `[label](target)` and `![alt](target)` become the label.
fn links(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    // Without a ")" left, no link can close: stop before the scans add up.
    let last = s.rfind(')').unwrap_or(0);
    let mut failures = 0;
    while let Some(mid) = rest.find("](") {
        if s.len() - rest.len() > last || failures > MAX_FAILED_SCANS {
            break;
        }
        let (head, tail) = (&rest[..mid], &rest[mid + 2..]);
        let (Some(open), Some(close)) = (head.rfind('['), closing(tail, '(', ')')) else {
            failures += 1;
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

/// Read a web address as its host name only, without any user name, token or path. Other
/// schemes ("postgres://") keep their text but lose the user name and password.
fn urls(s: &str) -> String {
    let mut out = String::new();
    let mut done = 0;
    for (colon, _) in s.match_indices("://") {
        let scheme = s[..colon]
            .rfind(|c: char| !(c.is_ascii_alphanumeric() || "+.-".contains(c)))
            .map_or(0, |i| i + s[i..].chars().next().map_or(1, char::len_utf8));
        if scheme == colon || scheme < done {
            continue;
        }
        let address = &s[colon + 3..];
        let end = address_len(address);
        let address = address[..end].trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']']);
        let authority = address.split(['/', '?', '#']).next().unwrap_or("");
        let host = authority.rsplit('@').next().unwrap_or("");
        let web = ["http", "https"]
            .iter()
            .any(|w| s[scheme..colon].eq_ignore_ascii_case(w));
        if web {
            out.push_str(&s[done..scheme]);
            out.push_str(host.strip_prefix("www.").unwrap_or(host));
            done = colon + 3 + address.len();
        } else {
            out.push_str(&s[done..colon + 3]);
            done = colon + 3 + authority.len() - host.len();
        }
    }
    out.push_str(&s[done..]);
    out
}

/// Bytes of `s` that belong to the address. An em dash, CJK punctuation, or CJK text right
/// after a Latin letter is prose; a path such as "/wiki/東京" or "Rock–paper" keeps its own.
fn address_len(s: &str) -> usize {
    let mut previous = '/';
    for (i, c) in s.char_indices() {
        let punctuation = c == '—' || matches!(c as u32, 0x3000..=0x303F | 0xFF00..=0xFF65);
        let cjk_text = u32::from(c) >= 0x2E80 && previous.is_ascii_alphanumeric();
        if c.is_whitespace() || "<>\"".contains(c) || punctuation || cjk_text {
            return i;
        }
        previous = c;
    }
    s.len()
}

/// Drop known HTML tags only, so "2 < 3", "a<b && c>d" and `Vec<String>` stay.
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
    let last = s.rfind('>').unwrap_or(0);
    let mut failures = 0;
    while let Some(start) = rest.find('<') {
        if s.len() - rest.len() > last || failures > MAX_FAILED_SCANS {
            break;
        }
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        let inside = closing(&tail[1..], '\0', '>').map(|end| (&tail[1..end + 1], end + 2));
        failures += usize::from(inside.is_none());
        match inside {
            // "<https://…>": drop both brackets and leave the address for `urls`.
            Some((address, after)) if address.starts_with("http") => {
                out.push_str(address);
                rest = &tail[after..];
            }
            Some((tag, after)) if is_tag(tag, NAMES) => {
                rest = &tail[after..];
                // A removed tag must not leave a space before punctuation.
                let punctuation = rest.strip_prefix(['.', ',']);
                if punctuation.is_some_and(|r| r.is_empty() || r.starts_with([' ', '<'])) {
                    out.truncate(out.trim_end().len());
                } else {
                    out.push(' ');
                }
            }
            _ => {
                out.push('<');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// `inside` is what stands between `<` and `>`: a known name, then nothing or attributes.
fn is_tag(inside: &str, names: &[&str]) -> bool {
    let inside = inside.strip_prefix('/').unwrap_or(inside);
    let len = inside
        .find(|c: char| !c.is_ascii_alphanumeric())
        .unwrap_or(inside.len());
    let (name, attrs) = inside.split_at(len);
    let attrs = attrs.trim().trim_end_matches('/');
    // The first word is `name=…` or a known boolean, not just any "=" in "x<b and y==2".
    let first = attrs.split_whitespace().next().unwrap_or("");
    let name_end = first
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .unwrap_or(first.len());
    let attributes = (name_end > 0
        && first[name_end..].starts_with('=')
        && !first[name_end..].starts_with("=="))
        || matches!(first, "hidden" | "open" | "disabled");
    names.contains(&name.to_ascii_lowercase().as_str()) && (attrs.is_empty() || attributes)
}

fn entities(s: &str) -> String {
    s.replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

/// Remove paired `**`, `__`, `~~` and `*`. A pair opens after a non-word and closes before
/// one, so "5 * 3", "2**10" and "**kwargs" stay.
fn emphasis(s: &str) -> String {
    let mut chars: Vec<char> = s.chars().collect();
    for mark in ["***", "**", "__", "~~", "*"] {
        chars = unpair(&chars, &mark.chars().collect::<Vec<_>>());
    }
    chars.into_iter().collect()
}

fn unpair(chars: &[char], mark: &[char]) -> Vec<char> {
    let n = mark.len();
    // ASCII only: Chinese and Japanese put bold inside a run of letters.
    let word = |i: usize| chars.get(i).is_some_and(char::is_ascii_alphanumeric);
    let solid = |i: usize| chars.get(i).is_some_and(|c| !c.is_whitespace());
    let mut drop = vec![false; chars.len()];
    let mut opened = None;
    let mut i = 0;
    while i + n <= chars.len() {
        // A mark inside a longer run ("2**10" for "*") is not this mark.
        let longer = i.checked_sub(1).is_some_and(|p| chars[p] == mark[0])
            || chars.get(i + n) == Some(&mark[0]);
        if chars[i..i + n] != *mark || longer {
            i += 1;
            continue;
        }
        let before = i.checked_sub(1);
        match opened {
            // "**Note:**see" and "**API**s" close too; "2**10" and "a*b" do not.
            Some(start)
                if before.is_some_and(solid)
                    && (!word(i + n) || before.is_some_and(|p| !word(p)) || n > 1) =>
            {
                drop[start..start + n].fill(true);
                drop[i..i + n].fill(true);
                opened = None;
            }
            _ if !before.is_some_and(word) && solid(i + n) => opened = Some(i),
            _ => {}
        }
        i += n;
    }
    chars
        .iter()
        .zip(drop)
        .filter(|(_, dropped)| !dropped)
        .map(|(c, _)| *c)
        .collect()
}

fn is_emoji(c: char) -> bool {
    matches!(c as u32,
        0x1F000..=0x1FAFF | 0x2600..=0x27BF | 0x2B00..=0x2BFF | 0xFE00..=0xFE0F | 0x200D | 0x20E3)
}

/// Remove terminal escape sequences and control characters; page and line breaks stay breaks.
fn strip_controls(s: &str) -> String {
    let s = s.replace("\r\n", "\n");
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                // Colours and cursor moves end at a letter or symbol.
                Some('[') => {
                    chars.by_ref().find(|c| ('@'..='~').contains(c));
                }
                // Window titles and links end at BEL or ESC \.
                Some(']') => {
                    let end = chars
                        .by_ref()
                        .find(|c| matches!(c, '\u{7}' | '\u{1b}' | '\n'));
                    match end {
                        Some('\u{1b}') => {
                            chars.next();
                        }
                        // An unfinished code must not eat the lines after it.
                        Some('\n') => out.push('\n'),
                        _ => {}
                    }
                }
                Some('(' | ')') => {
                    chars.next();
                }
                _ => {}
            },
            '\n' | '\r' | '\u{b}' | '\u{c}' => out.push('\n'),
            '\t' => out.push(c),
            c if c.is_control() || (FIRST_SLOT..=LAST_SLOT).contains(&u32::from(c)) => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{clean, ends_sentence};

    #[test]
    fn keeps_text_that_only_looks_like_markup() {
        for text in [
            "5 * 3 * 2 is 30.",
            "2 < 3 and 4 > 1.",
            "if a<b && c>d then stop.",
            "if x<b and y==2 or z>0 then stop",
            "2**10 is 1024 and 3**2 is 9.",
            "Pass **args and **kwargs here.",
            "I like C# and F#.",
            "-5 degrees today.",
            "Rename snake_case_name now.",
            "Use Vec<String> here.",
            "Edit the .env file, then run ./build.sh on .NET now.",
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
        assert_eq!(clean("__very__ ~~old~~ new"), "very old new");
        assert_eq!(clean("***all*** of it"), "all of it");
        assert_eq!(
            clean("> - [x] Read [the guide](https://a.io/x_(y))"),
            "Read the guide"
        );
        assert_eq!(clean("Look ![the chart](a.png)."), "Look the chart.");
        assert_eq!(clean("See [`clean`](src/text.rs) now."), "See clean now.");
        assert_eq!(clean("**very `important`**"), "very important");
        assert_eq!(clean("<p>The <b>bold</b>.</p>"), "The bold.");
        assert_eq!(clean("<a href=\"x\">here</a> now"), "here now");
        assert_eq!(clean("Fish &amp; chips \u{1f35f}"), "Fish & chips");
        assert_eq!(clean("| a | b |\n|---|---|\n| 1 | 2 |"), "a, b.\n1, 2.");
    }

    #[test]
    fn bold_inside_words_and_long_markup() {
        assert_eq!(clean("这是**重要**的内容。"), "这是重要的内容。");
        assert_eq!(clean("これは*重要*です"), "これは重要です");
        assert_eq!(clean("**Note:**see the **API**s"), "Note:see the APIs");
        assert_eq!(clean("Edit <code>.env</code> now."), "Edit .env now.");
        let data = "A".repeat(5000);
        assert_eq!(
            clean(&format!("![chart](data:x,{data}) done")),
            "chart done"
        );
        assert_eq!(clean(&format!("<img src=\"{data}\"> done")), "done");
        assert_eq!(clean("<div hidden>ok</div>"), "ok");
        assert_eq!(clean("x\u{1b}]52;c;abc\nKeep this"), "x\nKeep this");
        assert_eq!(clean("```\nx=1\n````\nafter"), "Code block.\nafter");
    }

    #[test]
    fn reads_only_the_host_of_an_address() {
        for (text, spoken) in [
            (
                "Go to <https://www.example.com/a?b=1>.",
                "Go to example.com.",
            ),
            ("See http://a.io/x, http://b.io/y.", "See a.io, b.io."),
            (
                "clone https://oauth2:ghp_X@github.com/a.git",
                "clone github.com",
            ),
            ("HTTPS://x.io/p?token=abc", "x.io"),
            ("run `curl https://x.io/?t=S` now", "run curl x.io now"),
            (
                "详情见 https://a.com/x，然后重启。",
                "详情见 a.com，然后重启。",
            ),
            ("see https://a.com/x—then go", "see a.com—then go"),
            ("https://a.com/café/menu", "a.com"),
            (
                "https://ja.wikipedia.org/wiki/東京 now",
                "ja.wikipedia.org now",
            ),
            (
                "https://en.wikipedia.org/wiki/Rock–paper",
                "en.wikipedia.org",
            ),
            ("https://a.com?token=ab€SECRET", "a.com"),
            ("https://user:pa€ss@host.com/x", "host.com"),
            (
                "postgres://admin:s3cret@db:5432/app",
                "postgres://db:5432/app",
            ),
        ] {
            assert_eq!(clean(text), spoken);
        }
    }

    #[test]
    fn code_fences_need_both_ends() {
        assert_eq!(clean("A.\n```\nx = 1\n```\nB."), "A.\nCode block.\nB.");
        assert_eq!(clean("A.\n~~~sh\nrm x\n~~~\nB."), "A.\nCode block.\nB.");
        assert_eq!(clean("````\n```py\n````\nB."), "Code block.\nB.");
        assert_eq!(clean("```\nstill read this"), "still read this");
        // A sentence that starts with inline code is not a fence.
        assert_eq!(
            clean("```ls``` lists files.\nKeep me.\n```\ncode\n```"),
            "ls lists files.\nKeep me.\nCode block."
        );
        // A selection that starts inside a block: its closing fence must not eat the prose.
        assert_eq!(
            clean("x = 1\n```\nImportant prose.\n```py\ny = 2\n```\nEnd."),
            "x = 1\nImportant prose.\nCode block.\nEnd."
        );
    }

    #[test]
    fn joins_wrapped_prose_but_not_lists_or_headings() {
        assert_eq!(clean("an infor-\nmation desk"), "an information desk");
        assert_eq!(clean("range 5-\nten"), "range 5- ten");
        assert_eq!(clean("one long\r\nline."), "one long line.");
        assert_eq!(clean("# Title\nbody"), "Title\nbody");
        assert_eq!(clean("- first\n- second"), "first\nsecond");
        assert_eq!(
            clean("He said \"Stop.\"\nand left"),
            "He said \"Stop.\"\nand left"
        );
        assert_eq!(clean("Done.\nnext"), "Done.\nnext");
        assert_eq!(clean("para\n\nother"), "para\nother");
        assert_eq!(clean("a row\n| a |\nb"), "a row\na.\nb");
    }

    #[test]
    fn removes_terminal_codes_and_keeps_breaks() {
        assert_eq!(clean("\u{1b}[1;31mfailed\u{1b}[0m"), "failed");
        assert_eq!(
            clean("\u{1b}]8;;http://a.com\u{7}link\u{1b}]8;;\u{1b}\\ \u{1b}(Bok\u{0}"),
            "link ok"
        );
        assert_eq!(clean("Old\rMac\u{c}Page"), "Old\nMac\nPage");
    }

    #[test]
    fn sentence_ends_allow_closing_marks() {
        assert!(ends_sentence("(Done.)"));
        assert!(!ends_sentence("Title"));
    }

    #[test]
    fn large_hostile_input_stays_fast() {
        let start = std::time::Instant::now();
        for unit in ["[a](", "*a* ", "http://a ", "<a ", "```x\n", "a` "] {
            clean(&unit.repeat(400_000 / unit.len()));
        }
        // The quadratic version took over a minute in release mode.
        assert!(start.elapsed().as_secs() < 30);
    }

    #[test]
    fn empty_and_markup_only_input_gives_nothing() {
        assert_eq!(clean(""), "");
        assert_eq!(clean("---\n\n🎉\n|---|\n"), "");
    }
}
