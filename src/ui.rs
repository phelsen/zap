//! The catchzap window: the newest request on top, each one expandable into its headers and a
//! JSON tree. The view is a flat list of fixed-height rows rendered through `uniform_list`, so
//! only the visible rows are laid out, and large arrays, objects and strings are paged. A filter
//! field in the toolbar hides the requests that do not contain its text, opens the rest far
//! enough to show their matches, narrows arrays to their matching items, and highlights every
//! match on screen.

mod text_input;

use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Range;
use std::time::SystemTime;

use async_channel::Receiver;
use gpui::{
    AnyElement, App, Application, AssetSource, Bounds, Context, Div, ElementId, Entity,
    FocusHandle, Focusable, FontWeight, HighlightStyle, KeyBinding, MouseButton, Pixels,
    ScrollHandle, SharedString, Stateful, StyledText, TitlebarOptions, UniformListScrollHandle,
    Window, WindowBounds, WindowOptions, actions, canvas, div, fill, point, prelude::*, px, rgb,
    size, svg, uniform_list,
};

use crate::{Body, LogEntry};
use text_input::TextInput;

actions!(catchzap, [FocusFilter, ClearFilter]);

const ROW_HEIGHT: Pixels = px(26.);
const LIST_PADDING: Pixels = px(12.);
const INDENT: Pixels = px(16.);
/// Children (or wrapped string lines) revealed per "Show next" click.
const PAGE: usize = 100;
/// Strings longer than this, or with line breaks, collapse into a preview.
const LONG_STRING: usize = 100;
/// Expanded long strings are wrapped into rows of at most this many characters.
const LINE_CHARS: usize = 100;
const PREVIEW_CHARS: usize = 160;
/// At most this many matches per request are opened up by the filter; later ones stay folded,
/// so a short, common query cannot unfold a huge body.
const REVEAL_LIMIT: usize = 1000;
#[cfg(target_os = "macos")]
const MONO: &str = "Menlo";
#[cfg(target_os = "windows")]
const MONO: &str = "Consolas";
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
const MONO: &str = "DejaVu Sans Mono";
const UI_FONT: &str = ".SystemUIFont";

const CHEVRON_RIGHT: &str = "icons/chevron-right.svg";
const CHEVRON_DOWN: &str = "icons/chevron-down.svg";
const SEARCH: &str = "icons/search.svg";
const CLOSE: &str = "icons/close.svg";

mod palette {
    pub const PAGE: u32 = 0xf3f4f6;
    pub const PANEL: u32 = 0xffffff;
    pub const PANEL_OPEN: u32 = 0xf4f7fc;
    pub const DETAIL: u32 = 0xfafbfc;
    pub const BORDER: u32 = 0xe1e4e8;
    pub const BORDER_STRONG: u32 = 0xc9d1d9;
    pub const GUIDE: u32 = 0xe4e7eb;
    pub const HOVER: u32 = 0xedf1f6;
    pub const CHEVRON_HOVER: u32 = 0xdde3eb;
    pub const BADGE: u32 = 0xeef1f4;
    pub const THUMB: u32 = 0xc4cad1;
    pub const TEXT: u32 = 0x1f2328;
    pub const MUTED: u32 = 0x59636e;
    pub const FAINT: u32 = 0x8c959f;
    pub const ACCENT: u32 = 0x0969da;
    pub const KEY: u32 = 0x8250df;
    pub const STRING: u32 = 0x116329;
    pub const NUMBER: u32 = 0x0550ae;
    pub const BOOL: u32 = 0x953800;
    pub const NULL: u32 = 0x8c959f;
    pub const MATCH: u32 = 0xffe38a;
}

/// Serves the icons from the binary, so the app needs no asset directory.
struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        let svg = match path {
            CHEVRON_RIGHT => {
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><path d="M6 3.5 10.5 8 6 12.5" fill="none" stroke="#000" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/></svg>"##
            }
            CHEVRON_DOWN => {
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><path d="M3.5 6 8 10.5 12.5 6" fill="none" stroke="#000" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/></svg>"##
            }
            SEARCH => {
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><circle cx="7" cy="7" r="4.5" fill="none" stroke="#000" stroke-width="1.6"/><path d="M10.5 10.5 14 14" fill="none" stroke="#000" stroke-width="1.6" stroke-linecap="round"/></svg>"##
            }
            CLOSE => {
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><path d="M4.5 4.5 11.5 11.5M11.5 4.5 4.5 11.5" fill="none" stroke="#000" stroke-width="1.8" stroke-linecap="round"/></svg>"##
            }
            _ => return Ok(None),
        };
        Ok(Some(Cow::Borrowed(svg.as_bytes())))
    }

    fn list(&self, _path: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

/// A request body as a flat arena. Node 0 is the root; the children of a container are
/// contiguous, so a container only stores their range.
struct Tree {
    nodes: Vec<Node>,
    /// The nodes the filter opens on top of the user's own expansions, each with how many of
    /// its children (or lines) it must list to show its matches. Cleared with the filter.
    revealed: HashMap<usize, usize>,
    /// The arrays with matching items, which the filter narrows to those items. Cleared with
    /// the filter; arrays without matching items stay whole.
    filtered: HashMap<usize, Filtered>,
}

/// The items of an array that contain matches, listed in place of all its items.
struct Filtered {
    /// The matching items' nodes, in order.
    items: Vec<usize>,
    /// False when the search reached the match limit before the array's last item.
    complete: bool,
}

struct Node {
    key: Key,
    value: Value,
    expanded: bool,
    /// How many children (or wrapped lines) are listed while expanded.
    shown: usize,
}

enum Key {
    Root,
    Index(usize),
    Name(SharedString),
}

enum Value {
    Null,
    Bool(bool),
    Number(SharedString),
    Str(SharedString),
    Text(Box<LongText>),
    Array(Range<usize>),
    Object(Range<usize>),
}

/// A string too long for one row, pre-wrapped into byte ranges.
struct LongText {
    text: SharedString,
    lines: Vec<Range<usize>>,
    chars: usize,
}

impl Node {
    fn new(key: Key) -> Self {
        Self {
            key,
            value: Value::Null,
            expanded: false,
            shown: PAGE,
        }
    }

    /// The number of rows this node can list below itself.
    fn total(&self) -> usize {
        match &self.value {
            Value::Array(children) | Value::Object(children) => children.len(),
            Value::Text(text) => text.lines.len(),
            _ => 0,
        }
    }
}

impl Value {
    fn string(text: String) -> Self {
        if text.contains('\n') || text.chars().nth(LONG_STRING).is_some() {
            Value::Text(Box::new(LongText::new(text)))
        } else {
            Value::Str(text.into())
        }
    }

    fn describe(&self) -> String {
        match self {
            Value::Null => "null".into(),
            Value::Bool(_) => "boolean".into(),
            Value::Number(_) => "number".into(),
            Value::Str(_) => "string".into(),
            Value::Text(text) => format!("string · {}", count(text.chars, "char", "chars")),
            Value::Array(children) => format!("array · {}", count(children.len(), "item", "items")),
            Value::Object(children) => format!("object · {}", count(children.len(), "key", "keys")),
        }
    }
}

impl LongText {
    fn new(text: String) -> Self {
        Self {
            lines: wrap_lines(&text, LINE_CHARS),
            chars: text.chars().count(),
            text: text.into(),
        }
    }
}

impl Tree {
    fn from_json(value: serde_json::Value) -> Self {
        let mut nodes = vec![Node::new(Key::Root)];
        let mut root_len = 0;
        // Iterative, so deeply nested bodies cannot overflow the stack.
        let mut stack = vec![(0usize, 0usize, value)];
        while let Some((slot, depth, value)) = stack.pop() {
            let start = nodes.len();
            let value = match value {
                serde_json::Value::Null => Value::Null,
                serde_json::Value::Bool(b) => Value::Bool(b),
                serde_json::Value::Number(n) => Value::Number(n.to_string().into()),
                serde_json::Value::String(s) => Value::string(s),
                serde_json::Value::Array(items) => {
                    for (i, item) in items.into_iter().enumerate() {
                        nodes.push(Node::new(Key::Index(i)));
                        stack.push((start + i, depth + 1, item));
                    }
                    Value::Array(start..nodes.len())
                }
                serde_json::Value::Object(map) => {
                    for (i, (key, item)) in map.into_iter().enumerate() {
                        nodes.push(Node::new(Key::Name(key.into())));
                        stack.push((start + i, depth + 1, item));
                    }
                    Value::Object(start..nodes.len())
                }
            };
            let len = nodes.len() - start;
            if depth == 0 {
                root_len = len;
            }
            // Open the root, and the containers right below a small root.
            let node = &mut nodes[slot];
            node.expanded = match value {
                Value::Array(_) | Value::Object(_) => {
                    depth == 0 || (depth == 1 && root_len <= 20 && len <= 50)
                }
                Value::Text(_) => depth == 0,
                _ => false,
            };
            node.value = value;
        }
        Self { nodes, revealed: HashMap::new(), filtered: HashMap::new() }
    }

    fn from_text(text: String) -> Self {
        let mut root = Node::new(Key::Root);
        root.value = Value::Text(Box::new(LongText::new(text)));
        root.expanded = true;
        Self { nodes: vec![root], revealed: HashMap::new(), filtered: HashMap::new() }
    }

    /// Whether the node lists its children (or lines): opened by the user or by the filter.
    fn is_open(&self, node: usize) -> bool {
        self.nodes[node].expanded || self.revealed.contains_key(&node)
    }

    /// How many children (or lines) the node lists while open, in whole pages.
    fn shown(&self, node: usize) -> usize {
        let needed = self.revealed.get(&node).map_or(0, |needed| needed.div_ceil(PAGE) * PAGE);
        let node = &self.nodes[node];
        node.shown.max(needed).min(node.total())
    }

    /// "3 of 250 items" for an array the filter narrows, otherwise "250 items".
    fn items_label(&self, node: usize) -> String {
        let total = count(self.nodes[node].total(), "item", "items");
        match self.filtered.get(&node) {
            Some(filtered) => format!("{} of {total}", thousands(filtered.items.len())),
            None => total,
        }
    }

    /// Opens or closes a node as shown; the user's choice then replaces the filter's. An array
    /// the filter narrows stays narrowed.
    fn toggle(&mut self, node: usize) {
        self.nodes[node].expanded = !self.is_open(node);
        self.revealed.remove(&node);
    }

    /// Lists the next page of a node's children (or lines), or all of them.
    fn show_more(&mut self, node: usize, all: bool) {
        let total = self.nodes[node].total();
        let shown = self.shown(node);
        self.nodes[node].shown = if all { total } else { (shown + PAGE).min(total) };
    }

    /// Opens the nodes that hide matches of `filter` (lowercase) and narrows arrays to their
    /// matching items; an empty filter undoes both. Returns whether anything in the body matched.
    fn reveal(&mut self, filter: &str) -> bool {
        let (mut revealed, mut filtered, mut budget) = (HashMap::new(), HashMap::new(), REVEAL_LIMIT);
        let found = !filter.is_empty()
            && reveal_node(self, 0, filter, &mut budget, &mut revealed, &mut filtered);
        self.revealed = revealed;
        self.filtered = filtered;
        found
    }
}

/// Finds the matches of `filter` in a node and below it, spending one of `budget` per match.
/// Records in `revealed` which nodes must open and how many children each must list, and in
/// `filtered` the matching items of each array.
fn reveal_node(
    tree: &Tree,
    node: usize,
    filter: &str,
    budget: &mut usize,
    revealed: &mut HashMap<usize, usize>,
    filtered: &mut HashMap<usize, Filtered>,
) -> bool {
    if *budget == 0 {
        return false;
    }
    let current = &tree.nodes[node];
    let key_match = matches!(&current.key, Key::Name(name) if contains_match(name, filter));
    let (value_match, last) = match &current.value {
        Value::Null => (contains_match("null", filter), None),
        Value::Bool(b) => (contains_match(if *b { "true" } else { "false" }, filter), None),
        Value::Number(n) => (contains_match(n, filter), None),
        // Shown quoted, so a query may include the quotes.
        Value::Str(s) => (
            contains_match(s, filter)
                || (filter.contains('"') && contains_match(&format!("\"{s}\""), filter)),
            None,
        ),
        Value::Text(text) => {
            let mut last = None;
            for (i, line) in text.lines.iter().enumerate() {
                if *budget == 0 {
                    break;
                }
                if contains_match(&text.text[line.clone()], filter) {
                    *budget -= 1;
                    last = Some(i);
                }
            }
            (false, last)
        }
        Value::Array(children) | Value::Object(children) => {
            let mut matched = Vec::new();
            let mut complete = true;
            for (i, child) in children.clone().enumerate() {
                if reveal_node(tree, child, filter, budget, revealed, filtered) {
                    matched.push(child);
                }
                if *budget == 0 {
                    complete = i + 1 == children.len();
                    break;
                }
            }
            let last = matched.last().map(|child| child - children.start);
            if matches!(current.value, Value::Array(_)) && !matched.is_empty() {
                filtered.insert(node, Filtered { items: matched, complete });
            }
            (false, last)
        }
    };
    if key_match || value_match {
        *budget = budget.saturating_sub(1);
    }
    if let Some(last) = last {
        revealed.insert(node, last + 1);
    }
    key_match || value_match || last.is_some()
}

/// Lowercases character by character, so offsets in the result map back predictably.
fn lowercase(text: &str) -> String {
    text.chars().flat_map(char::to_lowercase).collect()
}

/// Whether `text` contains `filter` (lowercase), ignoring case.
fn contains_match(text: &str, filter: &str) -> bool {
    if filter.is_empty() {
        return true;
    }
    if text.is_ascii() {
        // The common case, without allocating.
        let filter = filter.as_bytes();
        return text.as_bytes().windows(filter.len()).any(|w| w.eq_ignore_ascii_case(filter));
    }
    lowercase(text).contains(filter)
}

/// The byte ranges of `text` that match `filter` (lowercase), ignoring case: sorted and
/// non-overlapping, on character boundaries.
fn find_matches(text: &str, filter: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    if filter.is_empty() {
        return ranges;
    }
    if text.is_ascii() {
        let (text, filter) = (text.as_bytes(), filter.as_bytes());
        let mut i = 0;
        while i + filter.len() <= text.len() {
            if text[i..i + filter.len()].eq_ignore_ascii_case(filter) {
                ranges.push(i..i + filter.len());
                i += filter.len();
            } else {
                i += 1;
            }
        }
        return ranges;
    }
    // Lowercasing can change a character's length: remember where each lowercase byte came from.
    let mut lower = String::with_capacity(text.len());
    let mut origin = Vec::with_capacity(text.len());
    for (i, c) in text.char_indices() {
        for l in c.to_lowercase() {
            lower.push(l);
            origin.resize(lower.len(), i);
        }
    }
    let mut from = 0;
    while let Some(at) = lower[from..].find(filter) {
        let (start, end) = (from + at, from + at + filter.len());
        // Cover every original character the match touches.
        let last = origin[end - 1];
        let last_len = text[last..].chars().next().map_or(0, char::len_utf8);
        let range = origin[start]..last + last_len;
        // Two matches inside one expanding character would overlap.
        if ranges.last().is_none_or(|prev: &Range<usize>| prev.end <= range.start) {
            ranges.push(range);
        }
        from = end;
    }
    ranges
}

/// Text with the matches of `filter` (lowercase) highlighted.
fn highlighted(text: impl Into<SharedString>, filter: &str) -> StyledText {
    let text = text.into();
    let style = HighlightStyle {
        background_color: Some(rgb(palette::MATCH).into()),
        ..Default::default()
    };
    let ranges = find_matches(&text, filter);
    StyledText::new(text).with_highlights(ranges.into_iter().map(|range| (range, style)))
}

/// Splits text at line breaks, then wraps each line to `width` characters, preferring to break
/// after a space. Returns byte ranges into `text`.
fn wrap_lines(text: &str, width: usize) -> Vec<Range<usize>> {
    let mut lines = Vec::new();
    let mut base = 0;
    for raw in text.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let mut start = 0;
        loop {
            let rest = &line[start..];
            let end = rest.char_indices().nth(width).map_or(rest.len(), |(i, _)| i);
            let cut = match rest[..end].rfind(' ') {
                Some(space) if end < rest.len() && space >= end / 2 => space + 1,
                _ => end,
            };
            lines.push(base + start..base + start + cut);
            start += cut;
            if start >= line.len() {
                break;
            }
        }
        base += raw.len() + 1;
    }
    if text.ends_with('\n') {
        lines.pop();
    }
    lines
}

/// Makes text safe for a single row: line breaks become ↵, tabs spaces, other controls blanks.
fn single_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    push_single_line(&mut out, text.chars());
    out
}

fn push_single_line(out: &mut String, chars: impl Iterator<Item = char>) {
    for c in chars {
        match c {
            '\n' => out.push('↵'),
            '\t' => out.push_str("    "),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
}

/// Appends as much of `text` as fits in `budget` bytes of `out`, marking a cut with an ellipsis.
fn push_clipped(out: &mut String, text: &str, budget: usize) {
    let mut chars = text.chars();
    push_single_line(out, chars.by_ref().take(budget.saturating_sub(out.len())));
    if chars.next().is_some() {
        out.push('…');
    }
}

/// Writes a compact one-line rendering of a node, stopping soon after `budget` bytes, so the
/// cost stays small however large the node is.
fn preview(tree: &Tree, node: usize, out: &mut String, budget: usize) {
    if out.len() >= budget {
        return;
    }
    match &tree.nodes[node].value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(n),
        Value::Str(s) => push_quoted(out, s, budget),
        Value::Text(text) => push_quoted(out, &text.text, budget),
        Value::Array(children) | Value::Object(children) => {
            let object = matches!(tree.nodes[node].value, Value::Object(_));
            out.push(if object { '{' } else { '[' });
            for (i, child) in children.clone().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                if out.len() >= budget {
                    out.push('…');
                    break;
                }
                if let Key::Name(name) = &tree.nodes[child].key {
                    push_clipped(out, name, budget);
                    out.push_str(": ");
                }
                preview(tree, child, out, budget);
            }
            out.push(if object { '}' } else { ']' });
        }
    }
}

fn push_quoted(out: &mut String, text: &str, budget: usize) {
    out.push('"');
    push_clipped(out, text, budget);
    out.push('"');
}

fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn count(n: usize, singular: &str, plural: &str) -> String {
    format!("{} {}", thousands(n), if n == 1 { singular } else { plural })
}

fn human_size(bytes: usize) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.1} KB", bytes as f64 / 1024.),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.),
    }
}

struct EntryView {
    received: SystemTime,
    method: SharedString,
    target: SharedString,
    time: SharedString,
    size: SharedString,
    preview: SharedString,
    /// The request line and peer, followed by the request headers.
    meta: Vec<(SharedString, SharedString)>,
    header_count: usize,
    body: Option<Tree>,
    body_label: SharedString,
    body_is_text: bool,
    expanded: bool,
    headers_expanded: bool,
    /// The console rendering of the request, lowercased: what the filter is matched against.
    search_text: String,
    /// Whether the entry matches the current filter.
    visible: bool,
    /// Whether the filter opens the card, or its headers, to show matches in them.
    revealed: bool,
    headers_revealed: bool,
}

impl EntryView {
    fn new(entry: LogEntry) -> Self {
        let search_text = lowercase(&entry.text);
        let mut parts = entry.request_line.split_whitespace();
        let method = parts.next().unwrap_or("?").to_owned();
        let target = parts.next().unwrap_or("").to_owned();
        let size = human_size(entry.body_len);

        let mut preview_text = String::new();
        let (body, body_label, body_is_text) = match entry.body {
            Body::Empty => (None, "empty".to_owned(), false),
            Body::Json(json) => {
                let tree = Tree::from_json(json);
                preview(&tree, 0, &mut preview_text, PREVIEW_CHARS);
                let label = format!("JSON {} · {size}", tree.nodes[0].value.describe());
                (Some(tree), label, false)
            }
            Body::Text(text) => {
                push_clipped(&mut preview_text, &text, PREVIEW_CHARS);
                let tree = Tree::from_text(text);
                let lines = tree.nodes[0].total();
                let label = format!("text · {} · {size}", count(lines, "line", "lines"));
                (Some(tree), label, true)
            }
        };

        let mut meta = vec![
            ("Request".into(), entry.request_line.into()),
            ("From".into(), entry.peer.into()),
        ];
        let header_count = entry.headers.len();
        meta.extend(
            entry
                .headers
                .into_iter()
                .map(|(name, value)| (name.into(), single_line(&value).into())),
        );

        Self {
            method: method.into(),
            target: target.into(),
            received: entry.received,
            time: entry.time.into(),
            size: if entry.body_len > 0 { size.into() } else { SharedString::default() },
            preview: preview_text.into(),
            meta,
            header_count,
            body,
            body_label: body_label.into(),
            body_is_text,
            expanded: false,
            headers_expanded: false,
            search_text,
            visible: true,
            revealed: false,
            headers_revealed: false,
        }
    }

    fn is_open(&self) -> bool {
        self.expanded || self.revealed
    }

    fn headers_open(&self) -> bool {
        self.headers_expanded || self.headers_revealed
    }

    // Toggles flip what is shown, and the user's choice then replaces the filter's.

    fn toggle(&mut self) {
        self.set_expanded(!self.is_open());
    }

    fn toggle_headers(&mut self) {
        self.headers_expanded = !self.headers_open();
        self.headers_revealed = false;
    }

    fn set_expanded(&mut self, expanded: bool) {
        self.expanded = expanded;
        self.revealed = false;
    }

    /// Shows the entry if it matches `filter` (lowercase), opened far enough to show the
    /// matches; a hidden entry keeps nothing open for the filter.
    fn apply_filter(&mut self, filter: &str) {
        self.visible = self.matches(filter);
        self.reveal(if self.visible { filter } else { "" });
    }

    /// Opens what is needed to show the matches of `filter` (lowercase) in the headers and
    /// body; an empty filter closes it all again.
    fn reveal(&mut self, filter: &str) {
        let body = self.body.as_mut().is_some_and(|tree| tree.reveal(filter));
        // The first two rows are the request line and the peer, under labels of their own.
        let summary = [&self.method, &self.target];
        self.headers_revealed = !filter.is_empty()
            && self.meta.iter().enumerate().any(|(i, (name, value))| match i {
                // The method and target are already visible in the summary.
                0 => {
                    contains_match(value, filter)
                        && !summary.iter().any(|text| contains_match(text, filter))
                }
                1 => contains_match(value, filter),
                _ => contains_match(name, filter) || contains_match(value, filter),
            });
        self.revealed = body || self.headers_revealed;
    }

    /// Whether the request line, peer, headers or body contain `filter`, which must already be
    /// lowercase. An empty filter matches everything.
    fn matches(&self, filter: &str) -> bool {
        self.search_text.contains(filter)
    }
}

/// One line of the view. Rows hold indices only; their text is produced when they are visible.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Row {
    entry: u32,
    depth: u16,
    kind: RowKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RowKind {
    Summary,
    MetaLabel,
    Meta(u32),
    BodyLabel,
    Node(u32),
    Line { node: u32, line: u32 },
    More(u32),
    /// Ends an array the filter narrowed but could not search to the end.
    Stopped(u32),
}

/// Flattens the expanded parts of the visible entries into rows, newest entry first.
fn build_rows(entries: &[EntryView]) -> Vec<Row> {
    let mut rows = Vec::new();
    for (index, entry) in entries.iter().enumerate().rev() {
        if !entry.visible {
            continue;
        }
        let entry_ix = index as u32;
        let row = |kind| Row { entry: entry_ix, depth: 0, kind };
        rows.push(row(RowKind::Summary));
        if !entry.is_open() {
            continue;
        }
        rows.push(row(RowKind::MetaLabel));
        if entry.headers_open() {
            rows.extend((0..entry.meta.len()).map(|i| row(RowKind::Meta(i as u32))));
        }
        if let Some(tree) = &entry.body {
            rows.push(row(RowKind::BodyLabel));
            // The root is always open: list its contents, or the root itself for a scalar.
            if tree.nodes[0].total() > 0 {
                push_children(tree, 0, 0, entry_ix, &mut rows);
            } else {
                rows.push(row(RowKind::Node(0)));
            }
        }
    }
    rows
}

fn push_children(tree: &Tree, node: usize, depth: u16, entry: u32, rows: &mut Vec<Row>) {
    let row = |kind| Row { entry, depth, kind };
    // An array the filter narrows lists only its matching items, unpaged: the match limit
    // bounds them.
    if let Some(filtered) = tree.filtered.get(&node) {
        for &child in &filtered.items {
            push_node(tree, child, depth, entry, rows);
        }
        if !filtered.complete {
            rows.push(row(RowKind::Stopped(node as u32)));
        }
        return;
    }
    let parent = &tree.nodes[node];
    let shown = tree.shown(node);
    match &parent.value {
        Value::Array(children) | Value::Object(children) => {
            for child in children.start..children.start + shown {
                push_node(tree, child, depth, entry, rows);
            }
        }
        Value::Text(_) => rows.extend((0..shown).map(|line| {
            row(RowKind::Line {
                node: node as u32,
                line: line as u32,
            })
        })),
        _ => return,
    }
    if shown < parent.total() {
        rows.push(row(RowKind::More(node as u32)));
    }
}

/// A node's row, followed by its children's while it is open.
fn push_node(tree: &Tree, node: usize, depth: u16, entry: u32, rows: &mut Vec<Row>) {
    rows.push(Row { entry, depth, kind: RowKind::Node(node as u32) });
    if tree.is_open(node) {
        push_children(tree, node, depth + 1, entry, rows);
    }
}

/// Adds an entry in arrival order and returns the index of its row, or `None` when the filter
/// hides it. A large body can finish processing after a later small one, so it may belong
/// before the end.
fn insert_entry(entries: &mut Vec<EntryView>, rows: &mut Vec<Row>, entry: EntryView) -> Option<usize> {
    let at = entries.partition_point(|e| e.received <= entry.received);
    let (visible, open) = (entry.visible, entry.is_open());
    entries.insert(at, entry);
    let summary = Row { entry: at as u32, depth: 0, kind: RowKind::Summary };
    if at + 1 == entries.len() && !open {
        // The newest entry, collapsed, goes on top: at most one new row there.
        visible.then(|| {
            rows.insert(0, summary);
            0
        })
    } else {
        // Inserting shifts the indices of the later entries, and an entry the filter opened
        // brings rows of its own: rebuild.
        *rows = build_rows(entries);
        rows.iter().position(|row| *row == summary)
    }
}

struct LogView {
    address: SharedString,
    entries: Vec<EntryView>,
    rows: Vec<Row>,
    scroll: UniformListScrollHandle,
    drag: Option<(Pixels, Pixels)>,
    focus_handle: FocusHandle,
    filter_input: Entity<TextInput>,
    /// The filter text, lowercased; empty shows every request.
    filter: String,
}

// Map the scroll offset to a thumb that stays usable even for very long logs.
fn thumb_geometry(height: Pixels, max_scroll: Pixels, offset: Pixels) -> Option<(Pixels, Pixels)> {
    if height <= px(0.) || max_scroll <= px(0.) {
        return None;
    }
    let thumb_height = (height * (height / (height + max_scroll)))
        .max(px(24.))
        .min(height);
    let travel = height - thumb_height;
    let top = travel * (-offset / max_scroll).clamp(0., 1.);
    Some((top, thumb_height))
}

impl LogView {
    fn new(
        receiver: Receiver<LogEntry>,
        address: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // Build each entry's tree, and apply the filter to it, on a background thread, then
        // update the view on GPUI's main thread. Awaiting each build in turn keeps the arrival
        // order.
        cx.spawn(async move |view, cx| {
            while let Ok(entry) = receiver.recv().await {
                let Ok(filter) = view.read_with(cx, |view, _| view.filter.clone()) else {
                    break;
                };
                let filtered = cx
                    .background_executor()
                    .spawn(async move {
                        let mut entry = EntryView::new(entry);
                        entry.apply_filter(&filter);
                        (entry, filter)
                    })
                    .await;
                if view.update(cx, |view, cx| view.push_entry(filtered, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        cx.on_release(|_, cx| cx.quit()).detach();

        let filter_input = cx.new(|cx| TextInput::new("Filter requests", cx));
        cx.subscribe(&filter_input, |this, input, _: &text_input::Changed, cx| {
            let text = input.read(cx).text().clone();
            this.set_filter(&text, cx);
        })
        .detach();
        // Focus the window itself, so its key bindings work before anything is clicked.
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle);

        Self {
            address,
            entries: Vec::new(),
            rows: Vec::new(),
            scroll: UniformListScrollHandle::new(),
            drag: None,
            focus_handle,
            filter_input,
            filter: String::new(),
        }
    }

    fn scroll_handle(&self) -> ScrollHandle {
        self.scroll.0.borrow().base_handle.clone()
    }

    /// Adds an entry, given with the filter it was matched against.
    fn push_entry(&mut self, (mut entry, filter): (EntryView, String), cx: &mut Context<Self>) {
        // The filter may have changed while the entry was being built.
        if filter != self.filter {
            entry.apply_filter(&self.filter);
        }
        let before = self.rows.len();
        // A hidden entry adds no row, so the scroll position stays as it is.
        if let Some(row_ix) = insert_entry(&mut self.entries, &mut self.rows, entry) {
            // At the top, stay there to show it; otherwise keep the rows being read in place.
            let added = self.rows.len() - before;
            let scroll = self.scroll_handle();
            let mut offset = scroll.offset();
            if offset.y < px(0.) && ROW_HEIGHT * row_ix < -offset.y {
                offset.y -= ROW_HEIGHT * added;
                scroll.set_offset(offset);
            }
        }
        cx.notify();
    }

    /// Shows only the entries that contain `text`, ignoring case, opened far enough to show
    /// their matches, and scrolls to the top. Clearing the filter restores what the user had open.
    fn set_filter(&mut self, text: &str, cx: &mut Context<Self>) {
        let filter = lowercase(text);
        // A change of case alone, or an IME re-marking the same text, changes nothing.
        if filter == self.filter {
            return;
        }
        self.filter = filter;
        for entry in &mut self.entries {
            entry.apply_filter(&self.filter);
        }
        self.rows = build_rows(&self.entries);
        self.scroll_handle().set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    fn focus_filter(&mut self, _: &FocusFilter, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.filter_input.focus_handle(cx));
        self.filter_input.update(cx, |input, cx| input.select_all_text(cx));
    }

    /// Empties the filter; with the filter already empty, leaves the field.
    fn clear_filter(&mut self, _: &ClearFilter, window: &mut Window, cx: &mut Context<Self>) {
        if self.filter_input.read(cx).text().is_empty() {
            window.focus(&self.focus_handle);
        } else {
            self.filter_input.update(cx, |input, cx| input.set_text("", cx));
        }
    }

    fn visible_count(&self) -> usize {
        self.entries.iter().filter(|entry| entry.visible).count()
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        self.rows = build_rows(&self.entries);
        // Collapsing can shrink the content below the current scroll position.
        let scroll = self.scroll_handle();
        let content = ROW_HEIGHT * self.rows.len() + LIST_PADDING * 2.;
        let min = (scroll.bounds().size.height - content).min(px(0.));
        let mut offset = scroll.offset();
        if offset.y < min {
            offset.y = min;
            scroll.set_offset(offset);
        }
        cx.notify();
    }

    fn toggle_entry(&mut self, entry: usize, cx: &mut Context<Self>) {
        if let Some(entry) = self.entries.get_mut(entry) {
            entry.toggle();
            self.rebuild(cx);
        }
    }

    fn toggle_headers(&mut self, entry: usize, cx: &mut Context<Self>) {
        if let Some(entry) = self.entries.get_mut(entry) {
            entry.toggle_headers();
            self.rebuild(cx);
        }
    }

    /// The tree of an entry, if it has a node `node`.
    fn tree_mut(&mut self, entry: usize, node: usize) -> Option<&mut Tree> {
        let tree = self.entries.get_mut(entry)?.body.as_mut()?;
        (node < tree.nodes.len()).then_some(tree)
    }

    fn toggle_node(&mut self, entry: usize, node: usize, cx: &mut Context<Self>) {
        if let Some(tree) = self.tree_mut(entry, node) {
            tree.toggle(node);
            self.rebuild(cx);
        }
    }

    fn show_more(&mut self, entry: usize, node: usize, all: bool, cx: &mut Context<Self>) {
        if let Some(tree) = self.tree_mut(entry, node) {
            tree.show_more(node, all);
            self.rebuild(cx);
        }
    }

    /// Opens or closes the request cards the filter shows; nested nodes keep their state.
    fn set_all_expanded(&mut self, expanded: bool, cx: &mut Context<Self>) {
        for entry in self.entries.iter_mut().filter(|entry| entry.visible) {
            entry.set_expanded(expanded);
        }
        self.rebuild(cx);
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        self.entries.clear();
        self.rows.clear();
        self.scroll_handle().set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    fn render_toolbar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let any_entries = !self.entries.is_empty();
        let any_rows = !self.rows.is_empty();
        let requests = if self.filter.is_empty() {
            count(self.entries.len(), "request", "requests")
        } else {
            format!(
                "{} of {}",
                thousands(self.visible_count()),
                count(self.entries.len(), "request", "requests")
            )
        };
        div()
            .flex_none()
            .h(px(44.))
            .px_4()
            .flex()
            .items_center()
            .gap_2()
            .bg(rgb(palette::PANEL))
            .border_b_1()
            .border_color(rgb(palette::BORDER))
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::BOLD)
                    .child("catchzap"),
            )
            .child(badge(requests))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(rgb(palette::FAINT))
                    .child(self.address.clone()),
            )
            .child(self.render_filter(window, cx))
            .child(
                toolbar_button("expand-all", "Expand all", any_rows)
                    .on_click(cx.listener(|this, _, _, cx| this.set_all_expanded(true, cx))),
            )
            .child(
                toolbar_button("collapse-all", "Collapse all", any_rows)
                    .on_click(cx.listener(|this, _, _, cx| this.set_all_expanded(false, cx))),
            )
            .child(
                toolbar_button("clear", "Clear", any_entries)
                    .on_click(cx.listener(|this, _, _, cx| this.clear(cx))),
            )
    }

    fn render_filter(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.filter_input.focus_handle(cx).is_focused(window);
        let has_text = !self.filter_input.read(cx).text().is_empty();
        div()
            .flex_none()
            .w(px(240.))
            .h(px(26.))
            .pl_2()
            .pr_1()
            .flex()
            .items_center()
            .gap_1p5()
            .rounded_md()
            .border_1()
            .border_color(rgb(if focused { palette::ACCENT } else { palette::BORDER }))
            .bg(rgb(palette::PANEL))
            .text_xs()
            .child(
                svg()
                    .flex_none()
                    .path(SEARCH)
                    .size(px(12.))
                    .text_color(rgb(palette::FAINT)),
            )
            .child(self.filter_input.clone())
            .children(has_text.then(|| {
                div()
                    .id("clear-filter")
                    .flex_none()
                    .size(px(18.))
                    .rounded_sm()
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(palette::HOVER)))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.filter_input.update(cx, |input, cx| input.set_text("", cx));
                        // The click moved focus to the window: hand it back to the field.
                        window.focus(&this.filter_input.focus_handle(cx));
                    }))
                    .child(
                        svg()
                            .path(CLOSE)
                            .size(px(10.))
                            .text_color(rgb(palette::MUTED)),
                    )
            }))
    }

    fn render_row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let row = self.rows[ix];
        let entry_ix = row.entry as usize;
        let entry = &self.entries[entry_ix];

        // Rows share one bordered panel; each request is divided from the one above it.
        let mut el = div()
            .id(("row", ix))
            .group("row")
            .w_full()
            .h(ROW_HEIGHT)
            .flex()
            .items_center()
            .overflow_hidden()
            .border_l_1()
            .border_r_1()
            .border_color(rgb(palette::BORDER));
        if ix == 0 {
            el = el.border_t_1().rounded_t_lg();
        } else if row.kind == RowKind::Summary {
            el = el.border_t_1();
        }
        if ix + 1 == self.rows.len() {
            el = el.border_b_1().rounded_b_lg();
        }
        if row.kind == RowKind::Summary {
            return self.render_summary(el, entry_ix, entry, cx).into_any_element();
        }

        let el = el
            .bg(rgb(palette::DETAIL))
            .pl_3()
            .pr_3()
            .font_family(MONO)
            .text_xs();
        let depth = row.depth as usize;
        let filter = self.filter.as_str();
        match row.kind {
            RowKind::Summary => unreachable!(),
            RowKind::MetaLabel => el
                .cursor_pointer()
                .hover(|s| s.bg(rgb(palette::HOVER)))
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_headers(entry_ix, cx)))
                .child(indent(1))
                .child(chevron(entry.headers_open()))
                .child(section_label("HEADERS"))
                .child(badge(thousands(entry.header_count)))
                .into_any_element(),
            RowKind::Meta(index) => {
                let (name, value) = &entry.meta[index as usize];
                el.child(indent(2))
                    .child(chevron_space())
                    .child(
                        content()
                            .child(
                                div()
                                    .flex_none()
                                    .text_color(rgb(palette::MUTED))
                                    .child(highlighted(format!("{name}:"), filter)),
                            )
                            .child(text_cell(highlighted(value.clone(), filter), palette::TEXT)),
                    )
                    .into_any_element()
            }
            RowKind::BodyLabel => {
                let label: SharedString =
                    match entry.body.as_ref().and_then(|tree| tree.filtered.get(&0)) {
                        Some(filtered) => format!(
                            "{} · {} shown",
                            entry.body_label,
                            thousands(filtered.items.len())
                        )
                        .into(),
                        None => entry.body_label.clone(),
                    };
                el.child(indent(1))
                    .child(chevron_space())
                    .child(section_label("BODY"))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(UI_FONT)
                            .text_color(rgb(palette::FAINT))
                            .child(label),
                    )
                    .into_any_element()
            }
            RowKind::Node(node) => {
                self.render_node(el, entry_ix, entry, node as usize, depth, cx)
            }
            RowKind::Line { node, line } => {
                let Some(tree) = &entry.body else {
                    return el.into_any_element();
                };
                let Value::Text(text) = &tree.nodes[node as usize].value else {
                    return el.into_any_element();
                };
                let color = if entry.body_is_text && node == 0 {
                    palette::TEXT
                } else {
                    palette::STRING
                };
                let line = single_line(&text.text[text.lines[line as usize].clone()]);
                el.child(indent(depth + 2))
                    .child(chevron_space())
                    .child(content().child(text_cell(highlighted(line, filter), color)))
                    .into_any_element()
            }
            RowKind::Stopped(_) => el
                .child(indent(depth + 2))
                .child(chevron_space())
                .child(
                    content().font_family(UI_FONT).child(
                        div().flex_none().text_color(rgb(palette::FAINT)).child(format!(
                            "Search stopped after {} matches; later items are hidden",
                            thousands(REVEAL_LIMIT)
                        )),
                    ),
                )
                .into_any_element(),
            RowKind::More(node) => {
                let node_ix = node as usize;
                let Some(tree) = &entry.body else {
                    return el.into_any_element();
                };
                let node = &tree.nodes[node_ix];
                let total = node.total();
                let shown = tree.shown(node_ix);
                let next = PAGE.min(total - shown);
                let unit = if matches!(node.value, Value::Text(_)) { "lines" } else { "items" };
                let mut buttons = content()
                    .gap_2()
                    .font_family(UI_FONT)
                    .child(
                        div()
                            .flex_none()
                            .text_color(rgb(palette::FAINT))
                            .child(format!(
                                "Showing {} of {} {unit}",
                                thousands(shown),
                                thousands(total)
                            )),
                    )
                    .child(pill(("next", ix), format!("Show next {}", thousands(next))).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.show_more(entry_ix, node_ix, false, cx)
                        }),
                    ));
                if total - shown > PAGE {
                    buttons = buttons.child(
                        pill(("all", ix), format!("Show all {}", thousands(total))).on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.show_more(entry_ix, node_ix, true, cx)
                            }),
                        ),
                    );
                }
                el.child(indent(depth + 2))
                    .child(chevron_space())
                    .child(buttons)
                    .into_any_element()
            }
        }
    }

    fn render_summary(
        &self,
        el: Stateful<Div>,
        entry_ix: usize,
        entry: &EntryView,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let preview = if entry.preview.is_empty() {
            div().text_color(rgb(palette::FAINT)).child("no body")
        } else {
            div()
                .font_family(MONO)
                .text_color(rgb(palette::MUTED))
                .child(highlighted(entry.preview.clone(), &self.filter))
        };
        el.px_3()
            .gap_2()
            .bg(rgb(if entry.is_open() { palette::PANEL_OPEN } else { palette::PANEL }))
            .text_xs()
            .cursor_pointer()
            .hover(|s| s.bg(rgb(palette::HOVER)))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_entry(entry_ix, cx)))
            .child(chevron(entry.is_open()))
            .child(method_badge(&entry.method))
            .child(
                div()
                    .flex_none()
                    .max_w(px(320.))
                    .truncate()
                    .font_family(MONO)
                    .text_color(rgb(palette::TEXT))
                    .child(highlighted(entry.target.clone(), &self.filter)),
            )
            .child(preview.flex_1().min_w_0().truncate())
            .child(
                div()
                    .flex_none()
                    .text_color(rgb(palette::FAINT))
                    .child(entry.size.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .text_color(rgb(palette::MUTED))
                    .child(highlighted(entry.time.clone(), &self.filter)),
            )
    }

    fn render_node(
        &self,
        el: Stateful<Div>,
        entry_ix: usize,
        entry: &EntryView,
        node_ix: usize,
        depth: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(tree) = &entry.body else {
            return el.into_any_element();
        };
        let node = &tree.nodes[node_ix];
        let expandable = node.total() > 0;
        let open = tree.is_open(node_ix);
        let filter = self.filter.as_str();

        let mut row = content();
        match &node.key {
            Key::Root => {}
            Key::Index(i) => {
                row = row.child(
                    div()
                        .flex_none()
                        .text_color(rgb(palette::FAINT))
                        .child(format!("{i}:")),
                )
            }
            Key::Name(name) => {
                row = row.child(
                    div()
                        .flex_none()
                        .flex()
                        .child(div().text_color(rgb(palette::KEY)).child(highlighted(name.clone(), filter)))
                        .child(div().text_color(rgb(palette::FAINT)).child(":")),
                )
            }
        }
        row = match &node.value {
            Value::Null => row.child(text_cell(highlighted("null", filter), palette::NULL)),
            Value::Bool(b) => {
                row.child(text_cell(highlighted(b.to_string(), filter), palette::BOOL))
            }
            Value::Number(n) => row.child(text_cell(highlighted(n.clone(), filter), palette::NUMBER)),
            Value::Str(s) => row.child(text_cell(
                highlighted(format!("\"{}\"", single_line(s)), filter),
                palette::STRING,
            )),
            Value::Text(text) if open => row.child(text_cell(
                format!("{} · {}", node.value.describe(), count(text.lines.len(), "line", "lines")),
                palette::FAINT,
            )),
            Value::Text(text) => {
                let mut out = String::new();
                push_quoted(&mut out, &text.text, PREVIEW_CHARS);
                row.child(text_cell(highlighted(out, filter), palette::STRING))
                    .child(badge(count(text.chars, "char", "chars")))
            }
            Value::Array(_) | Value::Object(_) if !expandable => row.child(text_cell(
                if matches!(node.value, Value::Array(_)) { "[]" } else { "{}" },
                palette::FAINT,
            )),
            Value::Array(_) if open => {
                row.child(text_cell(format!("array · {}", tree.items_label(node_ix)), palette::FAINT))
            }
            Value::Object(_) if open => row.child(text_cell(node.value.describe(), palette::FAINT)),
            Value::Array(children) | Value::Object(children) => {
                let unit = if matches!(node.value, Value::Array(_)) {
                    tree.items_label(node_ix)
                } else {
                    count(children.len(), "key", "keys")
                };
                let mut out = String::new();
                preview(tree, node_ix, &mut out, PREVIEW_CHARS);
                row.child(badge(unit)).child(text_cell(highlighted(out, filter), palette::MUTED))
            }
        };

        let mut el = el.child(indent(depth + 2));
        if expandable {
            el = el
                .cursor_pointer()
                .hover(|s| s.bg(rgb(palette::HOVER)))
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_node(entry_ix, node_ix, cx)))
                .child(chevron(open));
        } else {
            el = el.child(chevron_space());
        }
        el.child(row).into_any_element()
    }
}

/// Indentation for tree rows, with a guide line under each open parent's chevron. The first
/// level sits under the request's own chevron and has no guide.
fn indent(levels: usize) -> Div {
    div().flex_none().h_full().flex().children((0..levels).map(|level| {
        let unit = div().flex_none().w(INDENT).h_full().flex().justify_center();
        if level == 0 {
            unit
        } else {
            unit.child(div().w(px(1.)).h_full().bg(rgb(palette::GUIDE)))
        }
    }))
}

fn chevron(expanded: bool) -> Div {
    div()
        .flex_none()
        .size(INDENT)
        .rounded_sm()
        .flex()
        .items_center()
        .justify_center()
        .group_hover("row", |s| s.bg(rgb(palette::CHEVRON_HOVER)))
        .child(
            svg()
                .path(if expanded { CHEVRON_DOWN } else { CHEVRON_RIGHT })
                .size(px(12.))
                .text_color(rgb(palette::MUTED)),
        )
}

fn chevron_space() -> Div {
    div().flex_none().w(INDENT)
}

/// The text part of a detail row, after its indentation and chevron.
fn content() -> Div {
    div()
        .flex_1()
        .min_w_0()
        .h_full()
        .ml_1()
        .flex()
        .items_center()
        .gap_1()
        .overflow_hidden()
}

fn text_cell(text: impl IntoElement, color: u32) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .truncate()
        .text_color(rgb(color))
        .child(text)
}

fn section_label(label: &'static str) -> Div {
    div()
        .flex_none()
        .ml_1()
        .mr_2()
        .font_family(UI_FONT)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(palette::MUTED))
        .child(label)
}

fn badge(label: impl Into<SharedString>) -> Div {
    div()
        .flex_none()
        .px_1p5()
        .rounded_md()
        .bg(rgb(palette::BADGE))
        .font_family(UI_FONT)
        .text_xs()
        .text_color(rgb(palette::MUTED))
        .child(label.into())
}

fn pill(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .px_2()
        .rounded_md()
        .border_1()
        .border_color(rgb(palette::BORDER))
        .bg(rgb(palette::PANEL))
        .text_color(rgb(palette::ACCENT))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(palette::HOVER)).border_color(rgb(palette::BORDER_STRONG)))
        .child(label.into())
}

fn toolbar_button(id: &'static str, label: &'static str, enabled: bool) -> Stateful<Div> {
    let button = div()
        .id(id)
        .flex_none()
        .px_2p5()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(rgb(palette::BORDER))
        .text_xs()
        .child(label);
    if enabled {
        button
            .bg(rgb(palette::PANEL))
            .text_color(rgb(palette::TEXT))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(palette::HOVER)).border_color(rgb(palette::BORDER_STRONG)))
    } else {
        button.text_color(rgb(palette::FAINT))
    }
}

fn method_badge(method: &SharedString) -> Div {
    let (fg, bg) = match method.as_ref() {
        "GET" => (0x0969da, 0xddf4ff),
        "POST" => (0x1a7f37, 0xdafbe1),
        "PUT" | "PATCH" => (0x9a6700, 0xfff8c5),
        "DELETE" => (0xcf222e, 0xffebe9),
        _ => (0x57606a, 0xeaeef2),
    };
    div()
        .flex_none()
        .px_1p5()
        .rounded_md()
        .bg(rgb(bg))
        .text_color(rgb(fg))
        .font_weight(FontWeight::SEMIBOLD)
        .child(method.clone())
}

impl Render for LogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let scroll = self.scroll_handle();
        let body = if self.entries.is_empty() {
            placeholder("Waiting for zap() messages…", self.address.clone())
        } else if self.rows.is_empty() {
            let text = self.filter_input.read(cx).text();
            placeholder(
                format!("No requests match “{text}”"),
                "Press Esc to clear the filter",
            )
        } else {
            uniform_list(
                "rows",
                self.rows.len(),
                cx.processor(|this, range: Range<usize>, _window, cx| {
                    range.map(|ix| this.render_row(ix, cx)).collect::<Vec<_>>()
                }),
            )
            .track_scroll(self.scroll.clone())
            .flex_1()
            .min_w_0()
            .h_full()
            .p(LIST_PADDING)
            .into_any_element()
        };

        div()
            .id("log-window")
            .key_context("LogView")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::focus_filter))
            .on_action(cx.listener(Self::clear_filter))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(palette::PAGE))
            .text_color(rgb(palette::TEXT))
            .on_mouse_move(cx.listener(|this, event: &gpui::MouseMoveEvent, _, cx| {
                if let Some((start_y, start_offset)) = this.drag {
                    if !event.dragging() {
                        this.drag = None;
                        return;
                    }
                    let scroll = this.scroll_handle();
                    let max = scroll.max_offset().height;
                    let height = scroll.bounds().size.height;
                    if let Some((_, thumb_height)) = thumb_geometry(height, max, start_offset) {
                        let travel = height - thumb_height;
                        if travel > px(0.) {
                            let offset = (start_offset
                                - max * ((event.position.y - start_y) / travel))
                                .clamp(-max, px(0.));
                            scroll.set_offset(point(scroll.offset().x, offset));
                            cx.notify();
                        }
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.drag = None),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.drag = None),
            )
            .child(self.render_toolbar(window, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(body)
                    // Without the list, the scroll handle is stale: show no scrollbar.
                    .children((!self.rows.is_empty()).then(|| {
                        div()
                            .id("scrollbar")
                            .flex_none()
                            .w(px(14.))
                            .h_full()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, event: &gpui::MouseDownEvent, _, cx| {
                                    let scroll = this.scroll_handle();
                                    let bounds = scroll.bounds();
                                    let max = scroll.max_offset().height;
                                    let offset = scroll.offset().y;
                                    if let Some((top, thumb_height)) =
                                        thumb_geometry(bounds.size.height, max, offset)
                                    {
                                        let y = event.position.y - bounds.origin.y;
                                        let travel = bounds.size.height - thumb_height;
                                        // Clicking the track moves the thumb; dragging it preserves the grab point.
                                        let offset = if (y < top || y > top + thumb_height)
                                            && travel > px(0.)
                                        {
                                            -max * ((y - thumb_height / 2.) / travel).clamp(0., 1.)
                                        } else {
                                            offset
                                        };
                                        scroll.set_offset(point(scroll.offset().x, offset));
                                        this.drag = Some((event.position.y, offset));
                                        cx.notify();
                                    }
                                }),
                            )
                            .child(
                                canvas(
                                    |_, _, _| (),
                                    move |bounds, _, window, _| {
                                        // Read the handle after layout, so new logs and resizes update the thumb.
                                        if let Some((top, height)) = thumb_geometry(
                                            bounds.size.height,
                                            scroll.max_offset().height,
                                            scroll.offset().y,
                                        ) {
                                            window.paint_quad(
                                                fill(
                                                    Bounds::new(
                                                        bounds.origin + point(px(3.), top),
                                                        size(bounds.size.width - px(6.), height),
                                                    ),
                                                    rgb(palette::THUMB),
                                                )
                                                .corner_radii(px(4.)),
                                            );
                                        }
                                    },
                                )
                                .size_full(),
                            )
                    }))
            )
    }
}

/// The centred message shown instead of an empty list.
fn placeholder(title: impl Into<SharedString>, detail: impl Into<SharedString>) -> AnyElement {
    div()
        .flex_1()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_1()
        .child(
            div()
                .text_sm()
                .text_color(rgb(palette::MUTED))
                .child(title.into()),
        )
        .child(
            div()
                .text_xs()
                .text_color(rgb(palette::FAINT))
                .child(detail.into()),
        )
        .into_any_element()
}

pub(crate) fn run(receiver: Receiver<LogEntry>, address: String) {
    Application::new().with_assets(Assets).run(move |cx: &mut App| {
        text_input::bind_keys(cx);
        cx.bind_keys([
            KeyBinding::new("secondary-f", FocusFilter, None),
            KeyBinding::new("escape", ClearFilter, None),
        ]);
        let bounds = Bounds::centered(None, size(px(1000.), px(700.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("catchzap".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| cx.new(|cx| LogView::new(receiver, address.into(), window, cx)),
        )
        .expect("could not open the catchzap window");
        cx.activate(true);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json_entry(body: &str) -> EntryView {
        EntryView::new(LogEntry::new(SystemTime::now(), "peer", "POST /zap HTTP/1.1", &[], body.as_bytes()))
    }

    fn kinds(rows: &[Row]) -> Vec<RowKind> {
        rows.iter().map(|row| row.kind).collect()
    }

    #[test]
    fn scrollbar_thumb_tracks_scroll_and_clamps_to_the_track() {
        assert_eq!(thumb_geometry(px(100.), px(0.), px(0.)), None);
        assert_eq!(thumb_geometry(px(0.), px(100.), px(0.)), None);
        assert_eq!(
            thumb_geometry(px(100.), px(100.), px(0.)),
            Some((px(0.), px(50.)))
        );
        assert_eq!(
            thumb_geometry(px(100.), px(100.), px(-100.)),
            Some((px(50.), px(50.)))
        );
        assert_eq!(
            thumb_geometry(px(100.), px(1000.), px(-2000.)),
            Some((px(76.), px(24.)))
        );
    }

    #[test]
    fn newest_entry_is_listed_first() {
        let entries = vec![json_entry("1"), json_entry("2"), json_entry("3")];
        let order: Vec<u32> = build_rows(&entries).iter().map(|row| row.entry).collect();
        assert_eq!(order, vec![2, 1, 0]);
    }

    #[test]
    fn entries_are_ordered_by_arrival_even_when_processed_late() {
        let start = SystemTime::now();
        let at = |secs, body: &str| {
            let received = start + std::time::Duration::from_secs(secs);
            EntryView::new(LogEntry::new(received, "peer", "POST /", &[], body.as_bytes()))
        };
        let (mut entries, mut rows) = (Vec::new(), Vec::new());
        assert_eq!(insert_entry(&mut entries, &mut rows, at(1, "1")), Some(0));
        entries[0].expanded = true;
        rows = build_rows(&entries);
        assert_eq!(insert_entry(&mut entries, &mut rows, at(3, "3")), Some(0));
        // Sent before "3" but finished after it: listed below "3", above the expanded "1".
        assert_eq!(insert_entry(&mut entries, &mut rows, at(2, "2")), Some(1));

        assert_eq!(rows, build_rows(&entries));
        let previews: Vec<&str> = entries.iter().map(|e| e.preview.as_ref()).collect();
        assert_eq!(previews, vec!["1", "2", "3"]);
        assert_eq!(rows[0].entry, 2);
        assert_eq!(rows[1].entry, 1);
        assert_eq!(rows[2].entry, 0);
    }

    #[test]
    fn filter_matches_request_line_headers_and_body_ignoring_case() {
        let entry = EntryView::new(LogEntry::new(
            SystemTime::now(),
            "peer",
            "POST /zap HTTP/1.1",
            &[("X-Trace".into(), "Abc123".into())],
            br#"{"user":"Ada Lovelace"}"#,
        ));
        assert!(entry.matches(""));
        assert!(entry.matches("/zap"));
        assert!(entry.matches("abc123"));
        assert!(entry.matches("ada lovelace"));
        assert!(entry.matches("\"user\": \"ada"));
        assert!(!entry.matches("grace"));
    }

    #[test]
    fn hidden_entries_have_no_rows() {
        let mut entries = vec![json_entry(r#"{"a":1}"#), json_entry(r#"{"b":2}"#), json_entry(r#"{"a":3}"#)];
        for entry in &mut entries {
            entry.visible = entry.matches("\"a\"");
            entry.expanded = true;
        }
        let rows = build_rows(&entries);
        let summaries: Vec<u32> = rows
            .iter()
            .filter(|row| row.kind == RowKind::Summary)
            .map(|row| row.entry)
            .collect();
        assert_eq!(summaries, vec![2, 0]);
        assert!(rows.iter().all(|row| row.entry != 1));
    }

    #[test]
    fn hidden_entries_are_stored_without_adding_rows() {
        let start = SystemTime::now();
        let at = |secs, body: &str, visible| {
            let received = start + std::time::Duration::from_secs(secs);
            let mut entry = EntryView::new(LogEntry::new(received, "peer", "POST /", &[], body.as_bytes()));
            entry.visible = visible;
            entry
        };
        let (mut entries, mut rows) = (Vec::new(), Vec::new());
        assert_eq!(insert_entry(&mut entries, &mut rows, at(1, "1", true)), Some(0));
        assert_eq!(insert_entry(&mut entries, &mut rows, at(4, "4", false)), None);
        assert_eq!(insert_entry(&mut entries, &mut rows, at(3, "3", true)), Some(0));
        // Hidden and inserted before a visible entry: the rows still point at the right entries.
        assert_eq!(insert_entry(&mut entries, &mut rows, at(2, "2", false)), None);

        assert_eq!(entries.len(), 4);
        assert_eq!(rows, build_rows(&entries));
        let shown: Vec<&str> = rows.iter().map(|row| entries[row.entry as usize].preview.as_ref()).collect();
        assert_eq!(shown, vec!["3", "1"]);
    }

    fn summaries(rows: &[Row]) -> Vec<u32> {
        rows.iter().filter(|row| row.kind == RowKind::Summary).map(|row| row.entry).collect()
    }

    #[test]
    fn filter_opens_the_path_to_nested_matches_and_closing_restores_the_view() {
        // The items (nodes 2 to 31) start folded, so "word" is out of sight.
        let mut items: Vec<serde_json::Value> = (0..30).map(|i| serde_json::json!({ "n": i })).collect();
        items[7] = serde_json::json!({ "inner": { "word": "Needle" } });
        let mut entry = json_entry(&serde_json::json!({ "items": items }).to_string());
        let before = build_rows(std::slice::from_ref(&entry));
        assert_eq!(before.len(), 1);

        entry.reveal("needle");
        assert!(entry.is_open());
        assert!(!entry.headers_open());
        let rows = build_rows(std::slice::from_ref(&entry));
        let tree = entry.body.as_ref().unwrap();
        let word = tree
            .nodes
            .iter()
            .position(|node| matches!(&node.key, Key::Name(name) if name.as_ref() == "word"))
            .unwrap();
        assert!(rows.iter().any(|row| row.kind == RowKind::Node(word as u32)));
        // The path down to the match opens, and the array lists only the matching item.
        assert!(tree.is_open(2 + 7));
        assert!(rows.iter().any(|row| row.kind == RowKind::Node(2 + 7)));
        assert!(!rows.iter().any(|row| matches!(row.kind, RowKind::Node(2) | RowKind::Node(10))));
        assert_eq!(tree.items_label(1), "1 of 30 items");

        entry.reveal("");
        assert!(!entry.is_open());
        let tree = entry.body.as_ref().unwrap();
        assert!(tree.revealed.is_empty() && tree.filtered.is_empty());
        assert_eq!(build_rows(std::slice::from_ref(&entry)), before);
    }

    /// The kinds of the rows below an entry's BODY label.
    fn body_kinds(entry: &EntryView) -> Vec<RowKind> {
        let rows = build_rows(std::slice::from_ref(entry));
        let body = rows.iter().position(|row| row.kind == RowKind::BodyLabel).unwrap();
        kinds(&rows[body + 1..])
    }

    #[test]
    fn arrays_list_only_their_matching_items_unpaged() {
        let mut values: Vec<String> = (0..250).map(|i| format!("v{i}")).collect();
        values[230] = "needle".into();
        let mut entry = json_entry(&serde_json::to_string(&values).unwrap());
        entry.expanded = true;

        entry.reveal("needle");
        assert_eq!(body_kinds(&entry), vec![RowKind::Node(231)]);
        let tree = entry.body.as_ref().unwrap();
        // The item keeps its place in the array.
        assert!(matches!(tree.nodes[231].key, Key::Index(230)));

        entry.reveal("");
        let rows = body_kinds(&entry);
        assert_eq!(rows.len(), PAGE + 1);
        assert_eq!(rows.last(), Some(&RowKind::More(0)));
    }

    #[test]
    fn arrays_without_matching_items_stay_whole() {
        let body = r#"[{"name":"Ada","tags":["math","poetry"]},{"name":"Bob","tags":["x"]}]"#;
        let mut entry = json_entry(body);
        entry.expanded = true;
        entry.reveal("ada");
        let tree = entry.body.as_ref().unwrap();
        assert_eq!(tree.filtered[&0].items, vec![1]);
        let Value::Object(ada) = &tree.nodes[1].value else {
            panic!("item 0 should be an object");
        };
        let tags = ada
            .clone()
            .find(|&n| matches!(&tree.nodes[n].key, Key::Name(k) if k.as_ref() == "tags"))
            .unwrap();
        // Ada's tags hold no match: the list stays whole, and folded as it was.
        assert!(!tree.filtered.contains_key(&tags));
        assert!(!tree.is_open(tags));
        assert!(tree.is_open(1));

        // A key that matches leaves its array whole.
        let mut entry = json_entry(r#"{"needles":[1,2,3]}"#);
        entry.reveal("needle");
        assert!(entry.body.as_ref().unwrap().filtered.is_empty());
        assert_eq!(body_kinds(&entry).len(), 4);
    }

    #[test]
    fn nested_arrays_are_narrowed_too() {
        let mut entry = json_entry(r#"[["a1","b1"],["b2"]]"#);
        entry.reveal("a1");
        let tree = entry.body.as_ref().unwrap();
        assert_eq!(tree.filtered[&0].items, vec![1]);
        let inner = &tree.filtered[&1];
        assert_eq!(inner.items.len(), 1);
        assert!(matches!(&tree.nodes[inner.items[0]].value, Value::Str(s) if s.as_ref() == "a1"));
        assert_eq!(body_kinds(&entry), vec![RowKind::Node(1), RowKind::Node(inner.items[0] as u32)]);
    }

    #[test]
    fn a_narrowed_array_stays_narrowed_when_toggled() {
        let mut entry = json_entry(r#"{"list":[{"v":"x"},{"v":"needle"},{"v":"y"}]}"#);
        entry.reveal("needle");
        let narrowed = body_kinds(&entry);
        let tree = entry.body.as_mut().unwrap();
        tree.toggle(1);
        assert!(!tree.is_open(1));
        tree.toggle(1);
        assert_eq!(body_kinds(&entry), narrowed);
        assert!(!narrowed.iter().any(|kind| matches!(kind, RowKind::More(_))));
    }

    #[test]
    fn filter_opens_long_strings_and_headers_with_matches() {
        let long = format!("{}needle", "word ".repeat(1000));
        let mut entry = EntryView::new(LogEntry::new(
            SystemTime::now(),
            "peer",
            "POST /zap HTTP/1.1",
            &[("X-Trace".into(), "Abc123".into())],
            serde_json::json!({ "s": long }).to_string().as_bytes(),
        ));
        entry.reveal("needle");
        let tree = entry.body.as_ref().unwrap();
        assert!(tree.is_open(1));
        let Value::Text(text) = &tree.nodes[1].value else {
            panic!("long string should be a Text node");
        };
        assert_eq!(tree.shown(1), text.lines.len());
        assert!(!entry.headers_open());

        entry.reveal("abc");
        assert!(entry.is_open() && entry.headers_open());
        // Already visible in the summary: the target does not open the headers.
        entry.reveal("/zap");
        assert!(!entry.is_open() && !entry.headers_open());
    }

    #[test]
    fn toggling_what_the_filter_opened_closes_it() {
        let mut entry = json_entry(&serde_json::json!({ "a": { "b": "needle" } }).to_string());
        entry.body.as_mut().unwrap().nodes[1].expanded = false;
        entry.reveal("needle");
        let tree = entry.body.as_mut().unwrap();
        assert!(tree.is_open(1));
        tree.toggle(1);
        assert!(!tree.is_open(1));
        tree.toggle(1);
        assert!(tree.is_open(1));

        assert!(entry.is_open());
        entry.toggle();
        assert!(!entry.is_open());
        entry.reveal("needle");
        entry.set_expanded(false);
        assert!(!entry.is_open());

        let mut entry = json_entry(r#"{"x":"a","y":"needle"}"#);
        entry.reveal("needle");
        entry.toggle_headers();
        assert!(entry.headers_open());
        entry.toggle_headers();
        assert!(!entry.headers_open());
    }

    #[test]
    fn show_more_continues_from_what_the_filter_shows() {
        // Objects are not narrowed, only paged far enough.
        let mut map = serde_json::Map::new();
        for i in 0..450 {
            map.insert(format!("k{i:03}"), (if i == 230 { "needle" } else { "v" }).into());
        }
        let mut entry = json_entry(&serde_json::Value::Object(map).to_string());
        entry.reveal("needle");
        let tree = entry.body.as_mut().unwrap();
        assert_eq!(tree.shown(0), 300);
        tree.show_more(0, false);
        assert_eq!(tree.shown(0), 400);
        // Pages the user asked for stay after the filter is cleared.
        entry.reveal("");
        assert_eq!(entry.body.as_ref().unwrap().shown(0), 400);
    }

    #[test]
    fn reveal_stops_after_the_limit() {
        let values = vec![vec!["x"]; REVEAL_LIMIT + 50];
        let mut entry = json_entry(&serde_json::to_string(&values).unwrap());
        entry.reveal("x");
        let tree = entry.body.as_ref().unwrap();
        assert_eq!(tree.revealed.get(&0), Some(&REVEAL_LIMIT));
        assert_eq!(tree.revealed.len(), REVEAL_LIMIT + 1);
        let root = &tree.filtered[&0];
        assert_eq!(root.items.len(), REVEAL_LIMIT);
        assert!(!root.complete);
        entry.expanded = true;
        assert_eq!(body_kinds(&entry).last(), Some(&RowKind::Stopped(0)));
    }

    #[test]
    fn an_opened_entry_arriving_on_top_brings_its_rows() {
        let start = SystemTime::now();
        let at = |secs, body: &str| {
            let received = start + std::time::Duration::from_secs(secs);
            let mut entry = EntryView::new(LogEntry::new(received, "peer", "POST /", &[], body.as_bytes()));
            entry.reveal("needle");
            entry
        };
        let (mut entries, mut rows) = (Vec::new(), Vec::new());
        assert_eq!(insert_entry(&mut entries, &mut rows, at(1, r#"{"x":1}"#)), Some(0));
        assert_eq!(rows.len(), 1);
        assert_eq!(insert_entry(&mut entries, &mut rows, at(2, r#"{"y":"needle"}"#)), Some(0));
        assert!(rows.len() > 2);
        assert_eq!(rows, build_rows(&entries));
        assert_eq!(summaries(&rows), vec![1, 0]);
    }

    #[test]
    fn matches_are_found_ignoring_case_on_character_boundaries() {
        assert_eq!(find_matches("Ada and ADA", "ada"), vec![0..3, 8..11]);
        assert_eq!(find_matches("aaaa", "aa"), vec![0..2, 2..4]);
        assert_eq!(find_matches("ÄBC äbc", "äb"), vec![0..3, 5..8]);
        // "İ" lowercases to two characters; a match inside it covers the whole character.
        assert_eq!(find_matches("xİy", "i"), vec![1..3]);
        assert_eq!(find_matches("xİy", "i\u{307}y"), vec![1..4]);
        assert!(find_matches("abc", "").is_empty());
        assert!(contains_match("Grüße", "GRÜ".to_lowercase().as_str()));
        assert!(!contains_match("abc", "abcd"));
    }

    #[test]
    fn expanded_entry_lists_headers_label_and_body() {
        let mut entry = json_entry(r#"{"a":1,"b":[1,2]}"#);
        entry.expanded = true;
        let rows = build_rows(std::slice::from_ref(&entry));
        // The small array below a small root starts open.
        assert_eq!(
            kinds(&rows),
            vec![
                RowKind::Summary,
                RowKind::MetaLabel,
                RowKind::BodyLabel,
                RowKind::Node(1),
                RowKind::Node(2),
                RowKind::Node(3),
                RowKind::Node(4),
            ]
        );
        assert_eq!(rows[5].depth, 1);

        entry.headers_expanded = true;
        let rows = build_rows(std::slice::from_ref(&entry));
        assert_eq!(rows[2].kind, RowKind::Meta(0));
        assert_eq!(rows[3].kind, RowKind::Meta(1));
        assert_eq!(rows[4].kind, RowKind::BodyLabel);
    }

    #[test]
    fn large_arrays_are_paged() {
        let body = serde_json::to_string(&(0..250).collect::<Vec<_>>()).unwrap();
        let mut entry = json_entry(&body);
        entry.expanded = true;
        let nodes = |entry: &EntryView| {
            build_rows(std::slice::from_ref(entry))
                .iter()
                .filter(|row| matches!(row.kind, RowKind::Node(_)))
                .count()
        };
        let last = |entry: &EntryView| *build_rows(std::slice::from_ref(entry)).last().unwrap();

        assert_eq!(nodes(&entry), PAGE);
        assert_eq!(last(&entry).kind, RowKind::More(0));

        entry.body.as_mut().unwrap().nodes[0].shown += PAGE;
        assert_eq!(nodes(&entry), 2 * PAGE);

        entry.body.as_mut().unwrap().nodes[0].shown = 250;
        assert_eq!(nodes(&entry), 250);
        assert_eq!(last(&entry).kind, RowKind::Node(250));
    }

    #[test]
    fn containers_below_a_large_root_start_collapsed() {
        let body = serde_json::to_string(&vec![vec![1, 2]; 30]).unwrap();
        let tree = Tree::from_json(serde_json::from_str(&body).unwrap());
        assert!(tree.nodes[0].expanded);
        assert!(!tree.nodes[1].expanded);
    }

    #[test]
    fn long_strings_collapse_and_wrap_into_paged_lines() {
        let long = "word ".repeat(10_000);
        let mut entry = json_entry(&serde_json::json!({ "s": long }).to_string());
        entry.expanded = true;
        let tree = entry.body.as_ref().unwrap();
        let Value::Text(text) = &tree.nodes[1].value else {
            panic!("long string should be a Text node");
        };
        assert!(text.lines.len() > PAGE);
        assert!(!tree.nodes[1].expanded);
        assert_eq!(build_rows(std::slice::from_ref(&entry)).len(), 4);

        entry.body.as_mut().unwrap().nodes[1].expanded = true;
        let rows = build_rows(std::slice::from_ref(&entry));
        assert_eq!(rows.len(), 4 + PAGE + 1);
        assert_eq!(rows.last().unwrap().kind, RowKind::More(1));
    }

    #[test]
    fn text_bodies_are_listed_by_line() {
        let mut entry =
            EntryView::new(LogEntry::new(SystemTime::now(), "peer", "POST /", &[], b"first\r\nsecond\n"));
        entry.expanded = true;
        assert!(entry.body_is_text);
        let rows = build_rows(std::slice::from_ref(&entry));
        assert_eq!(
            kinds(&rows[2..]),
            vec![
                RowKind::BodyLabel,
                RowKind::Line { node: 0, line: 0 },
                RowKind::Line { node: 0, line: 1 },
            ]
        );
    }

    #[test]
    fn wrap_lines_breaks_at_newlines_and_spaces() {
        let text = "aaa bbb ccc\r\n\nüüüüü";
        let lines: Vec<&str> = wrap_lines(text, 8).into_iter().map(|r| &text[r]).collect();
        assert_eq!(lines, vec!["aaa bbb ", "ccc", "", "üüüüü"]);

        let unbroken = "x".repeat(25);
        assert_eq!(wrap_lines(&unbroken, 10).len(), 3);
        assert_eq!(wrap_lines("one\n", 10), vec![0..3]);
    }

    #[test]
    fn preview_is_bounded_for_huge_values() {
        let body = serde_json::to_string(&(0..100_000).collect::<Vec<_>>()).unwrap();
        let entry = json_entry(&body);
        assert!(entry.preview.len() < PREVIEW_CHARS + 16);
        assert!(entry.preview.starts_with("[0, 1, 2"));
        assert!(entry.preview.ends_with("…]"));
        assert_eq!(entry.body_label.as_ref(), "JSON array · 100,000 items · 575.1 KB");
    }

    #[test]
    fn numbers_and_sizes_are_formatted() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1_234_567), "1,234,567");
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(2048), "2.0 KB");
        assert_eq!(single_line("a\tb\nc\u{7}"), "a    b↵c ");
    }
}
