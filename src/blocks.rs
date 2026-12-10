//! Text operations behind the selection toolbar and the block menu.
//!
//! Everything here is plain `&str` in, [`TextEdit`] out: no GTK, so it is
//! unit-tested without a display. The UI (`selection_ui.rs`) only turns a
//! `TextEdit` into a single undoable buffer change.

use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag};

/// Replace `start..end` (byte offsets in the old text) with `replacement`
/// and select `select` (byte offsets *inside* `replacement`) afterwards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextEdit {
    pub start: usize,
    pub end: usize,
    pub replacement: String,
    pub select: (usize, usize),
}

impl TextEdit {
    fn caret(start: usize, end: usize, replacement: String, at: usize) -> Self {
        Self {
            start,
            end,
            replacement,
            select: (at, at),
        }
    }
}

/// Applies an edit to a string (used by the tests).
#[cfg(test)]
pub fn apply(text: &str, edit: &TextEdit) -> String {
    format!(
        "{}{}{}",
        &text[..edit.start],
        edit.replacement,
        &text[edit.end..]
    )
}

// ---------------------------------------------------------------------------
// Inline formatting
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Inline {
    Bold,
    Italic,
    Strike,
    Underline,
    Highlight,
    Code,
}

impl Inline {
    pub const ALL: [Inline; 6] = [
        Inline::Bold,
        Inline::Italic,
        Inline::Strike,
        Inline::Underline,
        Inline::Highlight,
        Inline::Code,
    ];

    fn open(self) -> &'static str {
        match self {
            Inline::Bold => "**",
            Inline::Italic => "*",
            Inline::Strike => "~~",
            Inline::Underline => "<u>",
            Inline::Highlight => "<mark>",
            Inline::Code => "`",
        }
    }

    fn close(self) -> &'static str {
        match self {
            Inline::Underline => "</u>",
            Inline::Highlight => "</mark>",
            other => other.open(),
        }
    }

    /// `*` and `**` share a character, so "is this wrapped?" has to look at
    /// the whole run of asterisks, not just at the first one.
    fn is_asterisk(self) -> bool {
        matches!(self, Inline::Bold | Inline::Italic)
    }
}

fn asterisks_before(text: &str, at: usize) -> usize {
    text[..at].bytes().rev().take_while(|b| *b == b'*').count()
}

fn asterisks_after(text: &str, at: usize) -> usize {
    text[at..].bytes().take_while(|b| *b == b'*').count()
}

/// Does a run of `n` asterisks on both sides carry this format?
/// `*x*` is italic (1), `**x**` bold (2), `***x***` both (3).
fn run_has(kind: Inline, n: usize) -> bool {
    match kind {
        Inline::Bold => n >= 2,
        Inline::Italic => n % 2 == 1,
        _ => false,
    }
}

/// Markers sit just outside `a..b`.
fn wrapped_outside(text: &str, a: usize, b: usize, kind: Inline) -> bool {
    if kind.is_asterisk() {
        return run_has(
            kind,
            asterisks_before(text, a).min(asterisks_after(text, b)),
        );
    }
    text[..a].ends_with(kind.open()) && text[b..].starts_with(kind.close())
}

/// Markers are part of the selected text itself.
fn wrapped_inside(text: &str, a: usize, b: usize, kind: Inline) -> bool {
    let inner = &text[a..b];
    if kind.is_asterisk() {
        let lead = inner.bytes().take_while(|c| *c == b'*').count();
        let trail = inner.bytes().rev().take_while(|c| *c == b'*').count();
        // Only asterisks: nothing to wrap.
        return lead < inner.len() && run_has(kind, lead.min(trail));
    }
    let (o, c) = (kind.open(), kind.close());
    inner.len() > o.len() + c.len() && inner.starts_with(o) && inner.ends_with(c)
}

/// Length of the block syntax at the start of a line (`> `, `## `, `- `,
/// `1. `, `- [ ] `): formatting must go after it, not around it.
pub fn block_prefix_len(line: &str) -> usize {
    let b = line.as_bytes();
    let mut i = 0;
    loop {
        while i < b.len() && b[i] == b' ' {
            i += 1;
        }
        if i < b.len() && b[i] == b'>' {
            i += 1;
            if i < b.len() && b[i] == b' ' {
                i += 1;
            }
            continue;
        }
        break;
    }
    let mut j = i;
    while j < b.len() && b[j] == b'#' {
        j += 1;
    }
    if j > i && j - i <= 6 && j < b.len() && b[j] == b' ' {
        while j < b.len() && b[j] == b' ' {
            j += 1;
        }
        return j;
    }
    if i + 1 < b.len() && matches!(b[i], b'-' | b'*' | b'+') && b[i + 1] == b' ' {
        i += 2;
        let rest = &line[i..];
        if rest.starts_with("[ ] ") || rest.starts_with("[x] ") || rest.starts_with("[X] ") {
            i += 4;
        }
        return i;
    }
    let mut k = i;
    while k < b.len() && b[k].is_ascii_digit() {
        k += 1;
    }
    if k > i && k + 1 < b.len() && matches!(b[k], b'.' | b')') && b[k + 1] == b' ' {
        return k + 2;
    }
    i
}

/// The non-blank pieces of `a..b`, one per line, with leading block syntax
/// and surrounding whitespace removed.
fn segments(text: &str, a: usize, b: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut line_start = text[..a].rfind('\n').map_or(0, |i| i + 1);
    while line_start < b {
        let line_end = text[line_start..]
            .find('\n')
            .map_or(text.len(), |i| line_start + i);
        let mut s = line_start.max(a);
        let e = line_end.min(b);
        if s == line_start {
            s += block_prefix_len(&text[line_start..line_end]).min(e.saturating_sub(s));
        }
        let piece = &text[s..e];
        let lead = piece.len() - piece.trim_start().len();
        let trimmed = piece.trim();
        if !trimmed.is_empty() {
            out.push((s + lead, s + lead + trimmed.len()));
        }
        line_start = line_end + 1;
    }
    out
}

/// Is every piece of the selection already formatted with `kind`?
pub fn is_active(text: &str, a: usize, b: usize, kind: Inline) -> bool {
    let segs = segments(text, a, b);
    !segs.is_empty()
        && segs
            .iter()
            .all(|&(s, e)| wrapped_outside(text, s, e, kind) || wrapped_inside(text, s, e, kind))
}

/// Toggle `kind` on the selection `a..b`: unwrap when every piece already
/// has it, wrap every piece otherwise. Blank lines and block syntax are left
/// alone, so a multi-paragraph or multi-item selection stays valid Markdown.
pub fn toggle_inline(text: &str, a: usize, b: usize, kind: Inline) -> Option<TextEdit> {
    let segs = segments(text, a, b);
    if segs.is_empty() {
        return None;
    }
    let unwrap = is_active(text, a, b, kind);
    let (open, close) = (kind.open(), kind.close());

    // Each piece becomes (outer range replaced, new text, inner offset).
    struct Piece {
        from: usize,
        to: usize,
        body: String,
        inner: usize,
        inner_len: usize,
    }
    let mut pieces = Vec::new();
    for &(s, e) in &segs {
        let piece = if unwrap {
            if wrapped_outside(text, s, e, kind) {
                Piece {
                    from: s - open.len(),
                    to: e + close.len(),
                    body: text[s..e].to_string(),
                    inner: 0,
                    inner_len: e - s,
                }
            } else {
                let body = text[s + open.len()..e - close.len()].to_string();
                let n = body.len();
                Piece {
                    from: s,
                    to: e,
                    body,
                    inner: 0,
                    inner_len: n,
                }
            }
        } else if wrapped_outside(text, s, e, kind) || wrapped_inside(text, s, e, kind) {
            // Mixed selection: this piece already has it, leave it as is.
            Piece {
                from: s,
                to: e,
                body: text[s..e].to_string(),
                inner: 0,
                inner_len: e - s,
            }
        } else {
            Piece {
                from: s,
                to: e,
                body: format!("{open}{}{close}", &text[s..e]),
                inner: open.len(),
                inner_len: e - s,
            }
        };
        pieces.push(piece);
    }

    let region_start = pieces.first()?.from;
    let region_end = pieces.last()?.to;
    let mut out = String::new();
    let mut cursor = region_start;
    let mut sel_start = 0;
    let mut sel_end = 0;
    for (i, p) in pieces.iter().enumerate() {
        out.push_str(&text[cursor..p.from]);
        if i == 0 {
            sel_start = out.len() + p.inner;
        }
        out.push_str(&p.body);
        if i == pieces.len() - 1 {
            sel_end = out.len() - p.body.len() + p.inner + p.inner_len;
        }
        cursor = p.to;
    }
    Some(TextEdit {
        start: region_start,
        end: region_end,
        replacement: out,
        select: (sel_start, sel_end),
    })
}

/// Inline Markdown reduced to its text: emphasis, code, links, images and the
/// `<u>`/`<mark>` tags disappear, the words stay.
fn strip_inline(content: &str) -> String {
    let mut out = String::new();
    for ev in Parser::new_ext(content, Options::ENABLE_STRIKETHROUGH) {
        match ev {
            Event::Text(t) | Event::Code(t) => out.push_str(&t),
            Event::SoftBreak | Event::HardBreak => out.push(' '),
            _ => {}
        }
    }
    out
}

/// Remove every inline format from `a..b` (and the markers just outside it
/// when the selection sits inside them).
pub fn clear_inline(text: &str, mut a: usize, mut b: usize) -> Option<TextEdit> {
    if a >= b {
        return None;
    }
    for kind in Inline::ALL {
        while wrapped_outside(text, a, b, kind) {
            a -= kind.open().len();
            b += kind.close().len();
        }
    }
    let mut out = String::new();
    let mut line_start = text[..a].rfind('\n').map_or(0, |i| i + 1);
    let mut cursor = a;
    while line_start < b {
        let line_end = text[line_start..]
            .find('\n')
            .map_or(text.len(), |i| line_start + i);
        let mut s = line_start.max(a);
        let e = line_end.min(b);
        if s == line_start {
            s += block_prefix_len(&text[line_start..line_end]).min(e.saturating_sub(s));
        }
        out.push_str(&text[cursor..s]);
        out.push_str(&strip_inline(&text[s..e]));
        cursor = e;
        line_start = line_end + 1;
    }
    out.push_str(&text[cursor..b]);
    if out == text[a..b] {
        return None;
    }
    let n = out.len();
    Some(TextEdit {
        start: a,
        end: b,
        replacement: out,
        select: (0, n),
    })
}

fn looks_like_url(s: &str) -> bool {
    let s = s.trim();
    !s.contains(char::is_whitespace)
        && (s.starts_with("http://") || s.starts_with("https://") || s.starts_with("mailto:"))
}

/// `[selection]()` with the caret in the parentheses; a selected URL becomes
/// `[](url)` with the caret in the brackets. `image` adds the leading `!`.
pub fn make_link(text: &str, a: usize, b: usize, image: bool) -> TextEdit {
    let bang = if image { "!" } else { "" };
    let sel = &text[a..b];
    if looks_like_url(sel) {
        let rep = format!("{bang}[]({})", sel.trim());
        let at = bang.len() + 1;
        return TextEdit::caret(a, b, rep, at);
    }
    let rep = format!("{bang}[{sel}]()");
    let at = rep.len() - 1;
    TextEdit::caret(a, b, rep, at)
}

// ---------------------------------------------------------------------------
// Blocks
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockKind {
    Paragraph,
    Heading(u8),
    Quote,
    Bullets,
    Numbered,
    Tasks,
    Code,
    Table,
    Rule,
    Other,
}

impl BlockKind {
    /// Short label for the handle in the margin.
    pub fn label(self) -> String {
        match self {
            BlockKind::Paragraph => "¶".into(),
            BlockKind::Heading(n) => format!("H{n}"),
            BlockKind::Quote => "❝".into(),
            BlockKind::Bullets => "•".into(),
            BlockKind::Numbered => "1.".into(),
            BlockKind::Tasks => "☐".into(),
            BlockKind::Code => "{ }".into(),
            BlockKind::Table => "▦".into(),
            BlockKind::Rule => "―".into(),
            BlockKind::Other => "…".into(),
        }
    }

    /// Tables, rules and raw HTML cannot be converted into other blocks.
    pub fn convertible(self) -> bool {
        !matches!(self, BlockKind::Table | BlockKind::Rule | BlockKind::Other)
    }
}

/// Where a block is turned into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Paragraph,
    Heading(u8),
    Quote,
    Bullets,
    Numbered,
    Tasks,
    Code,
}

impl Target {
    /// Stable id used as the action target.
    pub fn id(self) -> String {
        match self {
            Target::Paragraph => "paragraph".into(),
            Target::Heading(n) => format!("h{n}"),
            Target::Quote => "quote".into(),
            Target::Bullets => "bullets".into(),
            Target::Numbered => "numbered".into(),
            Target::Tasks => "tasks".into(),
            Target::Code => "code".into(),
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Some(match id {
            "paragraph" => Target::Paragraph,
            "quote" => Target::Quote,
            "bullets" => Target::Bullets,
            "numbered" => Target::Numbered,
            "tasks" => Target::Tasks,
            "code" => Target::Code,
            h if h.len() == 2 && h.starts_with('h') => {
                let n = h[1..].parse::<u8>().ok()?;
                if (1..=6).contains(&n) {
                    Target::Heading(n)
                } else {
                    return None;
                }
            }
            _ => return None,
        })
    }
}

/// A top-level Markdown block. `end` excludes the trailing line break.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub start: usize,
    pub end: usize,
    pub kind: BlockKind,
}

fn options() -> Options {
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_TASKLISTS);
    opts.insert(Options::ENABLE_FOOTNOTES);
    opts
}

fn level_number(level: HeadingLevel) -> u8 {
    level as u8
}

fn kind_of(tag: &Tag, source: &str) -> BlockKind {
    match tag {
        Tag::Paragraph => BlockKind::Paragraph,
        Tag::Heading { level, .. } => BlockKind::Heading(level_number(*level)),
        Tag::BlockQuote(_) => BlockKind::Quote,
        Tag::CodeBlock(_) => BlockKind::Code,
        Tag::Table(_) => BlockKind::Table,
        Tag::List(Some(_)) => BlockKind::Numbered,
        Tag::List(None) => {
            let first = source.lines().next().unwrap_or("");
            let marker_end = first.trim_start().get(2..).unwrap_or("");
            if marker_end.starts_with("[ ] ")
                || marker_end.starts_with("[x] ")
                || marker_end.starts_with("[X] ")
            {
                BlockKind::Tasks
            } else {
                BlockKind::Bullets
            }
        }
        _ => BlockKind::Other,
    }
}

fn trim_block_end(text: &str, start: usize, end: usize) -> usize {
    start + text[start..end].trim_end().len()
}

/// The top-level block that contains byte offset `pos` (its last position
/// counts), or `None` on blank lines between blocks.
pub fn block_at(text: &str, pos: usize) -> Option<Block> {
    let mut depth = 0usize;
    let mut open: Option<(usize, usize, BlockKind)> = None;
    for (event, range) in Parser::new_ext(text, options()).into_offset_iter() {
        let found = match event {
            Event::Start(tag) => {
                if depth == 0 {
                    open = Some((range.start, range.end, kind_of(&tag, &text[range.clone()])));
                }
                depth += 1;
                None
            }
            Event::End(_) => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    open.take()
                } else {
                    None
                }
            }
            Event::Rule if depth == 0 => Some((range.start, range.end, BlockKind::Rule)),
            Event::Html(_) if depth == 0 => Some((range.start, range.end, BlockKind::Other)),
            _ => None,
        };
        if let Some((start, end, kind)) = found {
            let end = trim_block_end(text, start, end);
            if start > pos {
                return None;
            }
            if pos <= end {
                return Some(Block { start, end, kind });
            }
        }
    }
    None
}

/// Every top-level block in document order.
pub fn all_blocks(text: &str) -> Vec<Block> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut open: Option<(usize, usize, BlockKind)> = None;
    for (event, range) in Parser::new_ext(text, options()).into_offset_iter() {
        let found = match event {
            Event::Start(tag) => {
                if depth == 0 {
                    open = Some((range.start, range.end, kind_of(&tag, &text[range.clone()])));
                }
                depth += 1;
                None
            }
            Event::End(_) => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    open.take()
                } else {
                    None
                }
            }
            Event::Rule if depth == 0 => Some((range.start, range.end, BlockKind::Rule)),
            Event::Html(_) if depth == 0 => Some((range.start, range.end, BlockKind::Other)),
            _ => None,
        };
        if let Some((start, end, kind)) = found {
            out.push(Block {
                start,
                end: trim_block_end(text, start, end),
                kind,
            });
        }
    }
    out
}

/// Swap the block with its neighbour (`delta` is -1 for up, +1 for down). The
/// caret keeps its place inside the moved block. `None` at the document edge.
pub fn move_block(text: &str, block: &Block, cursor: usize, delta: isize) -> Option<TextEdit> {
    let blocks = all_blocks(text);
    let i = blocks.iter().position(|b| b.start == block.start)?;
    let j = i.checked_add_signed(delta).filter(|j| *j < blocks.len())?;
    let (first, second) = if i < j {
        (&blocks[i], &blocks[j])
    } else {
        (&blocks[j], &blocks[i])
    };
    let a = &text[first.start..first.end];
    let sep = &text[first.end..second.start];
    let b = &text[second.start..second.end];
    let replacement = format!("{b}{sep}{a}");
    let inside = cursor
        .saturating_sub(block.start)
        .min(block.end - block.start);
    // Down: the moved block (`first`) now follows `second` and the separator.
    let at = if i < j {
        b.len() + sep.len() + inside
    } else {
        inside
    };
    Some(TextEdit::caret(first.start, second.end, replacement, at))
}

/// Set the info string of a fenced code block (` ```rust `). An empty
/// language removes it. `None` when the block does not open with a fence.
pub fn set_code_language(text: &str, block: &Block, lang: &str) -> Option<TextEdit> {
    let first_end = text[block.start..block.end]
        .find('\n')
        .map_or(block.end, |i| block.start + i);
    let line = &text[block.start..first_end];
    let trimmed = line.trim_start();
    let indent = line.len() - trimmed.len();
    let fence_char = trimmed.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let fence_len = trimmed.chars().take_while(|c| *c == fence_char).count();
    if fence_len < 3 {
        return None;
    }
    let fence_end = block.start + indent + fence_len;
    let replacement = lang.trim().to_string();
    let at = replacement.len();
    Some(TextEdit::caret(fence_end, first_end, replacement, at))
}

/// The language written after the opening fence, if any.
pub fn code_language(text: &str, block: &Block) -> String {
    let line = text[block.start..block.end].lines().next().unwrap_or("");
    line.trim_start()
        .trim_start_matches(['`', '~'])
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string()
}

/// Insert a copy of the block right after it; the caret lands at its end.
pub fn duplicate(text: &str, block: &Block) -> TextEdit {
    let copy = &text[block.start..block.end];
    let rep = format!("\n\n{copy}");
    let at = rep.len();
    TextEdit::caret(block.end, block.end, rep, at)
}

/// Insert an empty paragraph after the block and put the caret in it.
pub fn new_paragraph_after(text: &str, block: &Block) -> TextEdit {
    let newlines = text[block.end..]
        .bytes()
        .take_while(|b| *b == b'\n')
        .count();
    let end = block.end + newlines;
    let rep = if end >= text.len() {
        "\n\n".to_string()
    } else {
        "\n\n\n\n".to_string()
    };
    TextEdit::caret(block.end, end, rep, 2)
}

/// Remove the block together with the blank line that separated it.
pub fn delete(text: &str, block: &Block) -> TextEdit {
    let newlines = text[block.end..]
        .bytes()
        .take_while(|b| *b == b'\n')
        .count();
    let end = block.end + newlines;
    if end >= text.len() {
        // Last block: also take the separation in front of it.
        let before = text[..block.start]
            .bytes()
            .rev()
            .take_while(|b| *b == b'\n')
            .count();
        let start = block.start - before;
        let rep = if start > 0 { "\n" } else { "" };
        return TextEdit::caret(start, end, rep.to_string(), 0);
    }
    TextEdit::caret(block.start, end, String::new(), 0)
}

fn strip_list_marker(line: &str) -> &str {
    let n = block_prefix_len(line);
    let t = line.trim_start();
    // Only strip what is really a list marker, not `> ` or `# `.
    if t.starts_with('>') || t.starts_with('#') {
        return line.trim_start();
    }
    if n == 0 {
        line.trim_start()
    } else {
        &line[n..]
    }
}

/// The text lines of a block with its own syntax removed.
fn plain_lines(text: &str, block: &Block) -> Vec<String> {
    let src = &text[block.start..block.end];
    let lines: Vec<&str> = src.lines().collect();
    match block.kind {
        BlockKind::Heading(_) => {
            let first = lines.first().copied().unwrap_or("");
            if first.trim_start().starts_with('#') {
                let t = first.trim_start().trim_start_matches('#').trim();
                let t = t.trim_end_matches('#').trim_end();
                vec![t.to_string()]
            } else {
                // Setext: the last line is the underline.
                lines[..lines.len().saturating_sub(1)]
                    .iter()
                    .map(|l| l.trim().to_string())
                    .collect()
            }
        }
        BlockKind::Quote => lines
            .iter()
            .map(|l| {
                let t = l.trim_start();
                let t = t.strip_prefix('>').unwrap_or(t);
                t.strip_prefix(' ').unwrap_or(t).trim_end().to_string()
            })
            .collect(),
        BlockKind::Bullets | BlockKind::Numbered | BlockKind::Tasks => lines
            .iter()
            .map(|l| strip_list_marker(l).trim().to_string())
            .collect(),
        BlockKind::Code => {
            let mut inner: Vec<&str> = lines.clone();
            if inner.first().is_some_and(|l| {
                l.trim_start().starts_with("```") || l.trim_start().starts_with("~~~")
            }) {
                inner.remove(0);
            }
            if inner.last().is_some_and(|l| {
                l.trim() == "```" || l.trim().starts_with("````") || l.trim() == "~~~"
            }) {
                inner.pop();
            }
            inner.iter().map(|l| l.to_string()).collect()
        }
        _ => lines.iter().map(|l| l.trim().to_string()).collect(),
    }
}

fn fence_for(lines: &[String]) -> String {
    let longest = lines
        .iter()
        .map(|l| l.bytes().take_while(|b| *b == b'`').count())
        .max()
        .unwrap_or(0);
    "`".repeat(longest.max(2) + 1)
}

/// Convert the block into another kind.
pub fn turn_into(text: &str, block: &Block, target: Target) -> Option<TextEdit> {
    if !block.kind.convertible() {
        return None;
    }
    let from_list = matches!(
        block.kind,
        BlockKind::Bullets | BlockKind::Numbered | BlockKind::Tasks
    );
    let lines = plain_lines(text, block);
    let content: Vec<&String> = lines.iter().filter(|l| !l.trim().is_empty()).collect();
    let rep = match target {
        Target::Paragraph => {
            let sep = if from_list { "\n\n" } else { "\n" };
            if block.kind == BlockKind::Code {
                lines.join("\n")
            } else {
                content
                    .iter()
                    .map(|l| l.as_str())
                    .collect::<Vec<_>>()
                    .join(sep)
            }
        }
        Target::Heading(n) => {
            let joined = content
                .iter()
                .map(|l| l.trim())
                .collect::<Vec<_>>()
                .join(" ");
            format!("{} {joined}", "#".repeat(n as usize))
        }
        Target::Quote => lines
            .iter()
            .map(|l| {
                if l.is_empty() {
                    ">".to_string()
                } else {
                    format!("> {l}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Target::Bullets => content
            .iter()
            .map(|l| format!("- {l}"))
            .collect::<Vec<_>>()
            .join("\n"),
        Target::Numbered => content
            .iter()
            .enumerate()
            .map(|(i, l)| format!("{}. {l}", i + 1))
            .collect::<Vec<_>>()
            .join("\n"),
        Target::Tasks => content
            .iter()
            .map(|l| format!("- [ ] {l}"))
            .collect::<Vec<_>>()
            .join("\n"),
        Target::Code => {
            let fence = fence_for(&lines);
            format!("{fence}\n{}\n{fence}", lines.join("\n"))
        }
    };
    let at = rep.len();
    Some(TextEdit::caret(block.start, block.end, rep, at))
}

#[cfg(test)]
mod move_tests {
    use super::*;

    const DOC: &str = "# One\n\nsecond para\n\n- a\n- b\n";

    fn block_for(text: &str, needle: &str) -> Block {
        block_at(text, text.find(needle).unwrap()).unwrap()
    }

    #[test]
    fn lists_all_top_level_blocks() {
        let kinds: Vec<_> = all_blocks(DOC).iter().map(|b| b.kind).collect();
        assert_eq!(
            kinds,
            vec![
                BlockKind::Heading(1),
                BlockKind::Paragraph,
                BlockKind::Bullets
            ]
        );
    }

    #[test]
    fn moving_down_swaps_with_the_next_block() {
        let b = block_for(DOC, "second");
        let cursor = DOC.find("para").unwrap();
        let e = move_block(DOC, &b, cursor, 1).unwrap();
        assert_eq!(apply(DOC, &e), "# One\n\n- a\n- b\n\nsecond para\n");
        // The caret is still on "para" after the move.
        let out = apply(DOC, &e);
        let at = e.start + e.select.0;
        assert_eq!(&out[at..at + 4], "para");
    }

    #[test]
    fn moving_up_swaps_with_the_previous_block() {
        let b = block_for(DOC, "- a");
        let cursor = DOC.find("- b").unwrap();
        let e = move_block(DOC, &b, cursor, -1).unwrap();
        assert_eq!(apply(DOC, &e), "# One\n\n- a\n- b\n\nsecond para\n");
        let out = apply(DOC, &e);
        let at = e.start + e.select.0;
        assert_eq!(&out[at..at + 3], "- b");
    }

    #[test]
    fn no_move_past_the_edges() {
        let first = block_for(DOC, "# One");
        assert!(move_block(DOC, &first, 0, -1).is_none());
        let last = block_for(DOC, "- a");
        assert!(move_block(DOC, &last, 0, 1).is_none());
    }

    #[test]
    fn code_language_is_set_changed_and_cleared() {
        let text = "```\ncode\n```\n";
        let b = block_at(text, 0).unwrap();
        let e = set_code_language(text, &b, "rust").unwrap();
        let with = apply(text, &e);
        assert_eq!(with, "```rust\ncode\n```\n");
        let b2 = block_at(&with, 0).unwrap();
        assert_eq!(code_language(&with, &b2), "rust");
        let e2 = set_code_language(&with, &b2, "python").unwrap();
        assert_eq!(apply(&with, &e2), "```python\ncode\n```\n");
        let e3 = set_code_language(&with, &b2, "").unwrap();
        assert_eq!(apply(&with, &e3), text);
    }

    #[test]
    fn tilde_fences_and_indented_fences_keep_their_shape() {
        let text = "~~~~\nx\n~~~~\n";
        let b = block_at(text, 0).unwrap();
        let e = set_code_language(text, &b, "sh").unwrap();
        assert_eq!(apply(text, &e), "~~~~sh\nx\n~~~~\n");
    }

    #[test]
    fn indented_code_has_no_fence_to_label() {
        let text = "    indented\n";
        let b = block_at(text, 5).unwrap();
        assert!(set_code_language(text, &b, "rust").is_none());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(text: &str, a: &str, kind: Inline) -> String {
        let start = text.find(a).unwrap();
        let edit = toggle_inline(text, start, start + a.len(), kind).unwrap();
        apply(text, &edit)
    }

    #[test]
    fn wraps_and_unwraps_bold() {
        assert_eq!(run("a word b", "word", Inline::Bold), "a **word** b");
        assert_eq!(run("a **word** b", "word", Inline::Bold), "a word b");
        assert_eq!(run("a **word** b", "**word**", Inline::Bold), "a word b");
    }

    #[test]
    fn italic_does_not_mistake_bold_for_itself() {
        assert_eq!(run("**word**", "word", Inline::Italic), "***word***");
        assert_eq!(run("***word***", "word", Inline::Italic), "**word**");
        assert_eq!(run("***word***", "word", Inline::Bold), "*word*");
        assert_eq!(run("*word*", "word", Inline::Bold), "***word***");
    }

    #[test]
    fn html_formats_toggle() {
        assert_eq!(
            run("a word b", "word", Inline::Underline),
            "a <u>word</u> b"
        );
        assert_eq!(
            run("a <u>word</u> b", "word", Inline::Underline),
            "a word b"
        );
        assert_eq!(
            run("a word b", "word", Inline::Highlight),
            "a <mark>word</mark> b"
        );
    }

    #[test]
    fn strike_and_code() {
        assert_eq!(run("a word b", "word", Inline::Strike), "a ~~word~~ b");
        assert_eq!(run("a word b", "word", Inline::Code), "a `word` b");
        assert_eq!(run("a `word` b", "word", Inline::Code), "a word b");
    }

    #[test]
    fn selection_is_trimmed_and_kept() {
        let text = "a  word  b";
        let start = text.find("  word  ").unwrap();
        let edit = toggle_inline(text, start, start + 8, Inline::Bold).unwrap();
        let out = apply(text, &edit);
        assert_eq!(out, "a  **word**  b");
        let (s, e) = edit.select;
        assert_eq!(&edit.replacement[s..e], "word");
    }

    #[test]
    fn multi_line_selection_skips_block_syntax_and_blank_lines() {
        let text = "- one\n- two\n\n> three\n";
        let edit = toggle_inline(text, 0, text.len(), Inline::Bold).unwrap();
        assert_eq!(apply(text, &edit), "- **one**\n- **two**\n\n> **three**\n");
    }

    #[test]
    fn mixed_selection_wraps_the_rest() {
        let text = "**one**\ntwo";
        let edit = toggle_inline(text, 0, text.len(), Inline::Bold).unwrap();
        assert_eq!(apply(text, &edit), "**one**\n**two**");
    }

    #[test]
    fn active_state() {
        let t = "a **word** b";
        let s = t.find("word").unwrap();
        assert!(is_active(t, s, s + 4, Inline::Bold));
        assert!(!is_active(t, s, s + 4, Inline::Italic));
        assert!(!is_active(t, 0, 1, Inline::Bold));
    }

    #[test]
    fn clearing_removes_every_format() {
        let t = "a **bold _x_** and `code` and [l](http://x) b";
        let edit = clear_inline(t, 2, t.len() - 2).unwrap();
        assert_eq!(apply(t, &edit), "a bold x and code and l b");
        let t = "see <u>this</u> now";
        let s = t.find("<u>").unwrap();
        let edit = clear_inline(t, s, s + 11).unwrap();
        assert_eq!(apply(t, &edit), "see this now");
    }

    #[test]
    fn clearing_inside_markers_removes_them() {
        let t = "a ***word*** b";
        let s = t.find("word").unwrap();
        let edit = clear_inline(t, s, s + 4).unwrap();
        assert_eq!(apply(t, &edit), "a word b");
    }

    #[test]
    fn clearing_plain_text_is_a_noop() {
        assert!(clear_inline("plain text", 0, 5).is_none());
    }

    #[test]
    fn links_and_images() {
        let t = "see docs here";
        let s = t.find("docs").unwrap();
        let e = make_link(t, s, s + 4, false);
        assert_eq!(apply(t, &e), "see [docs]() here");
        assert_eq!(&e.replacement[..e.select.0], "[docs](");
        let e = make_link(t, s, s + 4, true);
        assert_eq!(apply(t, &e), "see ![docs]() here");
        let u = "go https://example.org now";
        let s = u.find("https").unwrap();
        let e = make_link(u, s, s + 19, false);
        assert_eq!(apply(u, &e), "go [](https://example.org) now");
        assert_eq!(e.select.0, 1);
    }

    const DOC: &str = "# Title\n\nFirst para\nsecond line\n\n- a\n- b\n\n```rust\nlet x = 1;\n```\n\n> quote\n\n| h |\n|---|\n| c |\n\n---\n";

    fn kind_at(text: &str, needle: &str) -> Option<BlockKind> {
        block_at(text, text.find(needle).unwrap()).map(|b| b.kind)
    }

    #[test]
    fn finds_blocks() {
        assert_eq!(kind_at(DOC, "Title"), Some(BlockKind::Heading(1)));
        assert_eq!(kind_at(DOC, "second"), Some(BlockKind::Paragraph));
        assert_eq!(kind_at(DOC, "- b"), Some(BlockKind::Bullets));
        assert_eq!(kind_at(DOC, "let x"), Some(BlockKind::Code));
        assert_eq!(kind_at(DOC, "quote"), Some(BlockKind::Quote));
        assert_eq!(kind_at(DOC, "| c"), Some(BlockKind::Table));
        assert_eq!(kind_at(DOC, "---\n"), Some(BlockKind::Rule));
        let b = block_at(DOC, DOC.find("First").unwrap()).unwrap();
        assert_eq!(&DOC[b.start..b.end], "First para\nsecond line");
    }

    #[test]
    fn blank_lines_have_no_block() {
        let pos = DOC.find("\n\nFirst").unwrap() + 1;
        assert_eq!(block_at(DOC, pos), None);
    }

    #[test]
    fn last_position_of_a_block_counts() {
        let text = "one\n\ntwo";
        let b = block_at(text, 8).unwrap();
        assert_eq!(&text[b.start..b.end], "two");
    }

    #[test]
    fn task_lists_are_recognised() {
        assert_eq!(kind_at("- [ ] a\n- [x] b\n", "a"), Some(BlockKind::Tasks));
        assert_eq!(kind_at("1. a\n2. b\n", "a"), Some(BlockKind::Numbered));
    }

    #[test]
    fn duplicate_block() {
        let t = "one\n\ntwo\n";
        let b = block_at(t, 0).unwrap();
        let e = duplicate(t, &b);
        assert_eq!(apply(t, &e), "one\n\none\n\ntwo\n");
        assert_eq!(e.select.0, "\n\none".len());
    }

    #[test]
    fn delete_block() {
        let t = "one\n\ntwo\n\nthree\n";
        let b = block_at(t, 5).unwrap();
        assert_eq!(apply(t, &delete(t, &b)), "one\n\nthree\n");
        let b = block_at(t, 0).unwrap();
        assert_eq!(apply(t, &delete(t, &b)), "two\n\nthree\n");
        let last = block_at(t, t.len() - 2).unwrap();
        assert_eq!(apply(t, &delete(t, &last)), "one\n\ntwo\n");
        let only = "alone\n";
        let b = block_at(only, 0).unwrap();
        assert_eq!(apply(only, &delete(only, &b)), "");
    }

    #[test]
    fn new_paragraph() {
        let t = "one\n\ntwo\n";
        let b = block_at(t, 0).unwrap();
        let e = new_paragraph_after(t, &b);
        assert_eq!(apply(t, &e), "one\n\n\n\ntwo\n");
        assert_eq!(e.select, (2, 2));
        let last = block_at(t, 6).unwrap();
        assert_eq!(apply(t, &new_paragraph_after(t, &last)), "one\n\ntwo\n\n");
    }

    fn turn(text: &str, at: &str, target: Target) -> String {
        let b = block_at(text, text.find(at).unwrap()).unwrap();
        apply(text, &turn_into(text, &b, target).unwrap())
    }

    #[test]
    fn turn_paragraph_into_things() {
        let t = "first\nsecond\n";
        assert_eq!(turn(t, "first", Target::Heading(2)), "## first second\n");
        assert_eq!(turn(t, "first", Target::Quote), "> first\n> second\n");
        assert_eq!(turn(t, "first", Target::Bullets), "- first\n- second\n");
        assert_eq!(turn(t, "first", Target::Numbered), "1. first\n2. second\n");
        assert_eq!(
            turn(t, "first", Target::Tasks),
            "- [ ] first\n- [ ] second\n"
        );
        assert_eq!(turn(t, "first", Target::Code), "```\nfirst\nsecond\n```\n");
    }

    #[test]
    fn turn_heading_back_to_paragraph() {
        assert_eq!(turn("## Hello ##\n", "Hello", Target::Paragraph), "Hello\n");
        assert_eq!(
            turn("Hello\n=====\n", "Hello", Target::Paragraph),
            "Hello\n"
        );
        assert_eq!(turn("# One\n", "One", Target::Heading(3)), "### One\n");
    }

    #[test]
    fn turn_list_and_quote() {
        assert_eq!(turn("- a\n- b\n", "a", Target::Paragraph), "a\n\nb\n");
        assert_eq!(
            turn("- [ ] a\n- [x] b\n", "a", Target::Bullets),
            "- a\n- b\n"
        );
        assert_eq!(
            turn("1. a\n2. b\n", "a", Target::Tasks),
            "- [ ] a\n- [ ] b\n"
        );
        assert_eq!(turn("> a\n> b\n", "a", Target::Paragraph), "a\nb\n");
        assert_eq!(turn("> a\n", "a", Target::Heading(1)), "# a\n");
    }

    #[test]
    fn turn_code_block() {
        let t = "```rust\nlet x = 1;\n```\n";
        assert_eq!(turn(t, "let", Target::Paragraph), "let x = 1;\n");
        let t = "> ```\n> inner\n";
        assert!(turn(t, "inner", Target::Code).starts_with("````\n"));
    }

    #[test]
    fn tables_rules_and_html_are_not_convertible() {
        let t = "| h |\n|---|\n| c |\n";
        let b = block_at(t, 0).unwrap();
        assert!(turn_into(t, &b, Target::Paragraph).is_none());
        let t = "---\n";
        let b = block_at(t, 0).unwrap();
        assert!(turn_into(t, &b, Target::Quote).is_none());
    }

    #[test]
    fn target_ids_round_trip() {
        for t in [
            Target::Paragraph,
            Target::Heading(1),
            Target::Heading(6),
            Target::Quote,
            Target::Bullets,
            Target::Numbered,
            Target::Tasks,
            Target::Code,
        ] {
            assert_eq!(Target::from_id(&t.id()), Some(t));
        }
        assert_eq!(Target::from_id("h7"), None);
    }
}
