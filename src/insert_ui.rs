//! The Insert menu, the `/` command menu and the table editor entry points.
//!
//! * `run` performs one [`Insert`] at the cursor (used by the header's Insert
//!   menu and by the `/` menu);
//! * typing `/` on an empty line opens a small filterable list under the
//!   caret; Up/Down choose, Enter or Tab insert, Escape closes;
//! * Ctrl+Shift+E edits the table under the cursor, or creates one.

use gettextrs::gettext;
use gtk4::prelude::*;
use gtk4::{gdk, gio, glib};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::blocks::{self, BlockKind};
use crate::insert::{self, Insert};
use crate::markdown_render::MAX_LIVE_BYTES;
use crate::markdown_view::MarkdownView;
use crate::selection_ui::{apply_edit, buffer_text, byte_of, chars_before};
use crate::table_dialog;
use crate::table_edit::Table;

pub fn label(kind: Insert) -> String {
    match kind {
        Insert::Table => gettext("Table"),
        Insert::Code => gettext("Code Block"),
        Insert::Quote => gettext("Quote"),
        Insert::Bullets => gettext("Bulleted List"),
        Insert::Numbered => gettext("Numbered List"),
        Insert::Tasks => gettext("Task List"),
        Insert::Rule => gettext("Divider"),
        Insert::Link => gettext("Link"),
        Insert::Image => gettext("Image"),
        Insert::Footnote => gettext("Footnote"),
        Insert::Emoji => gettext("Emoji"),
    }
}

fn hint(kind: Insert) -> &'static str {
    match kind {
        Insert::Table => "| a | b |",
        Insert::Code => "```",
        Insert::Quote => ">",
        Insert::Bullets => "-",
        Insert::Numbered => "1.",
        Insert::Tasks => "- [ ]",
        Insert::Rule => "---",
        Insert::Link => "[](…)",
        Insert::Image => "![](…)",
        Insert::Footnote => "[^1]",
        Insert::Emoji => "Ctrl+.",
    }
}

/// The model of the header's Insert menu (`win.insert` takes the entry id).
pub fn menu_model() -> gio::Menu {
    let menu = gio::Menu::new();
    let blocks = gio::Menu::new();
    for kind in [
        Insert::Table,
        Insert::Code,
        Insert::Quote,
        Insert::Bullets,
        Insert::Numbered,
        Insert::Tasks,
        Insert::Rule,
    ] {
        blocks.append(
            Some(&label(kind)),
            Some(&format!("win.insert::{}", kind.id())),
        );
    }
    menu.append_section(None, &blocks);
    let inline = gio::Menu::new();
    for kind in [Insert::Link, Insert::Image, Insert::Footnote, Insert::Emoji] {
        inline.append(
            Some(&label(kind)),
            Some(&format!("win.insert::{}", kind.id())),
        );
    }
    menu.append_section(None, &inline);
    menu
}

fn cursor_byte(buffer: &gtksourceview5::Buffer, text: &str) -> usize {
    byte_of(text, buffer.cursor_position())
}

/// Perform one insertion at the cursor / selection.
pub fn run(view: &MarkdownView, buffer: &gtksourceview5::Buffer, kind: Insert) {
    match kind {
        Insert::Table => edit_table(view, buffer),
        Insert::Emoji => {
            view.grab_focus();
            view.emit_by_name::<()>("insert-emoji", &[]);
        }
        Insert::Footnote => {
            let text = buffer_text(buffer);
            let at = cursor_byte(buffer, &text);
            apply_edit(buffer, view, &text, &insert::footnote(&text, at));
        }
        _ => {
            let text = buffer_text(buffer);
            let (a, b) = match buffer.selection_bounds() {
                Some((s, e)) => (byte_of(&text, s.offset()), byte_of(&text, e.offset())),
                None => {
                    let c = cursor_byte(buffer, &text);
                    (c, c)
                }
            };
            apply_edit(buffer, view, &text, &insert::edit(&text, a, b, kind));
        }
    }
}

/// Edit the table under the cursor, or build a new one. Either way the result
/// is one undoable change.
pub fn edit_table(view: &MarkdownView, buffer: &gtksourceview5::Buffer) {
    let text = buffer_text(buffer);
    let at = cursor_byte(buffer, &text);
    let existing = blocks::block_at(&text, at)
        .filter(|b| b.kind == BlockKind::Table)
        .and_then(|b| Table::parse(&text[b.start..b.end]).map(|t| (b, t)));

    let view_w = view.downgrade();
    let buffer_w = buffer.downgrade();
    let parent: gtk4::Widget = view.clone().upcast();
    match existing {
        Some((block, table)) => {
            table_dialog::open(&parent, table, move |table| {
                let (Some(view), Some(buffer)) = (view_w.upgrade(), buffer_w.upgrade()) else {
                    return;
                };
                let text = buffer_text(&buffer);
                if block.end > text.len() {
                    return;
                }
                let md = table.to_markdown();
                let at = md.len();
                let edit = blocks::TextEdit {
                    start: block.start,
                    end: block.end,
                    replacement: md,
                    select: (at, at),
                };
                apply_edit(&buffer, &view, &text, &edit);
            });
        }
        None => {
            table_dialog::open(&parent, Table::blank(2, 3), move |table| {
                let (Some(view), Some(buffer)) = (view_w.upgrade(), buffer_w.upgrade()) else {
                    return;
                };
                let text = buffer_text(&buffer);
                let at = at.min(text.len());
                let md = table.to_markdown();
                let caret = md.len();
                apply_edit(
                    &buffer,
                    &view,
                    &text,
                    &insert::place_block(&text, at, &md, caret),
                );
            });
        }
    }
}

/// Ctrl+V with a spreadsheet or web table on the clipboard turns it into a
/// Markdown table. Returns `true` when it took the paste over; anything that is
/// not a clean grid falls back to the normal paste.
pub fn paste_table(view: &MarkdownView, buffer: &gtksourceview5::Buffer) -> bool {
    let clipboard = view.clipboard();
    let formats = clipboard.formats();
    if !formats.contain_mime_type("text/html")
        || !formats.contain_mime_type("text/plain;charset=utf-8")
    {
        return false;
    }
    let (view_w, buffer_w) = (view.downgrade(), buffer.downgrade());
    clipboard.read_text_async(None::<&gio::Cancellable>, move |res| {
        let (Some(view), Some(buffer)) = (view_w.upgrade(), buffer_w.upgrade()) else {
            return;
        };
        let text = res
            .ok()
            .flatten()
            .map(|t| t.to_string())
            .unwrap_or_default();
        let source = buffer_text(&buffer);
        let at = cursor_byte(&buffer, &source);
        let in_code = blocks::block_at(&source, at).is_some_and(|b| b.kind == BlockKind::Code);
        match Table::from_tsv(&text).filter(|_| !in_code) {
            Some(table) => {
                let md = table.to_markdown();
                let caret = md.len();
                apply_edit(
                    &buffer,
                    &view,
                    &source,
                    &insert::place_block(&source, at, &md, caret),
                );
            }
            None => view.emit_by_name::<()>("paste-clipboard", &[]),
        }
    });
    true
}

// ---------------------------------------------------------------------------
// `/` menu
// ---------------------------------------------------------------------------

const CSS: &str = "
popover.scribe-slash > contents { padding: 4px; min-width: 230px; border-radius: 12px; }
popover.scribe-slash list { background: transparent; }
popover.scribe-slash row {
    border-radius: 8px; padding: 0; margin: 1px 0; min-height: 34px;
    transition: background 120ms ease;
}
popover.scribe-slash row:selected { background: alpha(@accent_bg_color, 0.16); color: inherit; }
popover.scribe-slash row .name { font-weight: 500; }
popover.scribe-slash row .hint { font-family: monospace; font-size: 11px; opacity: 0.55; }
";

struct Slash {
    view: glib::WeakRef<MarkdownView>,
    buffer: glib::WeakRef<gtksourceview5::Buffer>,
    popover: gtk4::Popover,
    list: gtk4::ListBox,
    items: RefCell<Vec<Insert>>,
    generation: Cell<u64>,
}

impl Slash {
    fn visible(&self) -> bool {
        self.popover.is_visible()
    }

    fn hide(&self) {
        if self.visible() {
            self.popover.popdown();
        }
    }

    /// Show, filter or hide the menu for the current cursor position.
    fn refresh(self: &Rc<Self>) {
        let (Some(view), Some(buffer)) = (self.view.upgrade(), self.buffer.upgrade()) else {
            return;
        };
        if !view.is_mapped() || buffer.selection_bounds().is_some() {
            return self.hide();
        }
        let text = buffer_text(&buffer);
        if text.len() > MAX_LIVE_BYTES {
            return self.hide();
        }
        let pos = cursor_byte(&buffer, &text);
        let Some((start, end, query)) = insert::slash_query(&text, pos) else {
            return self.hide();
        };
        // Only while typing at the end of the word, never inside a code block.
        if pos != end || blocks::block_at(&text, start).is_some_and(|b| b.kind == BlockKind::Code) {
            return self.hide();
        }
        let items = insert::matching(&query);
        if items.is_empty() {
            return self.hide();
        }

        while let Some(row) = self.list.first_child() {
            self.list.remove(&row);
        }
        for kind in &items {
            self.list.append(&row_for(*kind));
        }
        *self.items.borrow_mut() = items;
        if let Some(first) = self.list.row_at_index(0) {
            self.list.select_row(Some(&first));
        }

        let iter = buffer.iter_at_offset(buffer.cursor_position());
        let rect = view.iter_location(&iter);
        let (x, y) = view.buffer_to_window_coords(gtk4::TextWindowType::Widget, rect.x(), rect.y());
        self.popover
            .set_pointing_to(Some(&gdk::Rectangle::new(x, y, 1, rect.height())));
        if !self.visible() {
            self.popover.popup();
        }
    }

    fn move_selection(&self, delta: i32) {
        let n = self.items.borrow().len() as i32;
        if n == 0 {
            return;
        }
        let cur = self.list.selected_row().map_or(0, |r| r.index());
        let next = (cur + delta).rem_euclid(n);
        if let Some(row) = self.list.row_at_index(next) {
            self.list.select_row(Some(&row));
        }
    }

    /// Insert the chosen entry: the slash text goes, the block takes its place.
    fn accept(self: &Rc<Self>, index: Option<i32>) {
        let (Some(view), Some(buffer)) = (self.view.upgrade(), self.buffer.upgrade()) else {
            return;
        };
        let idx = index.or_else(|| self.list.selected_row().map(|r| r.index()));
        let Some(kind) = idx.and_then(|i| self.items.borrow().get(i as usize).copied()) else {
            return;
        };
        self.hide();
        let text = buffer_text(&buffer);
        let pos = cursor_byte(&buffer, &text);
        let Some((start, end, _)) = insert::slash_query(&text, pos) else {
            return;
        };
        buffer.begin_user_action();
        let mut from = buffer.iter_at_offset(chars_before(&text, start));
        let mut to = buffer.iter_at_offset(chars_before(&text, end));
        buffer.delete(&mut from, &mut to);
        run(&view, &buffer, kind);
        buffer.end_user_action();
    }
}

fn row_for(kind: Insert) -> gtk4::ListBoxRow {
    let line = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
    line.set_margin_start(10);
    line.set_margin_end(10);
    let name = gtk4::Label::new(Some(&label(kind)));
    name.add_css_class("name");
    name.set_halign(gtk4::Align::Start);
    name.set_hexpand(true);
    let hint = gtk4::Label::new(Some(hint(kind)));
    hint.add_css_class("hint");
    line.append(&name);
    line.append(&hint);
    let row = gtk4::ListBoxRow::new();
    row.set_child(Some(&line));
    row.set_focusable(false);
    row
}

pub fn install(view: &MarkdownView, buffer: &gtksourceview5::Buffer) {
    if let Some(display) = gdk::Display::default() {
        let provider = gtk4::CssProvider::new();
        provider.load_from_string(CSS);
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }

    let list = gtk4::ListBox::new();
    list.set_selection_mode(gtk4::SelectionMode::Single);
    list.set_can_focus(false);
    let popover = gtk4::Popover::new();
    popover.set_child(Some(&list));
    popover.set_parent(view);
    popover.set_has_arrow(false);
    popover.set_autohide(false);
    popover.set_can_focus(false);
    popover.set_position(gtk4::PositionType::Bottom);
    popover.set_halign(gtk4::Align::Start);
    popover.add_css_class("scribe-slash");
    popover.add_css_class("menu");

    let slash = Rc::new(Slash {
        view: view.downgrade(),
        buffer: buffer.downgrade(),
        popover: popover.clone(),
        list: list.clone(),
        items: RefCell::new(Vec::new()),
        generation: Cell::new(0),
    });

    {
        let weak = Rc::downgrade(&slash);
        list.connect_row_activated(move |_, row| {
            if let Some(slash) = weak.upgrade() {
                slash.accept(Some(row.index()));
            }
        });
    }
    {
        let popover = popover.clone();
        view.connect_destroy(move |_| popover.unparent());
    }

    // Re-evaluate after typing, deletions and cursor moves. Deferred, so the
    // popover is never touched in the middle of a buffer change.
    let queue = {
        let weak = Rc::downgrade(&slash);
        move || {
            let Some(slash) = weak.upgrade() else { return };
            let generation = slash.generation.get() + 1;
            slash.generation.set(generation);
            glib::idle_add_local_once(move || {
                if slash.generation.get() == generation {
                    slash.refresh();
                }
            });
        }
    };
    {
        let queue = queue.clone();
        buffer.connect_insert_text(move |_, _, text| {
            // A `/` or any character that continues one; cheap early exit.
            if !text.is_empty() {
                queue();
            }
        });
    }
    {
        let queue = queue.clone();
        buffer.connect_delete_range(move |_, _, _| queue());
    }
    {
        let weak = Rc::downgrade(&slash);
        buffer.connect_mark_set(move |_, _, mark| {
            if mark.name().is_some_and(|n| n == "insert") {
                if let Some(slash) = weak.upgrade() {
                    if slash.visible() {
                        queue();
                    }
                }
            }
        });
    }

    // Navigation keys while the menu is open.
    let keys = gtk4::EventControllerKey::new();
    keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
    {
        // This controller is the owner of the menu state: every other
        // closure holds it weakly, and it only holds weak refs to the view.
        let slash = slash.clone();
        keys.connect_key_pressed(move |_, key, _, _| {
            if !slash.visible() {
                return glib::Propagation::Proceed;
            }
            match key {
                gdk::Key::Down => slash.move_selection(1),
                gdk::Key::Up => slash.move_selection(-1),
                gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::Tab => slash.accept(None),
                gdk::Key::Escape => slash.hide(),
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
    }
    view.add_controller(keys);

    // Ctrl+Shift+E: edit the table here, or make one.
    let shortcuts = gtk4::ShortcutController::new();
    shortcuts.set_propagation_phase(gtk4::PropagationPhase::Capture);
    {
        let view_w = view.downgrade();
        let buffer_w = buffer.downgrade();
        let action = gtk4::CallbackAction::new(move |_, _| {
            if let (Some(view), Some(buffer)) = (view_w.upgrade(), buffer_w.upgrade()) {
                edit_table(&view, &buffer);
            }
            glib::Propagation::Stop
        });
        shortcuts.add_shortcut(gtk4::Shortcut::new(
            gtk4::ShortcutTrigger::parse_string("<Control><Shift>e"),
            Some(action),
        ));
    }
    view.add_controller(shortcuts);
}
