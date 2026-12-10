//! Floating selection toolbar and block menu.
//!
//! Two small overlays living inside the `GtkTextView` (so they scroll with the
//! text and need no popover surface):
//!
//! * a **toolbar** above the selection with bold, italic, underline,
//!   strikethrough, highlight, code, link, image and "clear formatting";
//! * a **block handle** in the left margin of the block under the cursor. It
//!   shows the block type (`¶`, `H2`, `•`…) and opens a menu with Duplicate,
//!   Turn Into, New Paragraph and Delete.
//!
//! All text changes come from `blocks.rs` as a `TextEdit` and are applied as
//! one undoable user action.

use gettextrs::gettext;
use gtk4::prelude::*;
use gtk4::{gio, glib};
use std::cell::Cell;
use std::rc::{Rc, Weak};
use std::time::Duration;

use crate::blocks::{self, BlockKind, Inline, Target, TextEdit};
use crate::markdown_render::MAX_LIVE_BYTES;
use crate::markdown_view::MarkdownView;

/// Languages offered for a fenced code block (label, info string). The
/// editor does not highlight code (see DESIGN.md); the label is for readers,
/// exporters and other tools.
const CODE_LANGUAGES: [(&str, &str); 14] = [
    ("Bash", "bash"),
    ("C", "c"),
    ("C++", "cpp"),
    ("CSS", "css"),
    ("HTML", "html"),
    ("Java", "java"),
    ("JavaScript", "javascript"),
    ("JSON", "json"),
    ("Markdown", "markdown"),
    ("Python", "python"),
    ("Rust", "rust"),
    ("SQL", "sql"),
    ("TypeScript", "typescript"),
    ("YAML", "yaml"),
];

const CSS: &str = "
.scribe-selbar {
    background: @popover_bg_color;
    color: @popover_fg_color;
    border-radius: 11px;
    padding: 3px;
    border: 1px solid alpha(currentColor, 0.12);
    box-shadow: 0 8px 24px alpha(black, 0.16), 0 1px 3px alpha(black, 0.14);
    opacity: 0;
    transition: opacity 160ms ease-out;
}
.scribe-selbar.shown { opacity: 1; }
.scribe-selbar separator { margin: 7px 4px; background: alpha(currentColor, 0.14); min-width: 1px; }
.scribe-selbar button.scribe-selbtn {
    min-width: 30px; min-height: 30px; padding: 0;
    border-radius: 8px; border: none; box-shadow: none; background: none;
    color: alpha(currentColor, 0.78);
    transition: background 140ms ease, color 140ms ease;
}
.scribe-selbar button.scribe-selbtn:hover { background: alpha(currentColor, 0.09); color: currentColor; }
.scribe-selbar button.scribe-selbtn.pressed,
.scribe-selbar button.scribe-selbtn:active { background: alpha(currentColor, 0.17); }
.scribe-selbar button.scribe-selbtn.on { background: alpha(@accent_bg_color, 0.18); color: @accent_color; }
.scribe-selbar button.scribe-selbtn label { font-size: 14px; }
.scribe-selbar button.scribe-selbtn label.mono { font-family: monospace; font-weight: 700; font-size: 12px; }

button.scribe-blockhandle {
    min-width: 30px; min-height: 26px; padding: 0 6px;
    border-radius: 8px; border: none; box-shadow: none; background: none;
    color: alpha(currentColor, 0.62);
    font-size: 13px; font-weight: 700;
    opacity: 0;
    transition: opacity 160ms ease-out, background 140ms ease, color 140ms ease;
}
button.scribe-blockhandle.shown { opacity: 1; }
button.scribe-blockhandle:hover,
button.scribe-blockhandle.pressed,
button.scribe-blockhandle.open { background: alpha(currentColor, 0.10); color: @accent_color; }
";

thread_local! {
    static CSS_INSTALLED: Cell<bool> = const { Cell::new(false) };
}

fn install_css() {
    if CSS_INSTALLED.with(|c| c.get()) {
        return;
    }
    let Some(display) = gtk4::gdk::Display::default() else {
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
// Buffer helpers
// ---------------------------------------------------------------------------

pub(crate) fn buffer_text(buffer: &gtksourceview5::Buffer) -> String {
    buffer
        .text(&buffer.start_iter(), &buffer.end_iter(), true)
        .to_string()
}

pub(crate) fn byte_of(text: &str, chars: i32) -> usize {
    text.char_indices()
        .nth(chars.max(0) as usize)
        .map_or(text.len(), |(i, _)| i)
}

pub(crate) fn chars_before(text: &str, byte: usize) -> i32 {
    text[..byte.min(text.len())].chars().count() as i32
}

/// One undoable change; the selection ends up on `edit.select`.
pub(crate) fn apply_edit(
    buffer: &gtksourceview5::Buffer,
    view: &MarkdownView,
    text: &str,
    edit: &TextEdit,
) {
    let start = chars_before(text, edit.start);
    let end = chars_before(text, edit.end);
    buffer.begin_user_action();
    let mut from = buffer.iter_at_offset(start);
    let mut to = buffer.iter_at_offset(end);
    buffer.delete(&mut from, &mut to);
    let mut at = buffer.iter_at_offset(start);
    buffer.insert(&mut at, &edit.replacement);
    buffer.end_user_action();
    let a = start + chars_before(&edit.replacement, edit.select.0);
    let b = start + chars_before(&edit.replacement, edit.select.1);
    let (ia, ib) = (buffer.iter_at_offset(a), buffer.iter_at_offset(b));
    buffer.select_range(&ib, &ia);
    view.grab_focus();
}

/// Selection as byte offsets, plus the document text.
fn selection(buffer: &gtksourceview5::Buffer) -> Option<(String, usize, usize)> {
    let (s, e) = buffer.selection_bounds()?;
    let text = buffer_text(buffer);
    let (a, b) = (byte_of(&text, s.offset()), byte_of(&text, e.offset()));
    (a < b).then_some((text, a, b))
}

/// Toggle an inline format on the current selection (toolbar and shortcuts).
/// Returns `false` when there is no selection.
pub fn toggle_format(buffer: &gtksourceview5::Buffer, view: &MarkdownView, kind: Inline) -> bool {
    let Some((text, a, b)) = selection(buffer) else {
        return false;
    };
    if let Some(edit) = blocks::toggle_inline(&text, a, b, kind) {
        apply_edit(buffer, view, &text, &edit);
    }
    true
}

fn pointer_pressed(view: &MarkdownView) -> bool {
    view.display()
        .default_seat()
        .and_then(|seat| seat.pointer())
        .is_some_and(|p| {
            p.modifier_state()
                .contains(gtk4::gdk::ModifierType::BUTTON1_MASK)
        })
}

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum BarAction {
    Format(Inline),
    Link,
    Image,
    Clear,
}

struct Ui {
    view: glib::WeakRef<MarkdownView>,
    buffer: glib::WeakRef<gtksourceview5::Buffer>,
    bar: gtk4::Box,
    bar_buttons: Vec<(BarAction, gtk4::Button)>,
    handle: gtk4::Button,
    handle_label: gtk4::Label,
    turn_action: gio::SimpleAction,
    edit_table_action: gio::SimpleAction,
    language_action: gio::SimpleAction,
    /// Does nothing; its enabled state shows the Code Language submenu.
    code_options_action: gio::SimpleAction,
    generation: Cell<u64>,
    block_kind: Cell<Option<BlockKind>>,
}

fn flat_button(tooltip: &str) -> gtk4::Button {
    let button = gtk4::Button::new();
    button.set_focus_on_click(false);
    button.set_tooltip_text(Some(tooltip));
    button.add_css_class("scribe-selbtn");
    button
}

fn icon_button(icon: &str, tooltip: &str) -> gtk4::Button {
    let button = flat_button(tooltip);
    button.set_icon_name(icon);
    button
}

fn label_button(markup: &str, mono: bool, tooltip: &str) -> gtk4::Button {
    let button = flat_button(tooltip);
    let label = gtk4::Label::new(None);
    label.set_markup(markup);
    if mono {
        label.add_css_class("mono");
    }
    button.set_child(Some(&label));
    button
}

/// Installs the toolbar and the block handle on `view`.
pub fn install(view: &MarkdownView, buffer: &gtksourceview5::Buffer) {
    install_css();

    // ---- toolbar -----------------------------------------------------------
    let bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 1);
    bar.add_css_class("scribe-selbar");
    bar.set_can_target(false);
    bar.set_focusable(false);

    let mut bar_buttons: Vec<(BarAction, gtk4::Button)> = Vec::new();
    let mut add = |action: BarAction, button: gtk4::Button, bar: &gtk4::Box| {
        bar.append(&button);
        bar_buttons.push((action, button));
    };
    add(
        BarAction::Format(Inline::Bold),
        label_button("<b>B</b>", false, &gettext("Bold (Ctrl+B)")),
        &bar,
    );
    add(
        BarAction::Format(Inline::Italic),
        label_button("<i>I</i>", false, &gettext("Italic (Ctrl+I)")),
        &bar,
    );
    add(
        BarAction::Format(Inline::Underline),
        label_button("<u>U</u>", false, &gettext("Underline (Ctrl+U)")),
        &bar,
    );
    add(
        BarAction::Format(Inline::Strike),
        label_button("<s>S</s>", false, &gettext("Strikethrough (Ctrl+Shift+X)")),
        &bar,
    );
    add(
        BarAction::Format(Inline::Highlight),
        label_button(
            "<span bgcolor=\"#ffd43b\" bgalpha=\"60%\" weight=\"bold\"> A </span>",
            false,
            &gettext("Highlight (Ctrl+Shift+H)"),
        ),
        &bar,
    );
    add(
        BarAction::Format(Inline::Code),
        label_button("&lt;/&gt;", true, &gettext("Inline code (Ctrl+K)")),
        &bar,
    );
    bar.append(&gtk4::Separator::new(gtk4::Orientation::Vertical));
    add(
        BarAction::Link,
        icon_button("insert-link-symbolic", &gettext("Link")),
        &bar,
    );
    add(
        BarAction::Image,
        icon_button("insert-image-symbolic", &gettext("Image")),
        &bar,
    );
    bar.append(&gtk4::Separator::new(gtk4::Orientation::Vertical));
    add(
        BarAction::Clear,
        icon_button("edit-clear-all-symbolic", &gettext("Clear formatting")),
        &bar,
    );
    view.add_overlay(&bar, 0, 0);

    // ---- block handle ------------------------------------------------------
    let handle = gtk4::Button::new();
    handle.add_css_class("scribe-blockhandle");
    handle.set_focus_on_click(false);
    handle.set_can_target(false);
    handle.set_tooltip_text(Some(&gettext("Block options")));
    let handle_label = gtk4::Label::new(Some("¶"));
    handle.set_child(Some(&handle_label));
    view.add_overlay(&handle, 0, 0);

    // Menu: Duplicate / Turn Into ▸ / New Paragraph — Delete.
    let menu = gio::Menu::new();
    let main = gio::Menu::new();
    let accel = |item: &gio::MenuItem, keys: &str| {
        item.set_attribute_value("accel", Some(&keys.to_variant()));
    };
    let edit_table = gio::MenuItem::new(Some(&gettext("Edit Table…")), Some("block.edit-table"));
    accel(&edit_table, "<Ctrl><Shift>e");
    // Only offered on tables, not shown greyed everywhere else.
    edit_table.set_attribute_value("hidden-when", Some(&"action-disabled".to_variant()));
    main.append_item(&edit_table);
    let duplicate = gio::MenuItem::new(Some(&gettext("Duplicate")), Some("block.duplicate"));
    accel(&duplicate, "<Ctrl><Shift>d");
    main.append_item(&duplicate);
    let turn = gio::Menu::new();
    let targets: Vec<(String, Target)> = [
        (gettext("Paragraph"), Target::Paragraph),
        (gettext("Heading 1"), Target::Heading(1)),
        (gettext("Heading 2"), Target::Heading(2)),
        (gettext("Heading 3"), Target::Heading(3)),
        (gettext("Heading 4"), Target::Heading(4)),
        (gettext("Heading 5"), Target::Heading(5)),
        (gettext("Heading 6"), Target::Heading(6)),
        (gettext("Quote"), Target::Quote),
        (gettext("Bulleted list"), Target::Bullets),
        (gettext("Numbered list"), Target::Numbered),
        (gettext("Task list"), Target::Tasks),
        (gettext("Code block"), Target::Code),
    ]
    .into_iter()
    .collect();
    for (label, target) in &targets {
        let item = gio::MenuItem::new(Some(label), None);
        item.set_action_and_target_value(Some("block.turn"), Some(&target.id().to_variant()));
        turn.append_item(&item);
    }
    main.append_submenu(Some(&gettext("Turn Into")), &turn);
    let new_paragraph =
        gio::MenuItem::new(Some(&gettext("New Paragraph")), Some("block.new-paragraph"));
    accel(&new_paragraph, "<Ctrl><Shift>Return");
    main.append_item(&new_paragraph);
    let move_up = gio::MenuItem::new(Some(&gettext("Move Up")), Some("block.move-up"));
    accel(&move_up, "<Alt>Up");
    main.append_item(&move_up);
    let move_down = gio::MenuItem::new(Some(&gettext("Move Down")), Some("block.move-down"));
    accel(&move_down, "<Alt>Down");
    main.append_item(&move_down);
    let languages = gio::Menu::new();
    let none = gio::MenuItem::new(Some(&gettext("None")), None);
    none.set_action_and_target_value(Some("block.language"), Some(&"".to_variant()));
    languages.append_item(&none);
    for (label, id) in CODE_LANGUAGES {
        let item = gio::MenuItem::new(Some(label), None);
        item.set_action_and_target_value(Some("block.language"), Some(&id.to_variant()));
        languages.append_item(&item);
    }
    let language_menu = gio::MenuItem::new_submenu(Some(&gettext("Code Language")), &languages);
    language_menu.set_attribute_value("action", Some(&"block.code-options".to_variant()));
    language_menu.set_attribute_value("hidden-when", Some(&"action-disabled".to_variant()));
    main.append_item(&language_menu);
    menu.append_section(None, &main);
    let danger = gio::Menu::new();
    let delete = gio::MenuItem::new(Some(&gettext("Delete")), Some("block.delete"));
    accel(&delete, "<Ctrl><Shift>BackSpace");
    danger.append_item(&delete);
    menu.append_section(None, &danger);

    let popover = gtk4::PopoverMenu::from_model(Some(&menu));
    popover.set_parent(&handle);
    popover.set_has_arrow(false);
    popover.set_position(gtk4::PositionType::Bottom);
    popover.set_halign(gtk4::Align::Start);
    {
        let handle = handle.clone();
        popover.connect_closed(move |_| handle.remove_css_class("open"));
    }
    {
        // The press is claimed here (left to the text view it would move the
        // cursor and drop the selection) but the menu opens on *release*,
        // and only if the pointer is still over the handle.
        let popover = popover.clone();
        let button = handle.clone();
        let press = gtk4::GestureClick::new();
        press.set_propagation_phase(gtk4::PropagationPhase::Capture);
        press.set_button(gtk4::gdk::BUTTON_PRIMARY);
        {
            let button = button.clone();
            press.connect_pressed(move |gesture, _, _, _| {
                gesture.set_state(gtk4::EventSequenceState::Claimed);
                button.add_css_class("pressed");
            });
        }
        {
            let button = button.clone();
            press.connect_released(move |_, _, x, y| {
                button.remove_css_class("pressed");
                if button.contains(x, y) {
                    button.add_css_class("open");
                    popover.popup();
                }
            });
        }
        {
            let button = button.clone();
            press.connect_cancel(move |_, _| button.remove_css_class("pressed"));
        }
        handle.add_controller(press);
    }
    {
        let popover = popover.clone();
        handle.connect_destroy(move |_| popover.unparent());
    }

    let turn_action = gio::SimpleAction::new("turn", Some(glib::VariantTy::STRING));
    let ui = Rc::new(Ui {
        view: view.downgrade(),
        buffer: buffer.downgrade(),
        bar,
        bar_buttons,
        handle,
        handle_label,
        turn_action,
        edit_table_action: gio::SimpleAction::new("edit-table", None),
        language_action: gio::SimpleAction::new("language", Some(glib::VariantTy::STRING)),
        code_options_action: gio::SimpleAction::new("code-options", None),
        generation: Cell::new(0),
        block_kind: Cell::new(None),
    });

    connect_toolbar(&ui);
    connect_block_actions(&ui, view);
    connect_shortcuts(&ui, view);

    // ---- refresh triggers --------------------------------------------------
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
    if let Some(hadj) = view.hadjustment() {
        let ui = ui.clone();
        hadj.connect_page_size_notify(move |_| schedule(&ui, 120));
    }
    {
        let ui = ui.clone();
        view.connect_map(move |_| schedule(&ui, 200));
    }
}

/// Index of the bar button under the point `(x, y)` (bar coordinates).
fn button_at(ui: &Ui, x: f64, y: f64) -> Option<usize> {
    let target = ui.bar.pick(x, y, gtk4::PickFlags::DEFAULT)?;
    ui.bar_buttons.iter().position(|(_, button)| {
        target == *button.upcast_ref::<gtk4::Widget>() || target.is_ancestor(button)
    })
}

fn connect_toolbar(ui: &Rc<Ui>) {
    // Buttons act on *release*, like any button, but the press is claimed in
    // the capture phase: a normal click would first reach the text view,
    // which moves the cursor and drops the very selection the button is meant
    // to format. Releasing somewhere else than the pressed button cancels.
    let gesture = gtk4::GestureClick::new();
    gesture.set_propagation_phase(gtk4::PropagationPhase::Capture);
    gesture.set_button(gtk4::gdk::BUTTON_PRIMARY);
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
                ui.bar_buttons[i].1.add_css_class("pressed");
            }
        });
    }
    {
        let weak: Weak<Ui> = Rc::downgrade(ui);
        let pressed = pressed.clone();
        gesture.connect_released(move |_, _, x, y| {
            let Some(ui) = weak.upgrade() else { return };
            let Some(down) = pressed.take() else { return };
            ui.bar_buttons[down].1.remove_css_class("pressed");
            if button_at(&ui, x, y) != Some(down) {
                return;
            }
            let action = ui.bar_buttons[down].0;
            let (Some(view), Some(buffer)) = (ui.view.upgrade(), ui.buffer.upgrade()) else {
                return;
            };
            let Some((text, a, b)) = selection(&buffer) else {
                return;
            };
            let edit = match action {
                BarAction::Format(kind) => blocks::toggle_inline(&text, a, b, kind),
                BarAction::Link => Some(blocks::make_link(&text, a, b, false)),
                BarAction::Image => Some(blocks::make_link(&text, a, b, true)),
                BarAction::Clear => blocks::clear_inline(&text, a, b),
            };
            if let Some(edit) = edit {
                apply_edit(&buffer, &view, &text, &edit);
            }
            schedule(&ui, 30);
        });
    }
    {
        let weak: Weak<Ui> = Rc::downgrade(ui);
        gesture.connect_cancel(move |_, _| {
            let Some(ui) = weak.upgrade() else { return };
            if let Some(i) = pressed.take() {
                ui.bar_buttons[i].1.remove_css_class("pressed");
            }
        });
    }
    ui.bar.add_controller(gesture);
}

/// The block under the cursor together with the document text.
fn current_block(buffer: &gtksourceview5::Buffer) -> Option<(String, blocks::Block)> {
    let text = buffer_text(buffer);
    if text.len() > MAX_LIVE_BYTES {
        return None;
    }
    let cursor = byte_of(&text, buffer.cursor_position());
    let block = blocks::block_at(&text, cursor)?;
    Some((text, block))
}

fn connect_block_actions(ui: &Rc<Ui>, view: &MarkdownView) {
    let group = gio::SimpleActionGroup::new();

    let run = |name: &str,
               ui: &Rc<Ui>,
               edit: fn(&str, &blocks::Block) -> TextEdit|
     -> gio::SimpleAction {
        let action = gio::SimpleAction::new(name, None);
        let weak = Rc::downgrade(ui);
        action.connect_activate(move |_, _| {
            let Some(ui) = weak.upgrade() else { return };
            let (Some(view), Some(buffer)) = (ui.view.upgrade(), ui.buffer.upgrade()) else {
                return;
            };
            if let Some((text, block)) = current_block(&buffer) {
                apply_edit(&buffer, &view, &text, &edit(&text, &block));
            }
        });
        action
    };
    group.add_action(&run("duplicate", ui, blocks::duplicate));
    group.add_action(&run("new-paragraph", ui, blocks::new_paragraph_after));
    group.add_action(&run("delete", ui, blocks::delete));

    let turn = ui.turn_action.clone();
    let weak = Rc::downgrade(ui);
    turn.connect_activate(move |_, param| {
        let Some(ui) = weak.upgrade() else { return };
        let (Some(view), Some(buffer)) = (ui.view.upgrade(), ui.buffer.upgrade()) else {
            return;
        };
        let Some(target) = param.and_then(|p| p.str()).and_then(Target::from_id) else {
            return;
        };
        if let Some((text, block)) = current_block(&buffer) {
            if let Some(edit) = blocks::turn_into(&text, &block, target) {
                apply_edit(&buffer, &view, &text, &edit);
            }
        }
    });
    group.add_action(&turn);

    let edit_table = ui.edit_table_action.clone();
    let weak = Rc::downgrade(ui);
    edit_table.connect_activate(move |_, _| {
        let Some(ui) = weak.upgrade() else { return };
        if let (Some(view), Some(buffer)) = (ui.view.upgrade(), ui.buffer.upgrade()) {
            crate::insert_ui::edit_table(&view, &buffer);
        }
    });
    group.add_action(&edit_table);

    for (name, delta) in [("move-up", -1isize), ("move-down", 1)] {
        let action = gio::SimpleAction::new(name, None);
        let weak = Rc::downgrade(ui);
        action.connect_activate(move |_, _| {
            let Some(ui) = weak.upgrade() else { return };
            let (Some(view), Some(buffer)) = (ui.view.upgrade(), ui.buffer.upgrade()) else {
                return;
            };
            if let Some((text, block)) = current_block(&buffer) {
                let cursor = byte_of(&text, buffer.cursor_position());
                if let Some(edit) = blocks::move_block(&text, &block, cursor, delta) {
                    apply_edit(&buffer, &view, &text, &edit);
                    // apply_edit selects; a plain caret is what moving needs.
                    let caret = buffer.iter_at_offset(buffer.cursor_position());
                    buffer.place_cursor(&caret);
                }
            }
        });
        group.add_action(&action);
    }

    let language = ui.language_action.clone();
    let weak = Rc::downgrade(ui);
    language.connect_activate(move |_, param| {
        let Some(ui) = weak.upgrade() else { return };
        let (Some(view), Some(buffer)) = (ui.view.upgrade(), ui.buffer.upgrade()) else {
            return;
        };
        let lang = param.and_then(|p| p.str()).unwrap_or("");
        if let Some((text, block)) = current_block(&buffer) {
            if let Some(edit) = blocks::set_code_language(&text, &block, lang) {
                apply_edit(&buffer, &view, &text, &edit);
            }
        }
    });
    group.add_action(&language);
    group.add_action(&ui.code_options_action);
    view.insert_action_group("block", Some(&group));
}

fn connect_shortcuts(ui: &Rc<Ui>, view: &MarkdownView) {
    // Formats without a window-level shortcut.
    let group = gio::SimpleActionGroup::new();
    for (name, kind) in [
        ("underline", Inline::Underline),
        ("strike", Inline::Strike),
        ("highlight", Inline::Highlight),
    ] {
        let action = gio::SimpleAction::new(name, None);
        let weak = Rc::downgrade(ui);
        action.connect_activate(move |_, _| {
            let Some(ui) = weak.upgrade() else { return };
            if let (Some(view), Some(buffer)) = (ui.view.upgrade(), ui.buffer.upgrade()) {
                toggle_format(&buffer, &view, kind);
            }
        });
        group.add_action(&action);
    }
    view.insert_action_group("format", Some(&group));

    let controller = gtk4::ShortcutController::new();
    controller.set_propagation_phase(gtk4::PropagationPhase::Capture);
    let ctrl = gtk4::gdk::ModifierType::CONTROL_MASK;
    let shift = gtk4::gdk::ModifierType::SHIFT_MASK;
    for (key, mods, action) in [
        (gtk4::gdk::Key::u, ctrl, "format.underline"),
        (gtk4::gdk::Key::x, ctrl | shift, "format.strike"),
        (gtk4::gdk::Key::h, ctrl | shift, "format.highlight"),
        (gtk4::gdk::Key::d, ctrl | shift, "block.duplicate"),
        (gtk4::gdk::Key::Return, ctrl | shift, "block.new-paragraph"),
        (gtk4::gdk::Key::BackSpace, ctrl | shift, "block.delete"),
        (
            gtk4::gdk::Key::Up,
            gtk4::gdk::ModifierType::ALT_MASK,
            "block.move-up",
        ),
        (
            gtk4::gdk::Key::Down,
            gtk4::gdk::ModifierType::ALT_MASK,
            "block.move-down",
        ),
    ] {
        controller.add_shortcut(gtk4::Shortcut::new(
            Some(gtk4::KeyvalTrigger::new(key, mods)),
            Some(gtk4::NamedAction::new(action)),
        ));
    }
    view.add_controller(controller);
}

// ---------------------------------------------------------------------------
// Placement
// ---------------------------------------------------------------------------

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

fn refresh(ui: &Rc<Ui>) {
    let (Some(view), Some(buffer)) = (ui.view.upgrade(), ui.buffer.upgrade()) else {
        return;
    };
    if !view.is_mapped() {
        return;
    }
    let selected = buffer
        .selection_bounds()
        .filter(|(s, e)| !buffer.text(s, e, true).trim().is_empty());
    if selected.is_some() && pointer_pressed(&view) {
        // Still dragging: wait for the button to come up.
        schedule(ui, 120);
        return;
    }
    refresh_bar(ui, &view, &buffer, selected);
    refresh_handle(ui, &view, &buffer, selected.is_some());
}

fn show(widget: &impl IsA<gtk4::Widget>, visible: bool) {
    if visible {
        widget.add_css_class("shown");
    } else {
        widget.remove_css_class("shown");
    }
    widget.set_can_target(visible);
}

fn refresh_bar(
    ui: &Ui,
    view: &MarkdownView,
    buffer: &gtksourceview5::Buffer,
    selected: Option<(gtk4::TextIter, gtk4::TextIter)>,
) {
    let Some((start, end)) = selected else {
        show(&ui.bar, false);
        return;
    };

    // Which formats are on right now.
    if let Some((text, a, b)) = selection(buffer) {
        for (action, button) in &ui.bar_buttons {
            if let BarAction::Format(kind) = action {
                if blocks::is_active(&text, a, b, *kind) {
                    button.add_css_class("on");
                } else {
                    button.remove_css_class("on");
                }
            }
        }
    }

    let (_, bar) = ui.bar.preferred_size();
    let (bar_w, bar_h) = (bar.width(), bar.height());
    let first = view.iter_location(&start);
    let last = view.iter_location(&end);
    let gap = 10;
    let mut x = if first.y() == last.y() {
        (first.x() + last.x()) / 2 - bar_w / 2
    } else {
        first.x()
    };
    let width = view.width();
    if width > bar_w + 8 {
        x = x.clamp(4, width - bar_w - 4);
    }
    // Above the selection; below it when there is no room at the top.
    let mut y = first.y() - bar_h - gap;
    if y < 4 {
        y = last.y() + last.height() + gap;
    }
    view.move_overlay(&ui.bar, x, y);
    show(&ui.bar, true);
}

fn refresh_handle(
    ui: &Ui,
    view: &MarkdownView,
    buffer: &gtksourceview5::Buffer,
    has_selection: bool,
) {
    let block = if has_selection {
        None
    } else {
        current_block(buffer)
    };
    let Some((text, block)) = block else {
        show(&ui.handle, false);
        ui.block_kind.set(None);
        return;
    };
    let (_, handle) = ui.handle.preferred_size();
    let left = view.left_margin();
    if left < handle.width() + 14 {
        // Narrow window: no room in the margin.
        show(&ui.handle, false);
        return;
    }
    let label = match block.kind {
        // A labelled fence shows its language, like the type of any block.
        BlockKind::Code => match blocks::code_language(&text, &block) {
            lang if !lang.is_empty() => lang.chars().take(8).collect(),
            _ => block.kind.label(),
        },
        _ => block.kind.label(),
    };
    ui.handle_label.set_text(&label);
    ui.block_kind.set(Some(block.kind));
    ui.turn_action.set_enabled(block.kind.convertible());
    ui.edit_table_action
        .set_enabled(block.kind == BlockKind::Table);
    ui.language_action
        .set_enabled(block.kind == BlockKind::Code);
    ui.code_options_action
        .set_enabled(block.kind == BlockKind::Code);

    let first_line = buffer.iter_at_offset(chars_before(&text, block.start));
    let rect = view.iter_location(&first_line);
    let x = left - handle.width() - 10;
    let y = rect.y() + (rect.height() - handle.height()) / 2;
    view.move_overlay(&ui.handle, x, y.max(0));
    show(&ui.handle, true);
}
