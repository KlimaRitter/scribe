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
use std::cell::Cell;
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
        buffer.select_range(&buffer.iter_at_offset(b), &buffer.iter_at_offset(a));
        view.grab_focus();
        return;
    }
    let edit = TextEdit {
        start: here.block.start,
        end: here.block.end,
        replacement: md,
        select: span,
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
// Tab / Shift+Tab
// ---------------------------------------------------------------------------

fn tab_in_table(view: &MarkdownView, buffer: &gtksourceview5::Buffer, back: bool) -> bool {
    let Some(here) = table_here(buffer) else {
        return false;
    };
    let mut table = here.table.clone();
    let target = match table.step(here.row, here.col, back) {
        Some(t) => t,
        None if back => (here.row, here.col),
        None => {
            let at = table.rows.len();
            table.insert_row(at);
            (at, 0)
        }
    };
    write_back(view, buffer, &here, &table, target);
    true
}

// ---------------------------------------------------------------------------
// The floating bar
// ---------------------------------------------------------------------------

struct Ui {
    view: glib::WeakRef<MarkdownView>,
    buffer: glib::WeakRef<gtksourceview5::Buffer>,
    bar: gtk4::Box,
    buttons: Vec<(Act, gtk4::Button)>,
    generation: Cell<u32>,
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

    let ui = Rc::new(Ui {
        view: view.downgrade(),
        buffer: buffer.downgrade(),
        bar,
        buttons,
        generation: Cell::new(0),
    });
    connect_bar(&ui);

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
        buffer.connect_changed(move |_| schedule(&ui, 140));
    }
    {
        let ui = ui.clone();
        view.connect_left_margin_notify(move |_| schedule(&ui, 60));
    }
    {
        let ui = ui.clone();
        view.connect_map(move |_| schedule(&ui, 200));
    }

    // Tab walks the cells. Capture phase, so the text view never sees it.
    let keys = gtk4::EventControllerKey::new();
    keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
    {
        let view_w = view.downgrade();
        let buffer_w = buffer.downgrade();
        keys.connect_key_pressed(move |_, key, _, state| {
            let back = key == gdk::Key::ISO_Left_Tab
                || (key == gdk::Key::Tab && state.contains(gdk::ModifierType::SHIFT_MASK));
            if (key != gdk::Key::Tab && !back)
                || state.intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK)
            {
                return glib::Propagation::Proceed;
            }
            let (Some(view), Some(buffer)) = (view_w.upgrade(), buffer_w.upgrade()) else {
                return glib::Propagation::Proceed;
            };
            if tab_in_table(&view, &buffer, back) {
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
    }
    view.add_controller(keys);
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
    view.move_overlay(&ui.bar, view.left_margin().max(0), y);
    set_shown(&ui.bar, true);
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
