//! Tables, edited where they are.
//!
//! * A **size picker** (hover grid, "rows × columns", OK) for new tables.
//! * A **floating bar** above the table under the cursor: add a row or a
//!   column, align the current column, edit in a dialog, delete the table.
//! * **Tab / Shift+Tab** step through the cells; Tab in the last cell adds a
//!   row. Every step re-aligns the Markdown, so the source stays tidy.
//!
//! The text stays Markdown in the buffer; each action reads the table block
//! into a [`Table`], changes it and writes it back as one undoable edit.

use gettextrs::gettext;
use gtk4::prelude::*;
use gtk4::{gdk, glib};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Duration;

use crate::blocks::{self, BlockKind, TextEdit};
use crate::insert;
use crate::markdown_render::{Align, MAX_LIVE_BYTES};
use crate::markdown_view::MarkdownView;
use crate::selection_ui::{apply_edit, buffer_text, byte_of};
use crate::table_edit::{cell_at, cell_span, Table};

const CSS: &str = "
.scribe-tablepicker { padding: 14px; }
.scribe-tablepicker .pgrid { margin-bottom: 12px; }
.scribe-tablepicker .pcell {
    min-width: 24px; min-height: 24px;
    border-radius: 5px;
    background: alpha(currentColor, 0.07);
    border: 1px solid alpha(currentColor, 0.10);
    transition: background 90ms ease, border-color 90ms ease;
}
.scribe-tablepicker .pcell.on {
    background: alpha(@accent_bg_color, 0.30);
    border-color: alpha(@accent_bg_color, 0.85);
}
.scribe-tablepicker .times { opacity: 0.55; }
.scribe-tablepicker spinbutton { min-width: 0; }
.scribe-tablepicker button.suggested-action { padding: 5px 18px; }
.scribe-tablebar { border-radius: 11px; }
label.scribe-edgeplus {
    min-width: 20px; min-height: 20px;
    border-radius: 10px;
    background: @accent_bg_color; color: @accent_fg_color;
    font-weight: 800; font-size: 16px; padding: 0;
    box-shadow: 0 1px 3px alpha(black, 0.28);
    opacity: 0;
    transition: opacity 140ms ease, background 120ms ease;
}
label.scribe-edgeplus.shown { opacity: 1; }
label.scribe-edgeplus.hot { background: mix(@accent_bg_color, black, 0.16); }
box.scribe-edgeguide {
    background: alpha(@accent_bg_color, 0.65);
    border-radius: 1px;
    opacity: 0;
    transition: opacity 140ms ease;
}
box.scribe-edgeguide.shown { opacity: 1; }
entry.scribe-cell {
    min-height: 0; min-width: 0;
    padding: 0 7px 7px;
    border: none; border-radius: 0;
    background: mix(@view_bg_color, @accent_bg_color, 0.10);
    box-shadow: inset 0 0 0 2px @accent_bg_color;
    outline: none;
}
entry.scribe-cell > text { padding: 0; }
.scribe-tablebar button.scribe-selbtn { min-width: 30px; }
.scribe-tablebar button.scribe-selbtn.wide { padding: 0 10px; font-size: 13px; font-weight: 600; }
.scribe-tablebar button.scribe-selbtn.danger:hover { background: alpha(@destructive_bg_color, 0.16); color: @destructive_color; }
";

const GRID_COLS: i32 = 8;
const GRID_ROWS: i32 = 6;
const MAX_ROWS: f64 = 100.0;
const MAX_COLS: f64 = 20.0;

thread_local! {
    static CSS_INSTALLED: Cell<bool> = const { Cell::new(false) };
}

fn install_css() {
    if CSS_INSTALLED.with(|c| c.get()) {
        return;
    }
    let Some(display) = gdk::Display::default() else {
        return;
    };
    let provider = gtk4::CssProvider::new();
    provider.load_from_string(CSS);
    gtk4::style_context_add_provider_for_display(
        &display,
        &provider,
        gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
    CSS_INSTALLED.with(|c| c.set(true));
}

// ---------------------------------------------------------------------------
// Shared: find the table under the cursor, change it, write it back
// ---------------------------------------------------------------------------

struct Here {
    text: String,
    block: blocks::Block,
    table: Table,
    row: usize,
    col: usize,
}

fn table_here(buffer: &gtksourceview5::Buffer) -> Option<Here> {
    let text = buffer_text(buffer);
    if text.len() > MAX_LIVE_BYTES {
        return None;
    }
    let at = byte_of(&text, buffer.cursor_position());
    let block = blocks::block_at(&text, at).filter(|b| b.kind == BlockKind::Table)?;
    let table = Table::parse(&text[block.start..block.end])?;
    let (row, col) = cell_at(
        &text[block.start..block.end],
        at.saturating_sub(block.start),
    )?;
    Some(Here {
        row: row.min(table.rows.len() - 1),
        col: col.min(table.cols() - 1),
        text,
        block,
        table,
    })
}

/// Write `table` over the block and put the cursor into `cell`. When the
/// Markdown is already exactly that, only the cursor moves.
fn write_back(
    view: &MarkdownView,
    buffer: &gtksourceview5::Buffer,
    here: &Here,
    table: &Table,
    cell: (usize, usize),
) {
    let md = table.to_markdown();
    let span = cell_span(&md, cell.0, cell.1).unwrap_or((0, 0));
    if md == here.text[here.block.start..here.block.end] {
        let base = crate::selection_ui::chars_before(&here.text, here.block.start);
        let a = base + crate::selection_ui::chars_before(&md, span.0);
        let b = base + crate::selection_ui::chars_before(&md, span.1);
        let _ = b;
        buffer.place_cursor(&buffer.iter_at_offset(a));
        view.grab_focus();
        return;
    }
    let edit = TextEdit {
        start: here.block.start,
        end: here.block.end,
        replacement: md,
        select: (span.0, span.0),
    };
    apply_edit(buffer, view, &here.text, &edit);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Act {
    AddRow,
    AddCol,
    Align(Align),
    Edit,
    Delete,
}

fn perform(view: &MarkdownView, buffer: &gtksourceview5::Buffer, act: Act) {
    if act == Act::Edit {
        crate::insert_ui::edit_table(view, buffer);
        return;
    }
    let Some(here) = table_here(buffer) else {
        return;
    };
    let mut table = here.table.clone();
    match act {
        Act::AddRow => {
            let at = here.row + 1;
            table.insert_row(at);
            write_back(view, buffer, &here, &table, (at, here.col));
        }
        Act::AddCol => {
            table.insert_col(here.col + 1);
            write_back(view, buffer, &here, &table, (here.row, here.col + 1));
        }
        Act::Align(a) => {
            // Pressing the active alignment again goes back to "none".
            let target = if table.align[here.col] == a {
                Align::None
            } else {
                a
            };
            table.set_align(here.col, target);
            write_back(view, buffer, &here, &table, (here.row, here.col));
        }
        Act::Delete => {
            let end = here.block.end + usize::from(here.text[here.block.end..].starts_with('\n'));
            let edit = TextEdit {
                start: here.block.start,
                end,
                replacement: String::new(),
                select: (0, 0),
            };
            apply_edit(buffer, view, &here.text, &edit);
        }
        Act::Edit => {}
    }
}

// ---------------------------------------------------------------------------
// The floating bar
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum EdgeKind {
    /// Insert a row before this body index.
    Row,
    /// Insert a column before this index.
    Col,
}

/// A table edge the pointer is near: where a row or column would go.
#[derive(Clone, Copy, PartialEq)]
struct Edge {
    kind: EdgeKind,
    index: usize,
    header_line: i32,
    /// Centre of the "+" circle, in buffer pixels.
    cx: f32,
    cy: f32,
}

const EDGE_REACH: f32 = 9.0;
const EDGE_SIDE: f32 = 30.0;
const EDGE_R: f32 = 10.0;

struct Ui {
    /// The "+" that shows on a row or column edge, and the line it marks.
    plus: gtk4::Label,
    guide: gtk4::Box,
    edge: Cell<Option<Edge>>,
    view: glib::WeakRef<MarkdownView>,
    buffer: glib::WeakRef<gtksourceview5::Buffer>,
    bar: gtk4::Box,
    buttons: Vec<(Act, gtk4::Button)>,
    generation: Cell<u32>,
    /// The in-place cell editor, laid over the painted cell.
    entry: gtk4::Entry,
    /// Which cell the entry is showing.
    active: Cell<Option<(usize, usize)>>,
    /// Setting the entry's text from code is not an edit.
    loading: Cell<bool>,
    /// A commit is writing to the buffer; focus changes are not user moves.
    busy: Cell<bool>,
    commit_generation: Cell<u32>,
    /// The cell text the entry was last loaded with or committed. A cell that
    /// differs from it changed behind the entry's back (undo, reload).
    loaded: RefCell<String>,
    /// How the entry takes focus: everything selected, or caret at the end.
    select_all: Cell<bool>,
}

fn text_button(label: &str, tooltip: &str) -> gtk4::Button {
    let button = gtk4::Button::with_label(label);
    button.add_css_class("scribe-selbtn");
    button.add_css_class("wide");
    button.set_focus_on_click(false);
    button.set_tooltip_text(Some(tooltip));
    button
}

fn bar_button(icon: &str, tooltip: &str) -> gtk4::Button {
    let button = gtk4::Button::from_icon_name(icon);
    button.add_css_class("scribe-selbtn");
    button.set_focus_on_click(false);
    button.set_tooltip_text(Some(tooltip));
    button
}

pub fn install(view: &MarkdownView, buffer: &gtksourceview5::Buffer) {
    install_css();

    let bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 1);
    bar.add_css_class("scribe-selbar");
    bar.add_css_class("scribe-tablebar");
    bar.set_can_target(false);
    bar.set_focusable(false);

    let mut buttons: Vec<(Act, gtk4::Button)> = Vec::new();
    let mut add = |act: Act, button: gtk4::Button, bar: &gtk4::Box| {
        bar.append(&button);
        buttons.push((act, button));
    };
    add(
        Act::AddRow,
        text_button(&gettext("+ Row"), &gettext("Add row below")),
        &bar,
    );
    add(
        Act::AddCol,
        text_button(&gettext("+ Column"), &gettext("Add column right")),
        &bar,
    );
    bar.append(&gtk4::Separator::new(gtk4::Orientation::Vertical));
    add(
        Act::Align(Align::Left),
        bar_button(
            "format-justify-left-symbolic",
            &gettext("Align column left"),
        ),
        &bar,
    );
    add(
        Act::Align(Align::Center),
        bar_button("format-justify-center-symbolic", &gettext("Centre column")),
        &bar,
    );
    add(
        Act::Align(Align::Right),
        bar_button(
            "format-justify-right-symbolic",
            &gettext("Align column right"),
        ),
        &bar,
    );
    bar.append(&gtk4::Separator::new(gtk4::Orientation::Vertical));
    add(
        Act::Edit,
        bar_button(
            "document-edit-symbolic",
            &gettext("Edit table… (Ctrl+Shift+E)"),
        ),
        &bar,
    );
    let delete = bar_button("user-trash-symbolic", &gettext("Delete table"));
    delete.add_css_class("danger");
    add(Act::Delete, delete, &bar);
    view.add_overlay(&bar, 0, 0);

    let entry = gtk4::Entry::new();
    entry.add_css_class("scribe-cell");
    entry.set_has_frame(false);
    entry.set_visible(false);
    entry.set_max_width_chars(1);
    entry.set_width_chars(1);
    view.add_overlay(&entry, 0, 0);

    let plus = gtk4::Label::new(Some("+"));
    plus.add_css_class("scribe-edgeplus");
    plus.set_size_request(20, 20);
    plus.set_can_target(false);
    plus.set_focusable(false);
    view.add_overlay(&plus, 0, 0);
    let guide = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    guide.add_css_class("scribe-edgeguide");
    guide.set_can_target(false);
    guide.set_focusable(false);
    view.add_overlay(&guide, 0, 0);

    let ui = Rc::new(Ui {
        plus,
        guide,
        edge: Cell::new(None),
        view: view.downgrade(),
        buffer: buffer.downgrade(),
        bar,
        buttons,
        generation: Cell::new(0),
        entry,
        active: Cell::new(None),
        loading: Cell::new(false),
        busy: Cell::new(false),
        commit_generation: Cell::new(0),
        loaded: RefCell::new(String::new()),
        select_all: Cell::new(true),
    });
    connect_bar(&ui);
    connect_cell_editor(&ui, view);
    connect_edges(&ui, view);

    {
        let ui = ui.clone();
        buffer.connect_mark_set(move |_, _, mark| {
            if mark
                .name()
                .is_some_and(|n| n == "insert" || n == "selection_bound")
            {
                schedule(&ui, 90);
            }
        });
    }
    {
        let ui = ui.clone();
        buffer.connect_changed(move |_| {
            hide_edge(&ui);
            schedule(&ui, 140)
        });
    }
    {
        let ui = ui.clone();
        view.connect_left_margin_notify(move |_| schedule(&ui, 60));
    }
    {
        let ui = ui.clone();
        view.connect_map(move |_| schedule(&ui, 200));
    }
}

fn schedule(ui: &Rc<Ui>, delay_ms: u64) {
    let generation = ui.generation.get() + 1;
    ui.generation.set(generation);
    let ui = ui.clone();
    glib::timeout_add_local_once(Duration::from_millis(delay_ms), move || {
        if ui.generation.get() == generation {
            refresh(&ui);
        }
    });
}

fn set_shown(widget: &impl IsA<gtk4::Widget>, shown: bool) {
    if shown {
        widget.add_css_class("shown");
    } else {
        widget.remove_css_class("shown");
    }
    widget.set_can_target(shown);
}

fn refresh(ui: &Rc<Ui>) {
    let (Some(view), Some(buffer)) = (ui.view.upgrade(), ui.buffer.upgrade()) else {
        return;
    };
    if !view.is_mapped() {
        return;
    }
    let selecting = buffer
        .selection_bounds()
        .is_some_and(|(s, e)| !buffer.text(&s, &e, true).trim().is_empty());
    let here = if selecting { None } else { table_here(&buffer) };
    let Some(here) = here else {
        set_shown(&ui.bar, false);
        hide_editor(ui, &view);
        return;
    };

    // The current column's alignment shows as "on".
    let current = here.table.align[here.col];
    for (act, button) in &ui.buttons {
        if let Act::Align(a) = act {
            if *a == current {
                button.add_css_class("on");
            } else {
                button.remove_css_class("on");
            }
        }
    }

    let (_, bar_size) = ui.bar.preferred_size();
    let first = buffer.iter_at_offset(crate::selection_ui::chars_before(
        &here.text,
        here.block.start,
    ));
    let top = view.iter_location(&first);
    let mut y = top.y() - bar_size.height() - 24;
    if y < 0 {
        // Table at the very top: put the bar underneath instead.
        let last = buffer.iter_at_offset(crate::selection_ui::chars_before(
            &here.text,
            here.block.end,
        ));
        let bottom = view.iter_location(&last);
        y = bottom.y() + bottom.height() + 20;
    }
    // Right-aligned over the table, clear of the short line that usually
    // sits above it.
    let header_line = row_line(&buffer, &here, 0);
    let x = view
        .table_cell_rect(header_line, here.table.cols().saturating_sub(1))
        .map_or(view.left_margin().max(0), |(cx, _, cw, _)| {
            ((cx + cw) as i32 - bar_size.width()).max(view.left_margin().max(0))
        });
    view.move_overlay(&ui.bar, x, y);
    set_shown(&ui.bar, true);
    show_editor(ui, &view, &buffer, &here);
}

/// Index of the bar button under `(x, y)` in bar coordinates.
fn button_at(ui: &Ui, x: f64, y: f64) -> Option<usize> {
    let target = ui.bar.pick(x, y, gtk4::PickFlags::DEFAULT)?;
    ui.buttons.iter().position(|(_, button)| {
        target == *button.upcast_ref::<gtk4::Widget>() || target.is_ancestor(button)
    })
}

/// Same contract as the selection toolbar: the press is claimed so the text
/// view keeps its cursor; the button acts on release.
fn connect_bar(ui: &Rc<Ui>) {
    let gesture = gtk4::GestureClick::new();
    gesture.set_propagation_phase(gtk4::PropagationPhase::Capture);
    gesture.set_button(gdk::BUTTON_PRIMARY);
    let pressed: Rc<Cell<Option<usize>>> = Rc::new(Cell::new(None));
    {
        let weak: Weak<Ui> = Rc::downgrade(ui);
        let pressed = pressed.clone();
        gesture.connect_pressed(move |gesture, _, x, y| {
            let Some(ui) = weak.upgrade() else { return };
            gesture.set_state(gtk4::EventSequenceState::Claimed);
            let hit = button_at(&ui, x, y);
            pressed.set(hit);
            if let Some(i) = hit {
                ui.buttons[i].1.add_css_class("pressed");
            }
        });
    }
    {
        let weak: Weak<Ui> = Rc::downgrade(ui);
        let pressed = pressed.clone();
        gesture.connect_released(move |_, _, x, y| {
            let Some(ui) = weak.upgrade() else { return };
            let Some(down) = pressed.take() else { return };
            ui.buttons[down].1.remove_css_class("pressed");
            if button_at(&ui, x, y) != Some(down) {
                return;
            }
            let (Some(view), Some(buffer)) = (ui.view.upgrade(), ui.buffer.upgrade()) else {
                return;
            };
            commit(&ui, &view, &buffer, Step::Stay);
            perform(&view, &buffer, ui.buttons[down].0);
            schedule(&ui, 30);
        });
    }
    {
        let weak: Weak<Ui> = Rc::downgrade(ui);
        gesture.connect_cancel(move |_, _| {
            let Some(ui) = weak.upgrade() else { return };
            if let Some(i) = pressed.take() {
                ui.buttons[i].1.remove_css_class("pressed");
            }
        });
    }
    ui.bar.add_controller(gesture);
}

// ---------------------------------------------------------------------------
// The size picker
// ---------------------------------------------------------------------------

/// Ask for a size at the cursor, then insert an empty table there with the
/// caret in its first header cell.
pub fn pick_size(view: &MarkdownView, buffer: &gtksourceview5::Buffer) {
    install_css();

    let rows = gtk4::SpinButton::with_range(2.0, MAX_ROWS, 1.0);
    let cols = gtk4::SpinButton::with_range(1.0, MAX_COLS, 1.0);
    rows.set_width_chars(2);
    cols.set_width_chars(2);
    rows.set_value(3.0);
    cols.set_value(3.0);
    rows.set_tooltip_text(Some(&gettext("Rows, header included")));
    cols.set_tooltip_text(Some(&gettext("Columns")));

    let grid = gtk4::Grid::new();
    grid.add_css_class("pgrid");
    grid.set_hexpand(true);
    grid.set_row_spacing(4);
    grid.set_column_spacing(4);
    let mut cells = Vec::new();
    for r in 0..GRID_ROWS {
        for c in 0..GRID_COLS {
            let cell = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
            cell.add_css_class("pcell");
            cell.set_hexpand(true);
            grid.attach(&cell, c, r, 1, 1);
            cells.push(cell);
        }
    }
    let cells = Rc::new(cells);
    let light = {
        let cells = cells.clone();
        move |rows: i32, cols: i32| {
            for (i, cell) in cells.iter().enumerate() {
                let (r, c) = (i as i32 / GRID_COLS, i as i32 % GRID_COLS);
                if r < rows && c < cols {
                    cell.add_css_class("on");
                } else {
                    cell.remove_css_class("on");
                }
            }
        }
    };
    light(3, 3);

    let popover = gtk4::Popover::new();
    popover.add_css_class("scribe-tablepicker");
    popover.set_parent(view);
    popover.set_has_arrow(false);
    popover.set_position(gtk4::PositionType::Bottom);
    popover.set_halign(gtk4::Align::Start);
    {
        let iter = buffer.iter_at_offset(buffer.cursor_position());
        let rect = view.iter_location(&iter);
        let (x, y) = view.buffer_to_window_coords(gtk4::TextWindowType::Widget, rect.x(), rect.y());
        popover.set_pointing_to(Some(&gdk::Rectangle::new(x, y, 1, rect.height())));
    }

    let apply = {
        let view_w = view.downgrade();
        let buffer_w = buffer.downgrade();
        let popover = popover.clone();
        let rows = rows.clone();
        let cols = cols.clone();
        Rc::new(move || {
            let (r, c) = (rows.value_as_int() as usize, cols.value_as_int() as usize);
            popover.popdown();
            let (Some(view), Some(buffer)) = (view_w.upgrade(), buffer_w.upgrade()) else {
                return;
            };
            insert_blank(&view, &buffer, r, c);
        })
    };

    // Hover lights the grid and fills the number fields; a click inserts.
    let cell_at_point = |x: f64, y: f64, grid: &gtk4::Grid| -> Option<(i32, i32)> {
        let target = grid.pick(x, y, gtk4::PickFlags::DEFAULT)?;
        let cell = if target.has_css_class("pcell") {
            target
        } else {
            target.ancestor(gtk4::Box::static_type())?
        };
        if !cell.has_css_class("pcell") {
            return None;
        }
        let (col, row, _, _) = grid.query_child(&cell);
        Some((row, col))
    };
    let motion = gtk4::EventControllerMotion::new();
    {
        let grid_w = grid.downgrade();
        let (rows, cols) = (rows.clone(), cols.clone());
        motion.connect_motion(move |_, x, y| {
            let Some(grid) = grid_w.upgrade() else { return };
            if let Some((r, c)) = cell_at_point(x, y, &grid) {
                rows.set_value(f64::from(r + 1).max(2.0));
                cols.set_value(f64::from(c + 1));
            }
        });
    }
    grid.add_controller(motion);
    {
        let sync = {
            let (rows, cols, light) = (rows.clone(), cols.clone(), light.clone());
            move || light(rows.value_as_int(), cols.value_as_int())
        };
        let s1 = sync.clone();
        rows.connect_value_changed(move |_| s1());
        cols.connect_value_changed(move |_| sync());
    }
    let click = gtk4::GestureClick::new();
    click.set_button(gdk::BUTTON_PRIMARY);
    {
        let grid_w = grid.downgrade();
        let apply = apply.clone();
        click.connect_released(move |_, _, x, y| {
            let Some(grid) = grid_w.upgrade() else { return };
            if cell_at_point(x, y, &grid).is_some() {
                apply();
            }
        });
    }
    grid.add_controller(click);

    let times = gtk4::Label::new(Some("×"));
    times.add_css_class("times");
    let ok = gtk4::Button::with_label(&gettext("OK"));
    ok.add_css_class("suggested-action");
    {
        let apply = apply.clone();
        ok.connect_clicked(move |_| apply());
    }
    for spin in [&rows, &cols] {
        let apply = apply.clone();
        spin.connect_activate(move |_| apply());
    }

    let controls = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    controls.set_halign(gtk4::Align::Fill);
    controls.append(&rows);
    controls.append(&times);
    controls.append(&cols);
    let spacer = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    controls.append(&spacer);
    controls.append(&ok);

    let content = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    content.append(&grid);
    content.append(&controls);
    popover.set_child(Some(&content));

    {
        let view_w = view.downgrade();
        popover.connect_closed(move |p| {
            if let Some(view) = view_w.upgrade() {
                view.grab_focus();
            }
            let p = p.clone();
            glib::idle_add_local_once(move || p.unparent());
        });
    }
    popover.popup();
    ok.grab_focus();
}

/// Insert an empty table of `rows` rows (header included) × `cols` columns.
fn insert_blank(view: &MarkdownView, buffer: &gtksourceview5::Buffer, rows: usize, cols: usize) {
    let text = buffer_text(buffer);
    let at = byte_of(&text, buffer.cursor_position());
    let md = Table::blank(rows.saturating_sub(1).max(1), cols).to_markdown();
    let caret = cell_span(&md, 0, 0).map_or(0, |s| s.0);
    apply_edit(
        buffer,
        view,
        &text,
        &insert::place_block(&text, at, &md, caret),
    );
}

// ---------------------------------------------------------------------------
// The in-place cell editor
// ---------------------------------------------------------------------------
//
// Tables are painted as boxes, never shown as source. The cell under the
// cursor gets an entry laid exactly over it; the Markdown in the buffer is
// only touched when the cell is left (or a moment after typing stops).

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Stay,
    Next,
    Prev,
    Down,
    Up,
}

fn hide_editor(ui: &Rc<Ui>, view: &MarkdownView) {
    if WidgetExt::is_visible(&ui.entry) {
        ui.entry.set_visible(false);
        view.set_cursor_visible(true);
    }
    ui.active.set(None);
}

/// Line number of the source line holding table row `row` of `here`.
fn row_line(buffer: &gtksourceview5::Buffer, here: &Here, row: usize) -> i32 {
    let first = buffer
        .iter_at_offset(crate::selection_ui::chars_before(
            &here.text,
            here.block.start,
        ))
        .line();
    first + if row == 0 { 0 } else { row as i32 + 1 }
}

fn show_editor(ui: &Rc<Ui>, view: &MarkdownView, buffer: &gtksourceview5::Buffer, here: &Here) {
    let line = row_line(buffer, here, here.row);
    let Some((x, y, w, h)) = view.table_cell_rect(line, here.col) else {
        // The canvas has not been laid out yet; try again shortly.
        schedule(ui, 80);
        return;
    };
    let entry = &ui.entry;
    let cell = (here.row, here.col);
    let moved = ui.active.get() != Some(cell) || !WidgetExt::is_visible(entry);
    let value = &here.table.rows[here.row][here.col];
    let external = !moved && *ui.loaded.borrow() != *value;
    let changed = moved;
    if moved || external {
        ui.loading.set(true);
        entry.set_text(value);
        ui.loading.set(false);
        *ui.loaded.borrow_mut() = value.clone();
    }
    if moved {
        ui.active.set(Some(cell));
        let header = here.row == 0;
        EntryExt::set_alignment(
            entry,
            if header {
                0.5
            } else {
                match here.table.align[here.col] {
                    Align::Center => 0.5,
                    Align::Right => 1.0,
                    _ => 0.0,
                }
            },
        );
        let attrs = gtk4::pango::AttrList::new();
        if let Some(mut desc) = view.pango_context().font_description() {
            desc.set_family("monospace");
            if header {
                desc.set_weight(gtk4::pango::Weight::Bold);
            }
            attrs.insert(gtk4::pango::AttrFontDesc::new(&desc));
        }
        entry.set_attributes(&attrs);
    }
    entry.set_size_request((w as i32 - 1).max(8), (h as i32 - 1).max(8));
    view.move_overlay(entry, x as i32 + 1, y as i32 + 1);
    entry.set_visible(true);
    view.set_cursor_visible(false);
    if changed || (view.has_focus() && !entry.has_focus()) {
        focus_entry(ui, 0);
    }
}

/// Give the entry the keyboard. A widget that was only just shown cannot
/// take focus before it is mapped, so this retries for a moment.
fn focus_entry(ui: &Rc<Ui>, attempt: u32) {
    let ui = ui.clone();
    glib::idle_add_local_once(move || {
        let entry = &ui.entry;
        if !WidgetExt::is_visible(entry) {
            return;
        }
        if !entry.is_mapped() && attempt < 20 {
            glib::timeout_add_local_once(Duration::from_millis(15), move || {
                focus_entry(&ui, attempt + 1)
            });
            return;
        }
        entry.grab_focus();
        // GTK sets the selection itself when the focus arrives; settle after.
        glib::timeout_add_local_once(Duration::from_millis(30), move || {
            if ui.select_all.get() {
                ui.entry.select_region(0, -1);
            } else {
                ui.entry.set_position(-1);
            }
        });
    });
}

/// Like `apply_edit`, but the keyboard stays where it is: the entry keeps
/// focus and its selection while the Markdown behind it is rewritten.
fn apply_quiet(buffer: &gtksourceview5::Buffer, text: &str, edit: &TextEdit) {
    let start = crate::selection_ui::chars_before(text, edit.start);
    let end = crate::selection_ui::chars_before(text, edit.end);
    buffer.begin_user_action();
    let mut from = buffer.iter_at_offset(start);
    let mut to = buffer.iter_at_offset(end);
    buffer.delete(&mut from, &mut to);
    let mut at = buffer.iter_at_offset(start);
    buffer.insert(&mut at, &edit.replacement);
    buffer.end_user_action();
    let caret = start + crate::selection_ui::chars_before(&edit.replacement, edit.select.0);
    buffer.place_cursor(&buffer.iter_at_offset(caret));
}

/// Write the entry's text into the table, then move to the cell `step` says.
fn commit(ui: &Rc<Ui>, _view: &MarkdownView, buffer: &gtksourceview5::Buffer, step: Step) {
    if ui.busy.get() || !WidgetExt::is_visible(&ui.entry) {
        return;
    }
    let Some(here) = table_here(buffer) else {
        return;
    };
    let Some((row, col)) = ui.active.get() else {
        return;
    };
    if row >= here.table.rows.len() || col >= here.table.cols() {
        return;
    }
    let mut table = here.table.clone();
    let value = ui.entry.text().trim().to_string();
    let edited = table.rows[row][col] != value;
    table.rows[row][col] = value.clone();

    let target = match step {
        Step::Stay => (row, col),
        Step::Next => table.step(row, col, false).unwrap_or_else(|| {
            let at = table.rows.len();
            table.insert_row(at);
            (at, 0)
        }),
        Step::Prev => table.step(row, col, true).unwrap_or((row, col)),
        Step::Down => {
            if row + 1 < table.rows.len() {
                (row + 1, col)
            } else {
                let at = table.rows.len();
                table.insert_row(at);
                (at, col)
            }
        }
        Step::Up => (row.saturating_sub(1), col),
    };
    if step == Step::Stay && !edited {
        return;
    }
    ui.busy.set(true);
    *ui.loaded.borrow_mut() = value;
    let md = table.to_markdown();
    let anchor = cell_span(&md, target.0, target.1).map_or(0, |s| s.0);
    if md == here.text[here.block.start..here.block.end] {
        let base = crate::selection_ui::chars_before(&here.text, here.block.start);
        buffer.place_cursor(
            &buffer.iter_at_offset(base + crate::selection_ui::chars_before(&md, anchor)),
        );
    } else {
        let edit = TextEdit {
            start: here.block.start,
            end: here.block.end,
            replacement: md,
            select: (anchor, anchor),
        };
        apply_quiet(buffer, &here.text, &edit);
    }
    ui.busy.set(false);
    if step != Step::Stay {
        refresh(ui);
    }
}

/// Leave the table for the line above or below it.
fn leave(ui: &Rc<Ui>, view: &MarkdownView, buffer: &gtksourceview5::Buffer, below: bool) {
    commit(ui, view, buffer, Step::Stay);
    let Some(here) = table_here(buffer) else {
        return;
    };
    let text = here.text;
    let (start, end) = (here.block.start, here.block.end);
    let target = if below {
        let rest = &text[end..];
        if rest.is_empty() {
            let at = buffer.iter_at_offset(buffer.char_count());
            buffer.insert(&mut at.clone(), "\n");
            buffer.char_count()
        } else {
            crate::selection_ui::chars_before(&text, end + 1)
        }
    } else if start == 0 {
        let at = buffer.start_iter();
        buffer.insert(&mut at.clone(), "\n");
        0
    } else {
        crate::selection_ui::chars_before(&text, start - 1)
    };
    buffer.place_cursor(&buffer.iter_at_offset(target));
    hide_editor(ui, view);
    view.grab_focus();
    schedule(ui, 10);
}

fn connect_cell_editor(ui: &Rc<Ui>, view: &MarkdownView) {
    let entry = ui.entry.clone();

    // Typing: write the Markdown a moment after it stops, so saving, the
    // split preview and recovery never lag far behind.
    {
        let weak = Rc::downgrade(ui);
        entry.connect_changed(move |_| {
            let Some(ui) = weak.upgrade() else { return };
            if ui.loading.get() {
                return;
            }
            let generation = ui.commit_generation.get() + 1;
            ui.commit_generation.set(generation);
            glib::timeout_add_local_once(Duration::from_millis(450), move || {
                if ui.commit_generation.get() != generation {
                    return;
                }
                if let (Some(view), Some(buffer)) = (ui.view.upgrade(), ui.buffer.upgrade()) {
                    commit(&ui, &view, &buffer, Step::Stay);
                }
            });
        });
    }

    // The text view would take the typing itself, so the keys are caught on
    // the view, handled here, and the rest handed on to the entry.
    let keys = gtk4::EventControllerKey::new();
    keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
    {
        let weak = Rc::downgrade(ui);
        keys.connect_key_pressed(move |controller, key, _, state| {
            let Some(ui) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let (Some(view), Some(buffer)) = (ui.view.upgrade(), ui.buffer.upgrade()) else {
                return glib::Propagation::Proceed;
            };
            let in_entry = view
                .root()
                .and_then(|root| root.focus())
                .is_some_and(|focus| focus.is_ancestor(&ui.entry) || focus == ui.entry);
            if !in_entry {
                return glib::Propagation::Proceed;
            }
            let shift = state.contains(gdk::ModifierType::SHIFT_MASK);
            let ctrl = state.contains(gdk::ModifierType::CONTROL_MASK);
            let entry = &ui.entry;
            let (caret, len) = (entry.position(), entry.text().chars().count() as i32);
            let no_selection = entry.selection_bounds().is_none();
            let go = |step: Step, select_all: bool| {
                ui.select_all.set(select_all);
                commit(&ui, &view, &buffer, step);
                glib::Propagation::Stop
            };
            let handled = match key {
                gdk::Key::Tab if !shift && !ctrl => go(Step::Next, true),
                gdk::Key::ISO_Left_Tab | gdk::Key::Tab if !ctrl => go(Step::Prev, true),
                gdk::Key::Return | gdk::Key::KP_Enter if !ctrl => {
                    go(if shift { Step::Up } else { Step::Down }, true)
                }
                gdk::Key::Down if !ctrl && !shift => {
                    let last = ui
                        .active
                        .get()
                        .and_then(|(r, _)| table_here(&buffer).map(|h| r + 1 >= h.table.rows.len()))
                        .unwrap_or(false);
                    if last {
                        leave(&ui, &view, &buffer, true);
                        glib::Propagation::Stop
                    } else {
                        go(Step::Down, false)
                    }
                }
                gdk::Key::Up if !ctrl && !shift => {
                    if ui.active.get().is_some_and(|(r, _)| r == 0) {
                        leave(&ui, &view, &buffer, false);
                        glib::Propagation::Stop
                    } else {
                        go(Step::Up, false)
                    }
                }
                gdk::Key::Right if !ctrl && !shift && no_selection && caret >= len => {
                    go(Step::Next, false)
                }
                gdk::Key::Left if !ctrl && !shift && no_selection && caret == 0 => {
                    go(Step::Prev, false)
                }
                gdk::Key::Escape => {
                    leave(&ui, &view, &buffer, true);
                    glib::Propagation::Stop
                }
                gdk::Key::s | gdk::Key::S if ctrl => {
                    commit(&ui, &view, &buffer, Step::Stay);
                    return glib::Propagation::Proceed;
                }
                // Text shortcuts live in the entry, not in the window's keys.
                gdk::Key::a | gdk::Key::A if ctrl => {
                    entry.select_region(0, -1);
                    glib::Propagation::Stop
                }
                gdk::Key::c
                | gdk::Key::x
                | gdk::Key::v
                | gdk::Key::C
                | gdk::Key::X
                | gdk::Key::V
                    if ctrl && !shift =>
                {
                    if let Some(text) = entry.delegate() {
                        let signal = match key {
                            gdk::Key::c | gdk::Key::C => "copy-clipboard",
                            gdk::Key::x | gdk::Key::X => "cut-clipboard",
                            _ => "paste-clipboard",
                        };
                        text.emit_by_name::<()>(signal, &[]);
                    }
                    glib::Propagation::Stop
                }
                gdk::Key::z | gdk::Key::Z | gdk::Key::y | gdk::Key::Y if ctrl => {
                    let redo = matches!(key, gdk::Key::y | gdk::Key::Y) || shift;
                    if let Some(text) = entry.delegate() {
                        let _ = text
                            .upcast::<gtk4::Widget>()
                            .activate_action(if redo { "text.redo" } else { "text.undo" }, None);
                    }
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            };
            if handled == glib::Propagation::Stop {
                return handled;
            }
            // Everything else is typing: give it to the entry's text.
            let target = ui
                .entry
                .delegate()
                .and_then(|d| d.dynamic_cast::<gtk4::Widget>().ok());
            match target {
                Some(text) if controller.forward(&text) => glib::Propagation::Stop,
                _ => glib::Propagation::Proceed,
            }
        });
    }
    view.add_controller(keys);

    // Clicking another cell (or anywhere): finish this one first.
    let focus = gtk4::EventControllerFocus::new();
    {
        let weak = Rc::downgrade(ui);
        focus.connect_leave(move |_| {
            let Some(ui) = weak.upgrade() else { return };
            if let (Some(view), Some(buffer)) = (ui.view.upgrade(), ui.buffer.upgrade()) {
                commit(&ui, &view, &buffer, Step::Stay);
            }
        });
    }
    entry.add_controller(focus);

    // A click on a painted cell puts the cursor in that cell. The text view
    // would put it at the collapsed source under the pointer, which is not
    // where the cell is.
    let click = gtk4::GestureClick::new();
    click.set_propagation_phase(gtk4::PropagationPhase::Capture);
    click.set_button(gdk::BUTTON_PRIMARY);
    {
        let weak = Rc::downgrade(ui);
        let view_w = view.downgrade();
        click.connect_pressed(move |gesture, _, x, y| {
            let (Some(ui), Some(view)) = (weak.upgrade(), view_w.upgrade()) else {
                return;
            };
            let Some(buffer) = ui.buffer.upgrade() else {
                return;
            };
            let (bx, by) =
                view.window_to_buffer_coords(gtk4::TextWindowType::Widget, x as i32, y as i32);
            if let Some(edge) = ui.edge.get() {
                let (dx, dy) = (bx as f32 - edge.cx, by as f32 - edge.cy);
                if dx.abs() <= EDGE_R + 2.0 && dy.abs() <= EDGE_R + 2.0 {
                    gesture.set_state(gtk4::EventSequenceState::Claimed);
                    add_at_edge(&ui, &view, &buffer, edge);
                    return;
                }
            }
            let Some((line, col)) = view.table_cell_at(bx as f32, by as f32) else {
                return;
            };
            gesture.set_state(gtk4::EventSequenceState::Claimed);
            // Keep what was typed in the cell being left.
            commit(&ui, &view, &buffer, Step::Stay);
            let text = buffer_text(&buffer);
            let Some(iter) = buffer.iter_at_line(line) else {
                return;
            };
            let at = byte_of(&text, iter.offset());
            let Some(block) = blocks::block_at(&text, at).filter(|b| b.kind == BlockKind::Table)
            else {
                return;
            };
            let first = buffer
                .iter_at_offset(crate::selection_ui::chars_before(&text, block.start))
                .line();
            let n = (line - first).max(0) as usize;
            let row = n.saturating_sub(1);
            let Some(anchor) =
                crate::table_edit::cell_anchor(&text[block.start..block.end], row, col)
            else {
                return;
            };
            ui.select_all.set(false);
            buffer.place_cursor(&buffer.iter_at_offset(crate::selection_ui::chars_before(
                &text,
                block.start + anchor,
            )));
            ui.active.set(None);
            refresh(&ui);
        });
    }
    view.add_controller(click);
}

// ---------------------------------------------------------------------------
// "+" on the edges of the cells
// ---------------------------------------------------------------------------

fn hide_edge(ui: &Rc<Ui>) {
    if ui.edge.take().is_some() {
        ui.plus.remove_css_class("shown");
        ui.plus.remove_css_class("hot");
        ui.guide.remove_css_class("shown");
    }
}

/// The row or column edge near buffer point `(px, py)`, if any: a row edge
/// near the left or right side of a table, a column edge near its top or
/// bottom.
fn edge_near(view: &MarkdownView, px: f32, py: f32) -> Option<Edge> {
    let mut best: Option<(f32, Edge)> = None;
    for (header_line, xs, ys) in view.table_boxes() {
        let (left, right) = (*xs.first()?, *xs.last()?);
        let (top, bottom) = (*ys.first()?, *ys.last()?);
        if px < left - EDGE_R - 4.0
            || px > right + EDGE_R + 4.0
            || py < top - EDGE_R - 4.0
            || py > bottom + EDGE_R + 4.0
        {
            continue;
        }
        let mut consider = |dist: f32, edge: Edge| {
            if dist <= EDGE_REACH && best.is_none_or(|(d, _)| dist < d) {
                best = Some((dist, edge));
            }
        };
        // Row edges: only on a body boundary (the header stays on top).
        let near_left = px - left < EDGE_SIDE;
        let near_right = right - px < EDGE_SIDE;
        if near_left || near_right {
            let cx = if near_left { left } else { right };
            for (i, y) in ys.iter().enumerate().skip(1) {
                consider(
                    (py - y).abs(),
                    Edge {
                        kind: EdgeKind::Row,
                        index: i,
                        header_line,
                        cx,
                        cy: *y,
                    },
                );
            }
        }
        // Column edges.
        let near_top = py - top < EDGE_SIDE;
        let near_bottom = bottom - py < EDGE_SIDE;
        if near_top || near_bottom {
            let cy = if near_top { top } else { bottom };
            for (j, x) in xs.iter().enumerate() {
                consider(
                    (px - x).abs(),
                    Edge {
                        kind: EdgeKind::Col,
                        index: j,
                        header_line,
                        cx: *x,
                        cy,
                    },
                );
            }
        }
        // The corners belong to the row edges; give columns a little slack.
        let _ = (right, bottom);
    }
    best.map(|(_, e)| e)
}

fn show_edge(ui: &Rc<Ui>, view: &MarkdownView, edge: Edge, hot: bool) {
    let Some((_, xs, ys)) = view
        .table_boxes()
        .into_iter()
        .find(|(l, _, _)| *l == edge.header_line)
    else {
        return;
    };
    let (left, right) = (xs[0], *xs.last().unwrap());
    let (top, bottom) = (ys[0], *ys.last().unwrap());
    if ui.edge.get() != Some(edge) {
        ui.plus.set_size_request(20, 20);
        view.move_overlay(
            &ui.plus,
            (edge.cx - EDGE_R) as i32,
            (edge.cy - EDGE_R) as i32,
        );
        match edge.kind {
            EdgeKind::Row => {
                ui.guide.set_size_request((right - left) as i32, 2);
                view.move_overlay(&ui.guide, left as i32, (edge.cy - 1.0) as i32);
            }
            EdgeKind::Col => {
                ui.guide.set_size_request(2, (bottom - top) as i32);
                view.move_overlay(&ui.guide, (edge.cx - 1.0) as i32, top as i32);
            }
        }
    }
    ui.edge.set(Some(edge));
    ui.plus.add_css_class("shown");
    ui.guide.add_css_class("shown");
    if hot {
        ui.plus.add_css_class("hot");
    } else {
        ui.plus.remove_css_class("hot");
    }
}

fn connect_edges(ui: &Rc<Ui>, view: &MarkdownView) {
    let motion = gtk4::EventControllerMotion::new();
    motion.set_propagation_phase(gtk4::PropagationPhase::Capture);
    {
        let weak = Rc::downgrade(ui);
        let view_w = view.downgrade();
        motion.connect_motion(move |ctl, x, y| {
            let (Some(ui), Some(view)) = (weak.upgrade(), view_w.upgrade()) else {
                return;
            };
            // Dragging a selection is not hovering.
            if ctl
                .current_event_state()
                .contains(gdk::ModifierType::BUTTON1_MASK)
            {
                hide_edge(&ui);
                return;
            }
            let (bx, by) =
                view.window_to_buffer_coords(gtk4::TextWindowType::Widget, x as i32, y as i32);
            let (bx, by) = (bx as f32, by as f32);
            // Keep the current edge while the pointer is on its circle.
            if let Some(cur) = ui.edge.get() {
                let on = (bx - cur.cx).abs() <= EDGE_R + 2.0 && (by - cur.cy).abs() <= EDGE_R + 2.0;
                if on {
                    show_edge(&ui, &view, cur, true);
                    return;
                }
            }
            match edge_near(&view, bx, by) {
                Some(edge) => {
                    let hot = (bx - edge.cx).abs() <= EDGE_R + 2.0
                        && (by - edge.cy).abs() <= EDGE_R + 2.0;
                    show_edge(&ui, &view, edge, hot);
                }
                None => hide_edge(&ui),
            }
        });
    }
    {
        let weak = Rc::downgrade(ui);
        motion.connect_leave(move |_| {
            if let Some(ui) = weak.upgrade() {
                hide_edge(&ui);
            }
        });
    }
    view.add_controller(motion);
}

/// Insert the row or column at `edge`, then put the entry into the new cell.
fn add_at_edge(ui: &Rc<Ui>, view: &MarkdownView, buffer: &gtksourceview5::Buffer, edge: Edge) {
    commit(ui, view, buffer, Step::Stay);
    let text = buffer_text(buffer);
    let Some(iter) = buffer.iter_at_line(edge.header_line) else {
        return;
    };
    let at = byte_of(&text, iter.offset());
    let Some(block) = blocks::block_at(&text, at).filter(|b| b.kind == BlockKind::Table) else {
        return;
    };
    let Some(mut table) = Table::parse(&text[block.start..block.end]) else {
        return;
    };
    let target = match edge.kind {
        EdgeKind::Row => {
            let i = edge.index.clamp(1, table.rows.len());
            table.insert_row(i);
            (i, 0)
        }
        EdgeKind::Col => {
            let j = edge.index.min(table.cols());
            table.insert_col(j);
            (0, j)
        }
    };
    let md = table.to_markdown();
    let span = cell_span(&md, target.0, target.1).map_or(0, |s| s.0);
    let edit = TextEdit {
        start: block.start,
        end: block.end,
        replacement: md,
        select: (span, span),
    };
    ui.busy.set(true);
    apply_quiet(buffer, &text, &edit);
    ui.busy.set(false);
    ui.select_all.set(false);
    ui.active.set(None);
    hide_edge(ui);
    refresh(ui);
}
