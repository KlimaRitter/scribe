//! Pure text logic behind the Insert menu and the `/` commands: where a new
//! block goes, how a selection is wrapped, how a footnote is numbered. No GTK,
//! so it runs under `cargo test` without a display.

use crate::blocks::{self, TextEdit};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Insert {
    Table,
    Code,
    Quote,
    Bullets,
    Numbered,
    Tasks,
    Rule,
    Link,
    Image,
    Footnote,
    Emoji,
}

impl Insert {
    pub const ALL: [Insert; 11] = [
        Insert::Table,
        Insert::Code,
        Insert::Quote,
        Insert::Bullets,
        Insert::Numbered,
        Insert::Tasks,
        Insert::Rule,
        Insert::Link,
        Insert::Image,
        Insert::Footnote,
        Insert::Emoji,
    ];

    /// Stable id used for action parameters and `/` matching.
    pub fn id(self) -> &'static str {
        match self {
            Insert::Table => "table",
            Insert::Code => "code",
            Insert::Quote => "quote",
            Insert::Bullets => "bullets",
            Insert::Numbered => "numbered",
            Insert::Tasks => "tasks",
            Insert::Rule => "rule",
            Insert::Link => "link",
            Insert::Image => "image",
            Insert::Footnote => "footnote",
            Insert::Emoji => "emoji",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.id() == id)
    }

    /// Words a user may type after `/` to reach this entry (English first).
    pub fn keywords(self) -> &'static [&'static str] {
        match self {
            Insert::Table => &["table", "tabelle", "grid"],
            Insert::Code => &["code", "codeblock", "fence"],
            Insert::Quote => &["quote", "zitat", "blockquote"],
            Insert::Bullets => &["bullets", "list", "liste", "ul"],
            Insert::Numbered => &["numbered", "nummeriert", "ol", "1."],
            Insert::Tasks => &["tasks", "todo", "aufgaben", "checklist"],
            Insert::Rule => &["rule", "divider", "linie", "hr", "---"],
            Insert::Link => &["link", "url"],
            Insert::Image => &["image", "bild", "img", "picture"],
            Insert::Footnote => &["footnote", "fussnote", "fußnote", "note"],
            Insert::Emoji => &["emoji", "smiley", "symbol"],
        }
    }

    /// Does `query` (what follows the `/`) select this entry?
    pub fn matches(self, query: &str) -> bool {
        let q = query.trim().to_lowercase();
        q.is_empty() || self.keywords().iter().any(|k| k.starts_with(&q))
    }
}

/// Entries that match a `/` query, in menu order.
pub fn matching(query: &str) -> Vec<Insert> {
    Insert::ALL
        .into_iter()
        .filter(|k| k.matches(query))
        .collect()
}

/// Byte range of the line containing `pos` (without its line break).
fn line_bounds(text: &str, pos: usize) -> (usize, usize) {
    let pos = pos.min(text.len());
    let start = text[..pos].rfind('\n').map_or(0, |i| i + 1);
    let end = text[pos..].find('\n').map_or(text.len(), |i| pos + i);
    (start, end)
}

/// If `pos` sits on a line that is only `/query`, returns the line range and
/// the query. This is what opens the slash menu.
pub fn slash_query(text: &str, pos: usize) -> Option<(usize, usize, String)> {
    let (start, end) = line_bounds(text, pos);
    let line = &text[start..end];
    let rest = line.trim_start().strip_prefix('/')?;
    if rest.contains(char::is_whitespace) || pos > end || pos < start {
        return None;
    }
    Some((start, end, rest.to_string()))
}

/// Put a block of Markdown on its own paragraph(s) near `pos`.
///
/// * on a blank line it takes the line over;
/// * otherwise it goes after the block under the cursor.
///
/// `caret` is a byte offset inside `md`, where the cursor should land.
pub fn place_block(text: &str, pos: usize, md: &str, caret: usize) -> TextEdit {
    let (ls, le) = line_bounds(text, pos);
    let blank = text[ls..le].trim().is_empty();
    let (start, end) = if blank {
        (ls, le)
    } else {
        let at = blocks::block_at(text, pos).map_or(le, |b| b.end);
        (at, at)
    };

    let before = &text[..start];
    let pre = if before.is_empty() || before.ends_with("\n\n") {
        ""
    } else if before.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    let after = &text[end..];
    let post = if after.trim().is_empty() {
        // End of the document: keep the final line break it already has.
        if after.starts_with('\n') {
            ""
        } else {
            "\n"
        }
    } else if after.starts_with("\n\n") {
        ""
    } else if after.starts_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    let replacement = format!("{pre}{md}{post}");
    let at = pre.len() + caret;
    TextEdit {
        start,
        end,
        replacement,
        select: (at, at),
    }
}

fn list_prefix(kind: Insert, n: usize) -> String {
    match kind {
        Insert::Quote => "> ".into(),
        Insert::Bullets => "- ".into(),
        Insert::Numbered => format!("{}. ", n + 1),
        Insert::Tasks => "- [ ] ".into(),
        _ => String::new(),
    }
}

/// Wrap or prefix the lines touched by the selection `a..b`.
fn wrap_lines(text: &str, a: usize, b: usize, kind: Insert) -> TextEdit {
    let (start, _) = line_bounds(text, a);
    let (_, end) = line_bounds(text, if b > a { b - 1 } else { b });
    let body = &text[start..end];
    let replacement = if kind == Insert::Code {
        format!("```\n{body}\n```")
    } else {
        body.lines()
            .enumerate()
            .map(|(n, l)| format!("{}{l}", list_prefix(kind, n)))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let at = replacement.len();
    TextEdit {
        start,
        end,
        replacement,
        select: (at, at),
    }
}

/// The edit for every kind except `Table` (which needs the dialog first, see
/// [`place_block`]) and `Footnote` (see [`footnote`]). `a..b` is the selection
/// (`a == b` for a plain cursor). For a `/command` the caller first deletes the
/// slash text, which leaves a blank line for the block to take over.
pub fn edit(text: &str, a: usize, b: usize, kind: Insert) -> TextEdit {
    match kind {
        Insert::Code | Insert::Quote | Insert::Bullets | Insert::Numbered | Insert::Tasks
            if b > a =>
        {
            wrap_lines(text, a, b, kind)
        }
        Insert::Code => place_block(text, a, "```\n\n```", 4),
        Insert::Quote | Insert::Bullets | Insert::Numbered | Insert::Tasks => {
            let md = list_prefix(kind, 0);
            let n = md.len();
            place_block(text, a, &md, n)
        }
        Insert::Rule => place_block(text, a, "---\n", 5),
        Insert::Link => blocks::make_link(text, a, b, false),
        Insert::Image => blocks::make_link(text, a, b, true),
        // These two are not plain text edits; `insert_ui::run` handles them.
        Insert::Table | Insert::Footnote | Insert::Emoji => place_block(text, a, "", 0),
    }
}

/// A footnote reference at the cursor plus an empty definition at the end of
/// the document. The caret lands in the definition, ready to type.
pub fn footnote(text: &str, at: usize) -> TextEdit {
    let next = text
        .lines()
        .filter_map(|l| l.strip_prefix("[^"))
        .filter_map(|l| l.split_once("]:"))
        .filter_map(|(n, _)| n.parse::<u32>().ok())
        .max()
        .unwrap_or(0)
        + 1;
    let label = format!("[^{next}]");
    let tail = &text[at..];
    let sep = if text.ends_with("\n\n") {
        ""
    } else if text.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    let replacement = format!("{label}{tail}{sep}{label}: ");
    let caret = replacement.len();
    TextEdit {
        start: at,
        end: text.len(),
        replacement,
        select: (caret, caret),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blocks::apply;

    #[test]
    fn slash_query_needs_a_lone_slash_word() {
        assert_eq!(slash_query("/tab", 4), Some((0, 4, "tab".into())));
        assert_eq!(slash_query("a\n/", 3), Some((2, 3, String::new())));
        assert_eq!(slash_query("text /tab", 9), None);
        assert_eq!(slash_query("/two words", 10), None);
        assert_eq!(slash_query("/ /", 1), None);
    }

    #[test]
    fn matching_filters_by_prefix_in_two_languages() {
        assert_eq!(matching("tab"), vec![Insert::Table]);
        assert_eq!(matching("zit"), vec![Insert::Quote]);
        assert_eq!(matching("").len(), Insert::ALL.len());
        assert!(matching("xyz").is_empty());
    }

    #[test]
    fn a_block_on_a_blank_line_replaces_it() {
        let text = "Intro\n\n\nOutro\n";
        let e = place_block(text, 7, "---", 3);
        assert_eq!(apply(text, &e), "Intro\n\n---\n\nOutro\n");
    }

    #[test]
    fn a_block_in_a_paragraph_goes_after_it() {
        let text = "First line\n\nSecond\n";
        let e = place_block(text, 3, "---", 3);
        assert_eq!(apply(text, &e), "First line\n\n---\n\nSecond\n");
    }

    #[test]
    fn code_block_places_the_caret_between_the_fences() {
        let text = "Hello\n";
        let e = edit(text, 2, 2, Insert::Code);
        let out = apply(text, &e);
        assert_eq!(out, "Hello\n\n```\n\n```\n");
        let caret = e.start + e.select.0;
        assert_eq!(&out[caret..caret + 5], "\n```\n");
    }

    #[test]
    fn selection_is_wrapped_into_a_fence() {
        let text = "one\ntwo\nthree\n";
        let e = edit(text, 0, 7, Insert::Code);
        assert_eq!(apply(text, &e), "```\none\ntwo\n```\nthree\n");
    }

    #[test]
    fn selection_becomes_a_quote_or_a_list() {
        let text = "a\nb\nc\n";
        let q = edit(text, 0, 3, Insert::Quote);
        assert_eq!(apply(text, &q), "> a\n> b\nc\n");
        let n = edit(text, 0, 5, Insert::Numbered);
        assert_eq!(apply(text, &n), "1. a\n2. b\n3. c\n");
        let t = edit(text, 0, 1, Insert::Tasks);
        assert_eq!(apply(text, &t), "- [ ] a\nb\nc\n");
    }

    /// What the UI does for a `/command`: drop the slash text, then insert.
    fn via_slash(text: &str, kind: Insert) -> String {
        let pos = text.find('/').unwrap() + 2;
        let (s, e, _) = slash_query(text, pos).unwrap();
        let cleared = format!("{}{}", &text[..s], &text[e..]);
        let ed = edit(&cleared, s, s, kind);
        apply(&cleared, &ed)
    }

    #[test]
    fn slash_line_is_replaced_by_the_block() {
        assert_eq!(
            via_slash("Intro\n\n/code\n\nOutro\n", Insert::Code),
            "Intro\n\n```\n\n```\n\nOutro\n"
        );
    }

    #[test]
    fn slash_at_the_end_of_the_document_works() {
        assert_eq!(via_slash("Intro\n\n/quote", Insert::Quote), "Intro\n\n> \n");
    }

    #[test]
    fn footnotes_are_numbered_after_the_existing_ones() {
        let text = "Text[^1] more.\n\n[^1]: first\n";
        let e = footnote(text, 14);
        let out = apply(text, &e);
        assert!(out.starts_with("Text[^1] more.[^2]"));
        assert!(out.ends_with("[^2]: "));
        assert_eq!(e.start + e.select.0, out.len());
    }

    #[test]
    fn first_footnote_in_a_fresh_document() {
        let text = "Hello";
        let e = footnote(text, 5);
        assert_eq!(apply(text, &e), "Hello[^1]\n\n[^1]: ");
    }
}
