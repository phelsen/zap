//! The catchzap window: the newest request on top, each one expandable into its headers and a
//! JSON tree. The view is a flat list of fixed-height rows rendered through `uniform_list`, so
//! only the visible rows are laid out, and large arrays, objects and strings are paged.

use std::borrow::Cow;
use std::ops::Range;
use std::time::SystemTime;

use async_channel::Receiver;
use gpui::{
    AnyElement, App, Application, AssetSource, Bounds, Context, Div, ElementId, FontWeight,
    MouseButton, Pixels, ScrollHandle, SharedString, Stateful, TitlebarOptions,
    UniformListScrollHandle, Window, WindowBounds, WindowOptions, canvas, div, fill, point,
    prelude::*, px, rgb, size, svg, uniform_list,
};

use crate::{Body, LogEntry};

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
const MONO: &str = "Menlo";
const UI_FONT: &str = ".SystemUIFont";

const CHEVRON_RIGHT: &str = "icons/chevron-right.svg";
const CHEVRON_DOWN: &str = "icons/chevron-down.svg";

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
}

/// Serves the chevron icons from the binary, so the app needs no asset directory.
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
        Self { nodes }
    }

    fn from_text(text: String) -> Self {
        let mut root = Node::new(Key::Root);
        root.value = Value::Text(Box::new(LongText::new(text)));
        root.expanded = true;
        Self { nodes: vec![root] }
    }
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
}

impl EntryView {
    fn new(entry: LogEntry) -> Self {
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
        }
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
}

/// Flattens the expanded parts of all entries into rows, newest entry first.
fn build_rows(entries: &[EntryView]) -> Vec<Row> {
    let mut rows = Vec::new();
    for (index, entry) in entries.iter().enumerate().rev() {
        let entry_ix = index as u32;
        let row = |kind| Row { entry: entry_ix, depth: 0, kind };
        rows.push(row(RowKind::Summary));
        if !entry.expanded {
            continue;
        }
        rows.push(row(RowKind::MetaLabel));
        if entry.headers_expanded {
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
    let parent = &tree.nodes[node];
    let shown = parent.shown.min(parent.total());
    let row = |kind| Row { entry, depth, kind };
    match &parent.value {
        Value::Array(children) | Value::Object(children) => {
            for child in children.start..children.start + shown {
                rows.push(row(RowKind::Node(child as u32)));
                if tree.nodes[child].expanded {
                    push_children(tree, child, depth + 1, entry, rows);
                }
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

struct LogView {
    address: SharedString,
    entries: Vec<EntryView>,
    rows: Vec<Row>,
    scroll: UniformListScrollHandle,
    drag: Option<(Pixels, Pixels)>,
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
    fn new(receiver: Receiver<LogEntry>, address: SharedString, cx: &mut Context<Self>) -> Self {
        // Build each entry's tree on a background thread, then update the view on GPUI's main
        // thread. Awaiting each build in turn keeps the arrival order.
        cx.spawn(async move |view, cx| {
            while let Ok(entry) = receiver.recv().await {
                let entry = cx
                    .background_executor()
                    .spawn(async move { EntryView::new(entry) })
                    .await;
                if view.update(cx, |view, cx| view.push_entry(entry, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        cx.on_release(|_, cx| cx.quit()).detach();
        Self {
            address,
            entries: Vec::new(),
            rows: Vec::new(),
            scroll: UniformListScrollHandle::new(),
            drag: None,
        }
    }

    fn scroll_handle(&self) -> ScrollHandle {
        self.scroll.0.borrow().base_handle.clone()
    }

    fn push_entry(&mut self, entry: EntryView, cx: &mut Context<Self>) {
        let row_ix = self.insert_entry(entry);
        // At the top, stay there to show it; otherwise keep the rows being read in place.
        let scroll = self.scroll_handle();
        let mut offset = scroll.offset();
        if offset.y < px(0.) && ROW_HEIGHT * row_ix < -offset.y {
            offset.y -= ROW_HEIGHT;
            scroll.set_offset(offset);
        }
        cx.notify();
    }

    /// Adds an entry in arrival order and returns the index of its row. A large body can finish
    /// processing after a later small one, so it may belong before the end.
    fn insert_entry(&mut self, entry: EntryView) -> usize {
        let at = self.entries.partition_point(|e| e.received <= entry.received);
        self.entries.insert(at, entry);
        if at + 1 == self.entries.len() {
            // The newest entry arrives collapsed and goes on top: exactly one new row there.
            self.rows.insert(0, Row { entry: at as u32, depth: 0, kind: RowKind::Summary });
            0
        } else {
            self.rows = build_rows(&self.entries);
            let summary = Row { entry: at as u32, depth: 0, kind: RowKind::Summary };
            self.rows.iter().position(|row| *row == summary).unwrap_or(0)
        }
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
            entry.expanded = !entry.expanded;
            self.rebuild(cx);
        }
    }

    fn toggle_headers(&mut self, entry: usize, cx: &mut Context<Self>) {
        if let Some(entry) = self.entries.get_mut(entry) {
            entry.headers_expanded = !entry.headers_expanded;
            self.rebuild(cx);
        }
    }

    fn node_mut(&mut self, entry: usize, node: usize) -> Option<&mut Node> {
        self.entries.get_mut(entry)?.body.as_mut()?.nodes.get_mut(node)
    }

    fn toggle_node(&mut self, entry: usize, node: usize, cx: &mut Context<Self>) {
        if let Some(node) = self.node_mut(entry, node) {
            node.expanded = !node.expanded;
            self.rebuild(cx);
        }
    }

    fn show_more(&mut self, entry: usize, node: usize, all: bool, cx: &mut Context<Self>) {
        if let Some(node) = self.node_mut(entry, node) {
            let total = node.total();
            node.shown = if all { total } else { (node.shown + PAGE).min(total) };
            self.rebuild(cx);
        }
    }

    /// Opens or closes the request cards only; nested nodes keep their state.
    fn set_all_expanded(&mut self, expanded: bool, cx: &mut Context<Self>) {
        for entry in &mut self.entries {
            entry.expanded = expanded;
        }
        self.rebuild(cx);
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        self.entries.clear();
        self.rows.clear();
        self.scroll_handle().set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let enabled = !self.entries.is_empty();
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
            .child(badge(count(self.entries.len(), "request", "requests")))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(rgb(palette::FAINT))
                    .child(self.address.clone()),
            )
            .child(
                toolbar_button("expand-all", "Expand all", enabled)
                    .on_click(cx.listener(|this, _, _, cx| this.set_all_expanded(true, cx))),
            )
            .child(
                toolbar_button("collapse-all", "Collapse all", enabled)
                    .on_click(cx.listener(|this, _, _, cx| this.set_all_expanded(false, cx))),
            )
            .child(
                toolbar_button("clear", "Clear", enabled)
                    .on_click(cx.listener(|this, _, _, cx| this.clear(cx))),
            )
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
        match row.kind {
            RowKind::Summary => unreachable!(),
            RowKind::MetaLabel => el
                .cursor_pointer()
                .hover(|s| s.bg(rgb(palette::HOVER)))
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_headers(entry_ix, cx)))
                .child(indent(1))
                .child(chevron(entry.headers_expanded))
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
                                    .child(format!("{name}:")),
                            )
                            .child(text_cell(value.clone(), palette::TEXT)),
                    )
                    .into_any_element()
            }
            RowKind::BodyLabel => el
                .child(indent(1))
                .child(chevron_space())
                .child(section_label("BODY"))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(UI_FONT)
                        .text_color(rgb(palette::FAINT))
                        .child(entry.body_label.clone()),
                )
                .into_any_element(),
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
                    .child(content().child(text_cell(line.into(), color)))
                    .into_any_element()
            }
            RowKind::More(node) => {
                let node_ix = node as usize;
                let Some(node) = entry.body.as_ref().map(|tree| &tree.nodes[node_ix]) else {
                    return el.into_any_element();
                };
                let total = node.total();
                let shown = node.shown.min(total);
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
                .child(entry.preview.clone())
        };
        el.px_3()
            .gap_2()
            .bg(rgb(if entry.expanded { palette::PANEL_OPEN } else { palette::PANEL }))
            .text_xs()
            .cursor_pointer()
            .hover(|s| s.bg(rgb(palette::HOVER)))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_entry(entry_ix, cx)))
            .child(chevron(entry.expanded))
            .child(method_badge(&entry.method))
            .child(
                div()
                    .flex_none()
                    .max_w(px(320.))
                    .truncate()
                    .font_family(MONO)
                    .text_color(rgb(palette::TEXT))
                    .child(entry.target.clone()),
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
                    .child(entry.time.clone()),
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
                        .child(div().text_color(rgb(palette::KEY)).child(name.clone()))
                        .child(div().text_color(rgb(palette::FAINT)).child(":")),
                )
            }
        }
        row = match &node.value {
            Value::Null => row.child(text_cell("null".into(), palette::NULL)),
            Value::Bool(b) => row.child(text_cell(b.to_string().into(), palette::BOOL)),
            Value::Number(n) => row.child(text_cell(n.clone(), palette::NUMBER)),
            Value::Str(s) => {
                row.child(text_cell(format!("\"{}\"", single_line(s)).into(), palette::STRING))
            }
            Value::Text(text) if node.expanded => row.child(
                text_cell(
                    format!("{} · {}", node.value.describe(), count(text.lines.len(), "line", "lines"))
                        .into(),
                    palette::FAINT,
                ),
            ),
            Value::Text(text) => {
                let mut out = String::new();
                push_quoted(&mut out, &text.text, PREVIEW_CHARS);
                row.child(text_cell(out.into(), palette::STRING))
                    .child(badge(count(text.chars, "char", "chars")))
            }
            Value::Array(_) | Value::Object(_) if !expandable => row.child(text_cell(
                if matches!(node.value, Value::Array(_)) { "[]" } else { "{}" }.into(),
                palette::FAINT,
            )),
            Value::Array(_) | Value::Object(_) if node.expanded => {
                row.child(text_cell(node.value.describe().into(), palette::FAINT))
            }
            Value::Array(children) | Value::Object(children) => {
                let unit = if matches!(node.value, Value::Array(_)) {
                    count(children.len(), "item", "items")
                } else {
                    count(children.len(), "key", "keys")
                };
                let mut out = String::new();
                preview(tree, node_ix, &mut out, PREVIEW_CHARS);
                row.child(badge(unit)).child(text_cell(out.into(), palette::MUTED))
            }
        };

        let mut el = el.child(indent(depth + 2));
        if expandable {
            el = el
                .cursor_pointer()
                .hover(|s| s.bg(rgb(palette::HOVER)))
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_node(entry_ix, node_ix, cx)))
                .child(chevron(node.expanded));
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

fn text_cell(text: SharedString, color: u32) -> Div {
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
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let scroll = self.scroll_handle();
        let body = if self.entries.is_empty() {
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
                        .child("Waiting for zap() messages…"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(palette::FAINT))
                        .child(self.address.clone()),
                )
                .into_any_element()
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
            .child(self.render_toolbar(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(body)
                    // Without the list, the scroll handle is stale: show no scrollbar.
                    .children((!self.entries.is_empty()).then(|| {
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

pub(crate) fn run(receiver: Receiver<LogEntry>, address: String) {
    Application::new().with_assets(Assets).run(move |cx: &mut App| {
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
            move |_, cx| cx.new(|cx| LogView::new(receiver, address.into(), cx)),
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
        let mut view = LogView {
            address: SharedString::default(),
            entries: Vec::new(),
            rows: Vec::new(),
            scroll: UniformListScrollHandle::new(),
            drag: None,
        };
        assert_eq!(view.insert_entry(at(1, "1")), 0);
        view.entries[0].expanded = true;
        view.rows = build_rows(&view.entries);
        assert_eq!(view.insert_entry(at(3, "3")), 0);
        // Sent before "3" but finished after it: listed below "3", above the expanded "1".
        assert_eq!(view.insert_entry(at(2, "2")), 1);

        assert_eq!(view.rows, build_rows(&view.entries));
        let previews: Vec<&str> = view.entries.iter().map(|e| e.preview.as_ref()).collect();
        assert_eq!(previews, vec!["1", "2", "3"]);
        assert_eq!(view.rows[0].entry, 2);
        assert_eq!(view.rows[1].entry, 1);
        assert_eq!(view.rows[2].entry, 0);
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
