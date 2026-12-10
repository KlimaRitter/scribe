//! The interactive table editor: a grid of entries with a toolbar for rows,
//! columns, moving and alignment. It edits a [`Table`] and hands it back; the
//! caller writes it into the document, so Ctrl+Z undoes the whole edit.

use gettextrs::gettext;
use gtk4::prelude::*;
use gtk4::{gdk, glib};
use libadwaita as adw;
use libadwaita::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::markdown_render::Align;
use crate::table_edit::Table;

const CSS: &str = "
.scribe-tgrid { padding: 12px; }
.scribe-tgrid entry.scribe-tcell {
  min-width: 96px; min-height: 30px; padding: 0 8px; border-radius: 0;
  box-shadow: none; outline: none;
  border: 1px solid alpha(currentColor, 0.14); margin: 0 -1px -1px 0;
  background: transparent; transition: background 150ms ease, border-color 150ms ease;
}
.scribe-tgrid entry.scribe-tcell:hover { background: alpha(currentColor, 0.04); }
.scribe-tgrid entry.scribe-tcell.head {
  font-weight: 700; background: alpha(currentColor, 0.07);
}
.scribe-tgrid entry.scribe-tcell:focus-within {
  background: alpha(@accent_bg_color, 0.12);
  border-color: @accent_bg_color; position: relative;
}
.scribe-tbar { padding: 10px 12px 2px 12px; }
.scribe-thint { padding: 6px 14px 10px 14px; font-size: 12px; opacity: 0.65; }
";

fn install_css() {
    thread_local! { static DONE: Cell<bool> = const { Cell::new(false) }; }
    if DONE.with(|d| d.replace(true)) {
        return;
    }
    if let Some(display) = gdk::Display::default() {
        let provider = gtk4::CssProvider::new();
        provider.load_from_string(CSS);
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

struct State {
    table: RefCell<Table>,
    /// Focused cell `(row, col)`.
    at: Cell<(usize, usize)>,
    grid: gtk4::Grid,
    entries: RefCell<Vec<Vec<gtk4::Entry>>>,
    toolbar_buttons: RefCell<Vec<(Op, gtk4::Button)>>,
    /// While the grid is rebuilt, `changed` handlers must not write back.
    building: Cell<bool>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    RowAbove,
    RowBelow,
    DeleteRow,
    ColLeft,
    ColRight,
    DeleteCol,
    RowUp,
    RowDown,
    ColMoveLeft,
    ColMoveRight,
    Align(Align),
}

fn xalign(a: Align) -> f32 {
    match a {
        Align::Right => 1.0,
        Align::Center => 0.5,
        _ => 0.0,
    }
}

impl State {
    fn focus(&self, row: usize, col: usize) {
        let entries = self.entries.borrow();
        let row = row.min(entries.len().saturating_sub(1));
        let col = col.min(entries[row].len().saturating_sub(1));
        self.at.set((row, col));
        let e = entries[row][col].clone();
        drop(entries);
        e.grab_focus();
        e.select_region(0, -1);
    }

    fn rebuild(self: &Rc<Self>) {
        self.building.set(true);
        while let Some(child) = self.grid.first_child() {
            self.grid.remove(&child);
        }
        let table = self.table.borrow();
        let mut rows = Vec::new();
        for (r, cells) in table.rows.iter().enumerate() {
            let mut line = Vec::new();
            for (c, text) in cells.iter().enumerate() {
                let entry = gtk4::Entry::builder()
                    .text(text)
                    .xalign(xalign(table.align[c]))
                    .width_chars(10)
                    .hexpand(true)
                    .build();
                entry.add_css_class("scribe-tcell");
                if r == 0 {
                    entry.add_css_class("head");
                    entry.set_placeholder_text(Some(&gettext("Header")));
                }
                self.wire(&entry, r, c);
                self.grid.attach(&entry, c as i32, r as i32, 1, 1);
                line.push(entry);
            }
            rows.push(line);
        }
        drop(table);
        *self.entries.borrow_mut() = rows;
        self.building.set(false);
        self.sync_toolbar();
    }

    /// Enable and highlight the toolbar according to the focused cell.
    fn sync_toolbar(&self) {
        let (row, col) = self.at.get();
        let t = self.table.borrow();
        let align = t.align.get(col).copied().unwrap_or(Align::None);
        for (op, button) in self.toolbar_buttons.borrow().iter() {
            let ok = match op {
                Op::DeleteRow => row > 0 && t.rows.len() > 2,
                Op::RowAbove => row > 0,
                Op::RowUp => row > 1,
                Op::RowDown => row > 0 && row + 1 < t.rows.len(),
                Op::DeleteCol => t.cols() > 1,
                Op::ColMoveLeft => col > 0,
                Op::ColMoveRight => col + 1 < t.cols(),
                _ => true,
            };
            button.set_sensitive(ok);
            if let Op::Align(a) = op {
                if align == *a {
                    button.add_css_class("suggested-action");
                } else {
                    button.remove_css_class("suggested-action");
                }
            }
        }
    }

    fn apply(self: &Rc<Self>, op: Op) {
        let (row, col) = self.at.get();
        let mut next = (row, col);
        {
            let mut t = self.table.borrow_mut();
            match op {
                Op::RowAbove => {
                    t.insert_row(row);
                    next = (row, col);
                }
                Op::RowBelow => {
                    t.insert_row(row + 1);
                    next = (row + 1, col);
                }
                Op::DeleteRow => {
                    if t.delete_row(row) {
                        next = (row.min(t.rows.len() - 1), col);
                    }
                }
                Op::ColLeft => t.insert_col(col),
                Op::ColRight => {
                    t.insert_col(col + 1);
                    next = (row, col + 1);
                }
                Op::DeleteCol => {
                    if t.delete_col(col) {
                        next = (row, col.min(t.cols() - 1));
                    }
                }
                Op::RowUp => {
                    if let Some(to) = t.move_row(row, -1) {
                        next = (to, col);
                    }
                }
                Op::RowDown => {
                    if let Some(to) = t.move_row(row, 1) {
                        next = (to, col);
                    }
                }
                Op::ColMoveLeft => {
                    if let Some(to) = t.move_col(col, -1) {
                        next = (row, to);
                    }
                }
                Op::ColMoveRight => {
                    if let Some(to) = t.move_col(col, 1) {
                        next = (row, to);
                    }
                }
                Op::Align(a) => t.align[col] = a,
            }
        }
        self.at.set(next);
        self.rebuild();
        self.focus(next.0, next.1);
    }

    /// Move to a neighbouring cell in reading order; past the end, grow.
    fn step(self: &Rc<Self>, row: usize, col: usize, delta: isize) {
        let cols = self.table.borrow().cols() as isize;
        let rows = self.table.borrow().rows.len() as isize;
        let idx = row as isize * cols + col as isize + delta;
        if idx < 0 {
            return;
        }
        let (mut r, c) = (idx / cols, idx % cols);
        if r >= rows {
            self.table.borrow_mut().insert_row(rows as usize);
            self.rebuild();
            r = rows;
        }
        self.focus(r as usize, c as usize);
    }

    fn wire(self: &Rc<Self>, entry: &gtk4::Entry, row: usize, col: usize) {
        let weak = Rc::downgrade(self);
        entry.connect_changed({
            let weak = weak.clone();
            move |e| {
                let Some(st) = weak.upgrade() else { return };
                if st.building.get() {
                    return;
                }
                let mut table = st.table.borrow_mut();
                if let Some(cell) = table.rows.get_mut(row).and_then(|r| r.get_mut(col)) {
                    *cell = e.text().to_string();
                }
            }
        });
        entry.connect_has_focus_notify({
            let weak = weak.clone();
            move |e| {
                let Some(st) = weak.upgrade() else { return };
                if e.has_focus() {
                    st.at.set((row, col));
                    st.sync_toolbar();
                }
            }
        });
        entry.connect_activate({
            let weak = weak.clone();
            move |_| {
                if let Some(st) = weak.upgrade() {
                    let cols = st.table.borrow().cols() as isize;
                    st.step(row, col, cols);
                }
            }
        });

        let keys = gtk4::EventControllerKey::new();
        keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let entry_w = entry.downgrade();
        keys.connect_key_pressed(move |_, key, _, state| {
            let Some(st) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let shift = state.contains(gdk::ModifierType::SHIFT_MASK);
            let ctrl = state.contains(gdk::ModifierType::CONTROL_MASK);
            match key {
                gdk::Key::Tab | gdk::Key::ISO_Left_Tab => {
                    st.step(
                        row,
                        col,
                        if shift || key == gdk::Key::ISO_Left_Tab {
                            -1
                        } else {
                            1
                        },
                    );
                    glib::Propagation::Stop
                }
                gdk::Key::Down => {
                    let cols = st.table.borrow().cols() as isize;
                    if row + 1 < st.table.borrow().rows.len() {
                        st.step(row, col, cols);
                    }
                    glib::Propagation::Stop
                }
                gdk::Key::Up => {
                    let cols = st.table.borrow().cols() as isize;
                    if row > 0 {
                        st.step(row, col, -cols);
                    }
                    glib::Propagation::Stop
                }
                gdk::Key::v | gdk::Key::V if ctrl => {
                    paste(&st, entry_w.clone(), row, col);
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            }
        });
        entry.add_controller(keys);
    }
}

/// Ctrl+V: spreadsheet text fills the grid, anything else pastes normally.
fn paste(st: &Rc<State>, entry: glib::WeakRef<gtk4::Entry>, row: usize, col: usize) {
    let Some(e) = entry.upgrade() else { return };
    let st = st.clone();
    e.clipboard()
        .read_text_async(None::<&gtk4::gio::Cancellable>, move |res| {
            let Some(e) = entry.upgrade() else { return };
            let text = res
                .ok()
                .flatten()
                .map(|t| t.to_string())
                .unwrap_or_default();
            let filled = st.table.borrow_mut().paste_tsv(row, col, &text);
            if filled {
                st.rebuild();
                st.focus(row, col);
            } else if !text.is_empty() {
                let _ = e.activate_action("clipboard.paste", None);
            }
        });
}

/// Open the editor. `on_apply` receives the finished table.
pub fn open(parent: &gtk4::Widget, table: Table, on_apply: impl Fn(Table) + 'static) {
    install_css();
    let window = adw::Window::builder()
        .title(gettext("Edit Table"))
        .modal(true)
        .default_width(680)
        .default_height(440)
        .build();
    if let Some(root) = parent
        .root()
        .and_then(|r| r.downcast::<gtk4::Window>().ok())
    {
        window.set_transient_for(Some(&root));
    }

    let grid = gtk4::Grid::new();
    grid.add_css_class("scribe-tgrid");
    grid.set_halign(gtk4::Align::Fill);
    grid.set_valign(gtk4::Align::Start);
    grid.set_column_homogeneous(true);

    let state = Rc::new(State {
        table: RefCell::new(table),
        at: Cell::new((0, 0)),
        grid: grid.clone(),
        entries: RefCell::new(Vec::new()),
        toolbar_buttons: RefCell::new(Vec::new()),
        building: Cell::new(false),
    });

    // ---- toolbar ----------------------------------------------------------
    // (caption, [(op, icon, label, tooltip)]); an empty label means icon only.
    type Item = (Op, &'static str, String, String);
    let groups: Vec<(String, Vec<Item>)> = vec![
        (
            gettext("Row"),
            vec![
                (
                    Op::RowAbove,
                    "list-add-symbolic",
                    gettext("Above"),
                    gettext("Insert row above"),
                ),
                (
                    Op::RowBelow,
                    "list-add-symbolic",
                    gettext("Below"),
                    gettext("Insert row below"),
                ),
                (
                    Op::DeleteRow,
                    "edit-delete-symbolic",
                    gettext("Delete"),
                    gettext("Delete row"),
                ),
            ],
        ),
        (
            gettext("Column"),
            vec![
                (
                    Op::ColLeft,
                    "list-add-symbolic",
                    gettext("Left"),
                    gettext("Insert column left"),
                ),
                (
                    Op::ColRight,
                    "list-add-symbolic",
                    gettext("Right"),
                    gettext("Insert column right"),
                ),
                (
                    Op::DeleteCol,
                    "edit-delete-symbolic",
                    gettext("Delete"),
                    gettext("Delete column"),
                ),
            ],
        ),
        (
            gettext("Move"),
            vec![
                (
                    Op::RowUp,
                    "go-up-symbolic",
                    String::new(),
                    gettext("Move row up"),
                ),
                (
                    Op::RowDown,
                    "go-down-symbolic",
                    String::new(),
                    gettext("Move row down"),
                ),
                (
                    Op::ColMoveLeft,
                    "go-previous-symbolic",
                    String::new(),
                    gettext("Move column left"),
                ),
                (
                    Op::ColMoveRight,
                    "go-next-symbolic",
                    String::new(),
                    gettext("Move column right"),
                ),
            ],
        ),
        (
            gettext("Align"),
            vec![
                (
                    Op::Align(Align::Left),
                    "format-justify-left-symbolic",
                    String::new(),
                    gettext("Align left"),
                ),
                (
                    Op::Align(Align::Center),
                    "format-justify-center-symbolic",
                    String::new(),
                    gettext("Center"),
                ),
                (
                    Op::Align(Align::Right),
                    "format-justify-right-symbolic",
                    String::new(),
                    gettext("Align right"),
                ),
            ],
        ),
    ];
    let bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 14);
    bar.add_css_class("scribe-tbar");
    for (caption, items) in &groups {
        let group = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
        let cap = gtk4::Label::new(Some(caption));
        cap.add_css_class("caption-heading");
        cap.add_css_class("dim-label");
        cap.set_halign(gtk4::Align::Start);
        let line = gtk4::Box::new(gtk4::Orientation::Horizontal, 2);
        for (op, icon, label, tip) in items {
            let button = gtk4::Button::new();
            if label.is_empty() {
                button.set_icon_name(icon);
            } else {
                button.set_child(Some(
                    &adw::ButtonContent::builder()
                        .icon_name(*icon)
                        .label(label)
                        .build(),
                ));
            }
            button.set_tooltip_text(Some(tip));
            button.add_css_class("flat");
            // Clicking a toolbar button must not steal the cell's focus.
            button.set_focus_on_click(false);
            let weak = Rc::downgrade(&state);
            let op = *op;
            button.connect_clicked(move |_| {
                if let Some(st) = weak.upgrade() {
                    st.apply(op);
                }
            });
            line.append(&button);
            state.toolbar_buttons.borrow_mut().push((op, button));
        }
        group.append(&cap);
        group.append(&line);
        bar.append(&group);
    }

    let scroller = gtk4::ScrolledWindow::builder()
        .child(&grid)
        .hexpand(true)
        .vexpand(true)
        .build();

    let hint = gtk4::Label::new(Some(&gettext(
        "Tab and Enter move between cells. Paste from a spreadsheet to fill the grid.",
    )));
    hint.add_css_class("scribe-thint");
    hint.set_halign(gtk4::Align::Start);
    hint.set_wrap(true);

    let content = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    content.append(&bar);
    content.append(&scroller);
    content.append(&hint);

    let header = adw::HeaderBar::new();
    header.set_show_start_title_buttons(false);
    header.set_show_end_title_buttons(false);
    let cancel = gtk4::Button::with_mnemonic(&gettext("_Cancel"));
    let done = gtk4::Button::with_mnemonic(&gettext("_Apply"));
    done.add_css_class("suggested-action");
    header.pack_start(&cancel);
    header.pack_end(&done);

    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.set_content(Some(&content));
    window.set_content(Some(&view));

    // Weak handles: these closures live on children of the window.
    {
        let window = window.downgrade();
        cancel.connect_clicked(move |_| {
            if let Some(w) = window.upgrade() {
                w.close();
            }
        });
    }
    let finish: Rc<dyn Fn()> = {
        let window = window.downgrade();
        let state = state.clone();
        Rc::new(move || {
            let mut table = state.table.borrow().clone();
            table.normalise();
            on_apply(table);
            if let Some(w) = window.upgrade() {
                w.close();
            }
        })
    };
    {
        let finish = finish.clone();
        done.connect_clicked(move |_| finish());
    }
    // Ctrl+Enter applies, Escape cancels.
    let keys = gtk4::EventControllerKey::new();
    keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
    {
        let window = window.downgrade();
        keys.connect_key_pressed(move |_, key, _, state| match key {
            gdk::Key::Escape => {
                if let Some(w) = window.upgrade() {
                    w.close();
                }
                glib::Propagation::Stop
            }
            gdk::Key::Return | gdk::Key::KP_Enter
                if state.contains(gdk::ModifierType::CONTROL_MASK) =>
            {
                finish();
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        });
    }
    window.add_controller(keys);

    state.rebuild();
    window.present();
    // Break the State <-> widget cycle when the window goes away.
    let holder = state.clone();
    window.connect_close_request(move |_| {
        holder.entries.borrow_mut().clear();
        holder.toolbar_buttons.borrow_mut().clear();
        glib::Propagation::Proceed
    });
    // A new table starts in the header; an existing one in its first body cell.
    let blank_header = state.table.borrow().rows[0].iter().all(|c| c.is_empty());
    state.focus(
        if blank_header {
            0
        } else {
            1.min(state.table.borrow().rows.len() - 1)
        },
        0,
    );
}
