//! Native interactive GPUI form controls:
//! - Full text input (`<TextField>`, `<SecureField>`, `<TextEditor>`, Prompt dialog input,
//!   and `.searchable(...)` bar) with caret rendering, Left/Right/Home/End navigation,
//!   Backspace/Delete, `⌘C`/`⌘X`/`⌘V`/`⌘A` clipboard & OS Edit actions, Enter newlines in
//!   `<TextEditor>`, `CursorStyle::IBeam`, focus ring, and strict `disabled`/`readonly` enforcement.
//! - Continuous/stepped mouse-down + drag `<Slider>` with track bounds measurement & thumb knob.
//! - Dropdown `<Picker>` with floating selectable popup menu (supporting `options` & `<Option>` children).
//! - Visual sliding-pill `<Toggle>`/`<Switch>`, crisp `<Checkbox>`, mutually exclusive `<Radio>`,
//!   and `<Stepper>`.

use std::sync::{Arc, Mutex};

use fyre_bridge::{
    FyreControlState, FyreDiagnostic, FyreInputEvent, FyreInteractionStates, FyreNodeId, FyreTabId,
    GeometrySnapshot, utf8_byte_offset_to_utf16,
};
use gpui::{
    AnyElement, App, Bounds, ClipboardItem, CursorStyle, ElementId, FocusHandle, FontWeight, Hsla,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement, Pixels, Rgba, StatefulInteractiveElement, Styled, Window, canvas,
    deferred, div, px, relative,
};

use crate::modifiers::GpuiResolvedStyle;
use crate::renderer::{
    FyreRenderCallbacks, GpuiHandleCache, GpuiThemePalette, attach_geometry_probe_to,
    bounds_to_rect,
};
use crate::safe_attributes::SafeAttributes;
use crate::store::{FyreNode, FyreNodeStore};

/// Native GPUI Edit menu actions handled directly by focused Fyre text inputs & prompt dialogs.
pub mod edit_actions {
    gpui::actions!(fyre_edit, [Cut, Copy, Paste, SelectAll]);
}

pub use edit_actions::{Copy as FyreCopy, Cut as FyreCut, Paste as FyrePaste, SelectAll as FyreSelectAll};

/// Persistent UTF-8-safe cursor & selection state for an interactive text input or prompt dialog.
#[derive(Debug, Clone, Default)]
pub struct TextInputState {
    pub text: String,
    /// Cursor position in Unicode scalar (`char`) units (`0..=text.chars().count()`).
    pub cursor: usize,
    /// When true, all text is selected (via `⌘A` / Select All) and the next edit replaces it.
    pub select_all: bool,
}

impl TextInputState {
    #[must_use]
    pub fn new(initial: String) -> Self {
        let cursor = initial.chars().count();
        Self { text: initial, cursor, select_all: false }
    }

    /// Synchronizes external committed value without clobbering cursor position if unchanged.
    pub fn sync_external(&mut self, committed: &str) {
        if self.text != committed {
            self.text = committed.to_owned();
            let len = self.text.chars().count();
            self.cursor = self.cursor.min(len);
            self.select_all = false;
        }
    }

    #[must_use]
    pub fn char_len(&self) -> usize {
        self.text.chars().count()
    }

    /// Computes UTF-16 code-unit `(selection_start, selection_end)` for wire `FyreControlState::Text`.
    #[must_use]
    pub fn selection_utf16(&self) -> (i32, i32) {
        if self.select_all {
            let end = utf8_byte_offset_to_utf16(&self.text, self.text.len());
            (0, end)
        } else {
            let byte_idx = self.byte_index_for_char(self.cursor);
            let pos = utf8_byte_offset_to_utf16(&self.text, byte_idx);
            (pos, pos)
        }
    }

    fn byte_index_for_char(&self, char_idx: usize) -> usize {
        self.text
            .char_indices()
            .nth(char_idx)
            .map_or(self.text.len(), |(byte_idx, _)| byte_idx)
    }

    pub fn move_left(&mut self) {
        if self.select_all {
            self.select_all = false;
            self.cursor = 0;
        } else {
            self.cursor = self.cursor.saturating_sub(1);
        }
    }

    pub fn move_right(&mut self) {
        let len = self.char_len();
        if self.select_all {
            self.select_all = false;
            self.cursor = len;
        } else {
            self.cursor = (self.cursor + 1).min(len);
        }
    }

    pub fn move_home(&mut self) {
        self.select_all = false;
        self.cursor = 0;
    }

    pub fn move_end(&mut self) {
        self.select_all = false;
        self.cursor = self.char_len();
    }

    pub fn select_all_text(&mut self) {
        self.select_all = !self.text.is_empty();
        self.cursor = self.char_len();
    }

    pub fn insert_str(&mut self, s: &str) {
        if self.select_all {
            self.text.clear();
            self.cursor = 0;
            self.select_all = false;
        }
        let byte_idx = self.byte_index_for_char(self.cursor);
        self.text.insert_str(byte_idx, s);
        self.cursor += s.chars().count();
    }

    pub fn backspace(&mut self) -> bool {
        if self.select_all {
            self.text.clear();
            self.cursor = 0;
            self.select_all = false;
            return true;
        }
        if self.cursor == 0 {
            return false;
        }
        let start = self.byte_index_for_char(self.cursor - 1);
        let end = self.byte_index_for_char(self.cursor);
        self.text.replace_range(start..end, "");
        self.cursor -= 1;
        true
    }

    pub fn delete_forward(&mut self) -> bool {
        if self.select_all {
            self.text.clear();
            self.cursor = 0;
            self.select_all = false;
            return true;
        }
        let len = self.char_len();
        if self.cursor >= len {
            return false;
        }
        let start = self.byte_index_for_char(self.cursor);
        let end = self.byte_index_for_char(self.cursor + 1);
        self.text.replace_range(start..end, "");
        true
    }

    pub fn cut_all(&mut self) -> String {
        let taken = std::mem::take(&mut self.text);
        self.cursor = 0;
        self.select_all = false;
        taken
    }
}

/// Persistent drag & track-bounds state for interactive `<Slider>` controls.
#[derive(Debug, Clone, Default)]
pub struct SliderDragState {
    pub dragging: bool,
    pub track_bounds: Option<Bounds<Pixels>>,
}

/// Computes a snapped slider value from a window-space pointer X coordinate and track bounds.
#[must_use]
pub fn slider_value_from_x(
    pointer_x: Pixels,
    bounds: Bounds<Pixels>,
    min_v: f64,
    max_v: f64,
    step: f64,
) -> f64 {
    let width = f64::from(f32::from(bounds.size.width));
    if width <= 1.0 || (max_v - min_v).abs() <= f64::EPSILON {
        return min_v;
    }
    let rel_x = f64::from(f32::from(pointer_x - bounds.origin.x));
    let ratio = (rel_x / width).clamp(0.0, 1.0);
    let raw = min_v + ratio * (max_v - min_v);
    if step > 0.0 && step.is_finite() {
        let steps = ((raw - min_v) / step).round();
        (min_v + steps * step).clamp(min_v, max_v)
    } else {
        raw.clamp(min_v, max_v)
    }
}

/// Callback fired when a text input gains focus.
pub type TextFocusCallback = Arc<dyn Fn(&mut Window, &mut App) + Send + Sync>;
/// Callback fired when a text input value changes or is submitted.
pub type TextValueCallback = Arc<dyn Fn(String, &mut Window, &mut App) + Send + Sync>;

/// Renders a standalone editable GPUI text input (shared by `<TextField>`, `<SecureField>`,
/// `<TextEditor>`, `.searchable(...)`, and FIFO Prompt dialogs).
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn render_interactive_text_input(
    element_id: ElementId,
    state_arc: Arc<Mutex<TextInputState>>,
    focus_handle: FocusHandle,
    placeholder: String,
    is_secure: bool,
    is_editor: bool,
    disabled: bool,
    readonly: bool,
    style: Option<&GpuiResolvedStyle>,
    palette: GpuiThemePalette,
    geometry_probe: Option<(FyreNodeId, i64, Arc<GeometrySnapshot>)>,
    on_focus: Option<TextFocusCallback>,
    on_change: TextValueCallback,
    on_submit: Option<TextValueCallback>,
    window: &mut Window,
) -> AnyElement {
    let is_focused = !disabled && focus_handle.is_focused(window);
    let snapshot = state_arc.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();

    let display_content = render_text_with_caret(
        &snapshot,
        &placeholder,
        is_secure,
        is_editor,
        is_focused,
        palette,
    );

    let border_col = if is_focused { palette.accent } else { palette.border };
    let mut el = div()
        .flex()
        .flex_col()
        .justify_center()
        .px(px(10.0))
        .py(px(if is_editor { 8.0 } else { 7.0 }))
        .min_h(px(if is_editor { 80.0 } else { 34.0 }))
        .w_full()
        .bg(palette.surface_alt)
        .border(px(if is_focused { 2.0 } else { 1.0 }))
        .border_color(border_col)
        .rounded(px(7.0))
        .text_size(px(13.0))
        .text_color(palette.text_primary)
        .overflow_hidden()
        .child(display_content);

    if disabled {
        el = el.opacity(0.48);
    } else {
        el = el.cursor(CursorStyle::IBeam);
    }
    if let Some(st) = style {
        el = st.apply_to_div(el);
    }

    let mut stateful = el.id(element_id);
    if !disabled {
        stateful = stateful.track_focus(&focus_handle);
    }

    if let Some((nid, z, geo)) = geometry_probe {
        stateful = attach_geometry_probe_to(stateful, nid, z, Some(snapshot.text), geo);
    }

    if disabled {
        return stateful.into_any_element();
    }

    // Focus on click/mouse-down (so typing starts immediately).
    let fh_click = focus_handle.clone();
    let st_click = Arc::clone(&state_arc);
    let on_focus_cb = on_focus;
    stateful = stateful.on_mouse_down(MouseButton::Left, move |_ev: &MouseDownEvent, w, cx| {
        fh_click.focus(w);
        {
            let mut st = st_click.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            st.select_all = false;
            st.cursor = st.char_len();
        }
        if let Some(ref cb) = on_focus_cb {
            cb(w, cx);
        }
        w.refresh();
    });

    // Native Edit menu / OS shortcut actions (`⌘A`, `⌘C`, `⌘X`, `⌘V`).
    {
        let st_sel = Arc::clone(&state_arc);
        stateful = stateful.on_action(move |_: &FyreSelectAll, w, _cx| {
            let mut st = st_sel.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            st.select_all_text();
            w.refresh();
        });
    }
    {
        let st_copy = Arc::clone(&state_arc);
        stateful = stateful.on_action(move |_: &FyreCopy, _w, cx| {
            if !is_secure {
                let txt = st_copy
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .text
                    .clone();
                cx.write_to_clipboard(ClipboardItem::new_string(txt));
            }
        });
    }
    {
        let st_cut = Arc::clone(&state_arc);
        let on_chg = Arc::clone(&on_change);
        stateful = stateful.on_action(move |_: &FyreCut, w, cx| {
            if readonly || is_secure {
                return;
            }
            let (cut_text, new_text) = {
                let mut st = st_cut.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                let cut = st.cut_all();
                (cut, st.text.clone())
            };
            cx.write_to_clipboard(ClipboardItem::new_string(cut_text));
            on_chg(new_text, w, cx);
            w.refresh();
        });
    }
    {
        let st_paste = Arc::clone(&state_arc);
        let on_chg = Arc::clone(&on_change);
        stateful = stateful.on_action(move |_: &FyrePaste, w, cx| {
            if readonly {
                return;
            }
            if let Some(clip) = cx.read_from_clipboard().and_then(|i| i.text()) {
                let sanitized = if is_editor {
                    clip.replace("\r\n", "\n")
                } else {
                    clip.replace(['\r', '\n'], " ")
                };
                let new_text = {
                    let mut st = st_paste.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    st.insert_str(&sanitized);
                    st.text.clone()
                };
                on_chg(new_text, w, cx);
                w.refresh();
            }
        });
    }

    // Full key-down editing handler (arrows, Home/End, Backspace/Delete, Enter, Cmd/Ctrl shortcuts, printable text).
    let st_key = Arc::clone(&state_arc);
    let on_chg_key = on_change;
    let on_sub_key = on_submit;
    stateful = stateful.on_key_down(move |ev: &KeyDownEvent, w, cx| {
        let key = ev.keystroke.key.as_str();
        let mods = &ev.keystroke.modifiers;
        let cmd = mods.platform || mods.control;

        if cmd {
            match key {
                "a" => {
                    let mut st = st_key.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    st.select_all_text();
                    cx.stop_propagation();
                    w.refresh();
                    return;
                }
                "c" => {
                    if !is_secure {
                        let txt = st_key
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .text
                            .clone();
                        cx.write_to_clipboard(ClipboardItem::new_string(txt));
                    }
                    cx.stop_propagation();
                    return;
                }
                "x" => {
                    if !readonly && !is_secure {
                        let (cut_text, new_text) = {
                            let mut st =
                                st_key.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                            let cut = st.cut_all();
                            (cut, st.text.clone())
                        };
                        cx.write_to_clipboard(ClipboardItem::new_string(cut_text));
                        on_chg_key(new_text, w, cx);
                        w.refresh();
                    }
                    cx.stop_propagation();
                    return;
                }
                "v" => {
                    if !readonly
                        && let Some(clip) = cx.read_from_clipboard().and_then(|i| i.text())
                    {
                        let sanitized = if is_editor {
                            clip.replace("\r\n", "\n")
                        } else {
                            clip.replace(['\r', '\n'], " ")
                        };
                        let new_text = {
                            let mut st =
                                st_key.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                            st.insert_str(&sanitized);
                            st.text.clone()
                        };
                        on_chg_key(new_text, w, cx);
                        w.refresh();
                    }
                    cx.stop_propagation();
                    return;
                }
                "left" => {
                    let mut st = st_key.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    st.move_home();
                    cx.stop_propagation();
                    w.refresh();
                    return;
                }
                "right" => {
                    let mut st = st_key.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    st.move_end();
                    cx.stop_propagation();
                    w.refresh();
                    return;
                }
                _ => return,
            }
        }

        match key {
            "left" => {
                let mut st = st_key.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                st.move_left();
                cx.stop_propagation();
                w.refresh();
            }
            "right" => {
                let mut st = st_key.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                st.move_right();
                cx.stop_propagation();
                w.refresh();
            }
            "home" => {
                let mut st = st_key.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                st.move_home();
                cx.stop_propagation();
                w.refresh();
            }
            "end" => {
                let mut st = st_key.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                st.move_end();
                cx.stop_propagation();
                w.refresh();
            }
            "backspace" => {
                if !readonly {
                    let changed = {
                        let mut st =
                            st_key.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        st.backspace().then(|| st.text.clone())
                    };
                    if let Some(next) = changed {
                        on_chg_key(next, w, cx);
                        w.refresh();
                    }
                }
                cx.stop_propagation();
            }
            "delete" => {
                if !readonly {
                    let changed = {
                        let mut st =
                            st_key.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        st.delete_forward().then(|| st.text.clone())
                    };
                    if let Some(next) = changed {
                        on_chg_key(next, w, cx);
                        w.refresh();
                    }
                }
                cx.stop_propagation();
            }
            "enter" => {
                if is_editor {
                    if !readonly {
                        let next = {
                            let mut st =
                                st_key.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                            st.insert_str("\n");
                            st.text.clone()
                        };
                        on_chg_key(next, w, cx);
                        w.refresh();
                    }
                } else if let Some(ref submit) = on_sub_key {
                    let cur = st_key
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .text
                        .clone();
                    submit(cur, w, cx);
                }
                cx.stop_propagation();
            }
            _ => {
                if readonly {
                    return;
                }
                let typed: Option<String> = ev
                    .keystroke
                    .key_char
                    .as_deref()
                    .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
                    .map(str::to_owned)
                    .or_else(|| {
                        if key == "space" {
                            Some(" ".to_owned())
                        } else if key.chars().count() == 1 && !key.chars().any(char::is_control) {
                            if mods.shift {
                                Some(key.to_uppercase())
                            } else {
                                Some(key.to_owned())
                            }
                        } else {
                            None
                        }
                    });
                if let Some(ch_str) = typed {
                    let next = {
                        let mut st =
                            st_key.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        st.insert_str(&ch_str);
                        st.text.clone()
                    };
                    on_chg_key(next, w, cx);
                    cx.stop_propagation();
                    w.refresh();
                }
            }
        }
    });

    stateful.into_any_element()
}

fn render_text_with_caret(
    st: &TextInputState,
    placeholder: &str,
    is_secure: bool,
    is_editor: bool,
    is_focused: bool,
    palette: GpuiThemePalette,
) -> AnyElement {
    let caret = || div().w(px(2.0)).h(px(16.0)).bg(palette.accent).flex_shrink_0();

    if st.text.is_empty() {
        let mut row = div().flex().flex_row().items_center().min_h(px(18.0));
        if is_focused {
            row = row.child(caret());
        }
        return row
            .child(div().text_color(palette.text_muted).child(placeholder.to_owned()))
            .into_any_element();
    }

    let display: String = if is_secure {
        "•".repeat(st.char_len())
    } else {
        st.text.clone()
    };

    let sel_bg = Hsla::from(Rgba {
        r: palette.accent.to_rgb().r,
        g: palette.accent.to_rgb().g,
        b: palette.accent.to_rgb().b,
        a: 0.28,
    });

    if is_editor {
        let mut col = div().flex().flex_col().gap(px(2.0)).w_full();
        let mut char_offset = 0usize;
        let lines: Vec<&str> = display.split('\n').collect();
        for (line_idx, line) in lines.iter().enumerate() {
            let line_chars = line.chars().count();
            let line_end = char_offset + line_chars;
            let mut row = div().flex().flex_row().items_center().min_h(px(18.0));
            if st.select_all && is_focused {
                row = row.child(
                    div()
                        .bg(sel_bg)
                        .rounded(px(2.0))
                        .child(if line.is_empty() { " ".to_owned() } else { (*line).to_owned() }),
                );
                if line_idx + 1 == lines.len() {
                    row = row.child(caret());
                }
            } else if is_focused && st.cursor >= char_offset && st.cursor <= line_end {
                let local = st.cursor - char_offset;
                let split_byte = line
                    .char_indices()
                    .nth(local)
                    .map_or(line.len(), |(b, _)| b);
                let before = &line[..split_byte];
                let after = &line[split_byte..];
                if !before.is_empty() {
                    row = row.child(before.to_owned());
                }
                row = row.child(caret());
                if !after.is_empty() {
                    row = row.child(after.to_owned());
                }
            } else {
                row = row.child(if line.is_empty() { " ".to_owned() } else { (*line).to_owned() });
            }
            col = col.child(row);
            char_offset = line_end + 1;
        }
        return col.into_any_element();
    }

    // Single-line rendering with caret at exact char offset.
    let mut row = div().flex().flex_row().items_center().min_h(px(18.0));
    if st.select_all && is_focused {
        row = row
            .child(div().bg(sel_bg).rounded(px(2.0)).child(display))
            .child(caret());
    } else if is_focused {
        let split_byte = display
            .char_indices()
            .nth(st.cursor)
            .map_or(display.len(), |(b, _)| b);
        let before = &display[..split_byte];
        let after = &display[split_byte..];
        if !before.is_empty() {
            row = row.child(before.to_owned());
        }
        row = row.child(caret());
        if !after.is_empty() {
            row = row.child(after.to_owned());
        }
    } else {
        row = row.child(display);
    }
    row.into_any_element()
}

/// Renders all form controls (`Checkbox`, `Toggle`, `Switch`, `Radio`, `Slider`, `Stepper`,
/// `Picker`, `TextField`, `SecureField`, `TextEditor`) with real native interaction & geometry.
#[inline(never)]
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn render_form_control_leaf(
    tab_id: FyreTabId,
    node: &FyreNode,
    store: &FyreNodeStore,
    style: &GpuiResolvedStyle,
    node_text: &str,
    my_z: i64,
    geometry: &Arc<GeometrySnapshot>,
    handles: &mut GpuiHandleCache,
    callbacks: &FyreRenderCallbacks,
    palette: GpuiThemePalette,
    attr_diags: &mut Vec<FyreDiagnostic>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let disabled = node.is_disabled();
    match node.tag.as_str() {
        "Checkbox" | "Toggle" | "Switch" | "Radio" => {
            let checked = match &node.control_state {
                Some(FyreControlState::Checked(b)) => *b,
                _ => {
                    node.interaction_states.contains(FyreInteractionStates::CHECKED)
                        || node.aria.checked == Some(crate::safe_attributes::AriaChecked::True)
                        || SafeAttributes::explicit_bool(&node.attributes, "checked", false)
                        || SafeAttributes::explicit_bool(&node.attributes, "isOn", false)
                }
            };
            let is_mixed = node.aria.checked == Some(crate::safe_attributes::AriaChecked::Mixed);
            let label = node
                .attr("label")
                .or(node.aria.label.as_deref())
                .map(str::to_owned)
                .unwrap_or_else(|| node_text.to_owned());
            let is_radio = node.tag == "Radio";

            let indicator_el: AnyElement = match node.tag.as_str() {
                "Toggle" | "Switch" => {
                    // Authentic sliding pill: LEFT = OFF, RIGHT = ON.
                    let track_bg = if checked { palette.accent } else { palette.border };
                    let mut track = div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .w(px(38.0))
                        .h(px(22.0))
                        .px(px(3.0))
                        .rounded_full()
                        .bg(track_bg)
                        .flex_shrink_0();
                    track = if checked { track.justify_end() } else { track.justify_start() };
                    track
                        .child(
                            div()
                                .size(px(16.0))
                                .rounded_full()
                                .bg(palette.accent_text)
                                .shadow_sm(),
                        )
                        .into_any_element()
                }
                "Radio" => {
                    let mut ring = div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(18.0))
                        .rounded_full()
                        .border_2()
                        .border_color(if checked { palette.accent } else { palette.border })
                        .bg(palette.surface_bg)
                        .flex_shrink_0();
                    if checked {
                        ring = ring.child(div().size(px(8.0)).rounded_full().bg(palette.accent));
                    }
                    ring.into_any_element()
                }
                _ => {
                    // Crisp Checkbox box with checkmark (or indeterminate dash for aria-checked="mixed").
                    let active_visual = checked || is_mixed;
                    let mut box_el = div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(18.0))
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(if active_visual { palette.accent } else { palette.border })
                        .bg(if active_visual { palette.accent } else { palette.surface_bg })
                        .text_size(px(12.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(palette.accent_text)
                        .flex_shrink_0();
                    if is_mixed {
                        box_el = box_el.child("−");
                    } else if checked {
                        box_el = box_el.child("✓");
                    }
                    box_el.into_any_element()
                }
            };

            let mut el = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .px(px(10.0))
                .py(px(6.0))
                .bg(palette.surface_alt)
                .border_1()
                .border_color(if checked { palette.accent } else { palette.border })
                .rounded(px(7.0))
                .child(indicator_el)
                .child(div().text_size(px(13.0)).text_color(palette.text_primary).child(label.clone()));

            if disabled {
                el = el.opacity(0.48);
            } else {
                let hover_border = palette.accent;
                el = el.cursor_pointer().hover(move |s| s.border_color(hover_border));
            }
            el = style.apply_to_div(el);

            let nid = node.id;
            let on_in = Arc::clone(&callbacks.on_input);
            let mut stateful = el.id(ElementId::Name(format!("fyre-chk-{}", nid.0).into()));
            stateful = attach_geometry_probe_to(
                stateful,
                nid,
                my_z,
                Some(label),
                Arc::clone(geometry),
            );
            if !disabled {
                stateful = stateful.on_click(move |_, w, cx| {
                    // Mutually exclusive Radio NEVER self-unchecks when clicked while already selected.
                    if is_radio && checked {
                        return;
                    }
                    let next_checked = if is_radio { true } else { !checked };
                    on_in(
                        tab_id,
                        FyreInputEvent::EditControl {
                            node_id: nid,
                            state: FyreControlState::Checked(next_checked),
                            edit_revision: 0,
                        },
                        w,
                        cx,
                    );
                });
            }
            stateful.into_any_element()
        }
        "Slider" => {
            let (min_v, max_v) =
                SafeAttributes::closed_range(node.id, &node.attributes, 0.0, 100.0, attr_diags);
            let raw_val =
                node.control_state.as_ref().and_then(FyreControlState::as_number).unwrap_or_else(
                    || {
                        SafeAttributes::finite_f64(
                            node.id,
                            "value",
                            node.attr("value").or_else(|| node.attr("aria-valuenow")),
                            min_v,
                            attr_diags,
                        )
                    },
                );
            let clamped = raw_val.clamp(min_v, max_v);
            let ratio = if (max_v - min_v).abs() > f64::EPSILON {
                ((clamped - min_v) / (max_v - min_v)).clamp(0.0, 1.0)
            } else {
                0.0
            };
            // Honor exact `step` (including fractional steps like `0.05` — NO `.max(0.1)` clamp!).
            let step =
                SafeAttributes::non_negative_f64(node.id, "step", node.attr("step"), 0.0, attr_diags);
            let nid = node.id;
            let drag_state = handles.slider_drag_state(nid);
            #[allow(clippy::cast_possible_truncation)]
            let fill_ratio = ratio as f32;

            let drag_prepaint = Arc::clone(&drag_state);
            let geo_prepaint = Arc::clone(geometry);
            let val_text = if step > 0.0 && step < 1.0 {
                format!("{clamped:.2} / {max_v:.2}")
            } else {
                format!("{clamped:.1} / {max_v:.0}")
            };

            let track_probe = canvas(
                move |bounds: Bounds<Pixels>, _w, _cx| {
                    let mut st =
                        drag_prepaint.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    st.track_bounds = Some(bounds);
                    geo_prepaint.update_node(
                        nid,
                        bounds_to_rect(bounds),
                        true,
                        my_z,
                        None,
                        None,
                    );
                },
                |_, (), _, _| {},
            )
            .absolute()
            .inset_0();

            let track_area = div()
                .relative()
                .flex()
                .items_center()
                .w_full()
                .h(px(22.0))
                .child(
                    div()
                        .w_full()
                        .h(px(6.0))
                        .bg(palette.border)
                        .rounded_full()
                        .overflow_hidden()
                        .child(div().h_full().w(relative(fill_ratio)).bg(palette.accent)),
                )
                .child(
                    // Thumb knob positioned at exact fill ratio along the track.
                    div()
                        .absolute()
                        .top(px(3.0))
                        .left(relative(fill_ratio))
                        .ml(px(-8.0))
                        .size(px(16.0))
                        .rounded_full()
                        .bg(palette.accent_text)
                        .border_2()
                        .border_color(palette.accent)
                        .shadow_sm(),
                )
                .child(track_probe);

            let mut el = div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .w_full()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .justify_between()
                        .text_size(px(12.0))
                        .text_color(palette.text_muted)
                        .child(if node_text.is_empty() {
                            "Slider".to_owned()
                        } else {
                            node_text.to_owned()
                        })
                        .child(val_text),
                )
                .child(track_area);

            if disabled {
                el = el.opacity(0.48);
            } else {
                el = el.cursor_pointer();
            }
            el = style.apply_to_div(el);

            let mut stateful = el.id(ElementId::Name(format!("fyre-slider-{}", nid.0).into()));
            if !disabled {
                let on_down = Arc::clone(&callbacks.on_input);
                let drag_down = Arc::clone(&drag_state);
                stateful = stateful.on_mouse_down(
                    MouseButton::Left,
                    move |ev: &MouseDownEvent, w, cx| {
                        let bounds_opt = {
                            let mut st = drag_down
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            st.dragging = true;
                            st.track_bounds
                        };
                        let next_val = if let Some(b) = bounds_opt {
                            slider_value_from_x(ev.position.x, b, min_v, max_v, step)
                        } else {
                            let s = if step > 0.0 { step } else { (max_v - min_v) * 0.05 };
                            (clamped + s).clamp(min_v, max_v)
                        };
                        on_down(
                            tab_id,
                            FyreInputEvent::EditControl {
                                node_id: nid,
                                state: FyreControlState::number_with_bounds(
                                    next_val,
                                    Some(min_v),
                                    Some(max_v),
                                    (step > 0.0).then_some(step),
                                ),
                                edit_revision: 0,
                            },
                            w,
                            cx,
                        );
                    },
                );

                let on_move = Arc::clone(&callbacks.on_input);
                let drag_move = Arc::clone(&drag_state);
                stateful = stateful.on_mouse_move(move |ev: &MouseMoveEvent, w, cx| {
                    let (is_dragging, bounds_opt) = {
                        let mut st =
                            drag_move.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        if !ev.dragging() {
                            st.dragging = false;
                            return;
                        }
                        (st.dragging, st.track_bounds)
                    };
                    if !is_dragging {
                        return;
                    }
                    if let Some(b) = bounds_opt {
                        let next_val = slider_value_from_x(ev.position.x, b, min_v, max_v, step);
                        if (next_val - clamped).abs() > 1e-6 {
                            on_move(
                                tab_id,
                                FyreInputEvent::EditControl {
                                    node_id: nid,
                                    state: FyreControlState::number_with_bounds(
                                        next_val,
                                        Some(min_v),
                                        Some(max_v),
                                        (step > 0.0).then_some(step),
                                    ),
                                    edit_revision: 0,
                                },
                                w,
                                cx,
                            );
                        }
                    }
                });

                let drag_up = Arc::clone(&drag_state);
                stateful =
                    stateful.on_mouse_up(MouseButton::Left, move |_: &MouseUpEvent, _w, _cx| {
                        let mut st =
                            drag_up.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        st.dragging = false;
                    });

                let drag_up_out = Arc::clone(&drag_state);
                stateful = stateful.on_mouse_up_out(
                    MouseButton::Left,
                    move |_: &MouseUpEvent, _w, _cx| {
                        let mut st =
                            drag_up_out.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        st.dragging = false;
                    },
                );
            }
            stateful.into_any_element()
        }
        "Stepper" => {
            let (min_v, max_v) =
                SafeAttributes::closed_range(node.id, &node.attributes, 0.0, 100.0, attr_diags);
            let step =
                SafeAttributes::non_negative_f64(node.id, "step", node.attr("step"), 1.0, attr_diags);
            let eff_step = if step > 0.0 { step } else { 1.0 };
            let cur =
                node.control_state.as_ref().and_then(FyreControlState::as_number).unwrap_or_else(
                    || {
                        SafeAttributes::finite_f64(
                            node.id,
                            "value",
                            node.attr("value"),
                            min_v,
                            attr_diags,
                        )
                    },
                );
            let nid = node.id;
            let on_dec = Arc::clone(&callbacks.on_input);
            let on_inc = Arc::clone(&callbacks.on_input);
            let dec_val = (cur - eff_step).clamp(min_v, max_v);
            let inc_val = (cur + eff_step).clamp(min_v, max_v);
            let hover_border = palette.accent;

            let mut dec_btn = div()
                .id(ElementId::Name(format!("fyre-step-dec-{}", nid.0).into()))
                .px(px(10.0))
                .py(px(4.0))
                .bg(palette.surface_alt)
                .border_1()
                .border_color(palette.border)
                .rounded(px(6.0))
                .child("−");
            let mut inc_btn = div()
                .id(ElementId::Name(format!("fyre-step-inc-{}", nid.0).into()))
                .px(px(10.0))
                .py(px(4.0))
                .bg(palette.surface_alt)
                .border_1()
                .border_color(palette.border)
                .rounded(px(6.0))
                .child("+");

            if !disabled {
                dec_btn = dec_btn
                    .cursor_pointer()
                    .hover(move |s| s.border_color(hover_border))
                    .on_click(move |_, w, cx| {
                        on_dec(
                            tab_id,
                            FyreInputEvent::EditControl {
                                node_id: nid,
                                state: FyreControlState::number_with_bounds(
                                    dec_val,
                                    Some(min_v),
                                    Some(max_v),
                                    Some(eff_step),
                                ),
                                edit_revision: 0,
                            },
                            w,
                            cx,
                        );
                    });
                inc_btn = inc_btn
                    .cursor_pointer()
                    .hover(move |s| s.border_color(hover_border))
                    .on_click(move |_, w, cx| {
                        on_inc(
                            tab_id,
                            FyreInputEvent::EditControl {
                                node_id: nid,
                                state: FyreControlState::number_with_bounds(
                                    inc_val,
                                    Some(min_v),
                                    Some(max_v),
                                    Some(eff_step),
                                ),
                                edit_revision: 0,
                            },
                            w,
                            cx,
                        );
                    });
            }

            let mut el = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(dec_btn)
                .child(
                    div()
                        .min_w(px(28.0))
                        .text_center()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(format!("{cur:.0}")),
                )
                .child(inc_btn);
            if disabled {
                el = el.opacity(0.48);
            }
            el = style.apply_to_div(el);
            attach_geometry_probe_to(el, nid, my_z, Some(format!("{cur:.0}")), Arc::clone(geometry))
                .into_any_element()
        }
        "Picker" => {
            // Collect options from `options="A,B,C"` attribute OR child `<Option>` elements.
            let mut options: Vec<(String, String)> = node
                .attr("options")
                .map(|s| {
                    s.split(',')
                        .map(str::trim)
                        .filter(|x| !x.is_empty())
                        .map(|x| (x.to_owned(), x.to_owned()))
                        .collect()
                })
                .unwrap_or_default();

            if options.is_empty() {
                for &cid in &node.child_ids {
                    if let Some(child) = store.get(cid)
                        && (child.tag.eq_ignore_ascii_case("option") || child.tag == "Text")
                    {
                        let label = store.text_content(cid).trim().to_owned();
                        let val = child
                            .attr("value")
                            .map(str::to_owned)
                            .unwrap_or_else(|| label.clone());
                        let disp = if label.is_empty() { val.clone() } else { label };
                        if !val.is_empty() {
                            options.push((val, disp));
                        }
                    }
                }
            }

            let selected = node
                .control_state
                .as_ref()
                .and_then(FyreControlState::as_selection)
                .or_else(|| node.attr("selection"))
                .or_else(|| node.attr("value"))
                .map(str::to_owned)
                .or_else(|| options.first().map(|(v, _)| v.clone()))
                .unwrap_or_default();

            let selected_label = options
                .iter()
                .find(|(v, _)| v == &selected)
                .map_or_else(|| selected.clone(), |(_, lbl)| lbl.clone());

            let nid = node.id;
            let open_picker_arc = Arc::clone(&handles.open_picker);
            let is_open = *open_picker_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                == Some(nid);

            let hover_border = palette.accent;
            let mut trigger = div()
                .id(ElementId::Name(format!("fyre-picker-trigger-{}", nid.0).into()))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .w_full()
                .px(px(10.0))
                .py(px(7.0))
                .bg(palette.surface_alt)
                .border_1()
                .border_color(if is_open { palette.accent } else { palette.border })
                .rounded(px(7.0))
                .text_size(px(13.0))
                .text_color(palette.text_primary)
                .child(if selected_label.is_empty() {
                    "Select...".to_owned()
                } else {
                    selected_label.clone()
                })
                .child(div().text_color(palette.text_muted).child(if is_open { "▴" } else { "▾" }));

            if !disabled {
                let open_toggle = Arc::clone(&open_picker_arc);
                trigger = trigger
                    .cursor_pointer()
                    .hover(move |s| s.border_color(hover_border))
                    .on_click(move |_, w, _cx| {
                        let mut g = open_toggle
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        *g = if *g == Some(nid) { None } else { Some(nid) };
                        w.refresh();
                    });
            }

            let mut container = div().relative().flex().flex_col().w_full().child(trigger);
            if disabled {
                container = container.opacity(0.48);
            }
            container = style.apply_to_div(container);
            container = attach_geometry_probe_to(
                container,
                nid,
                my_z,
                Some(selected_label),
                Arc::clone(geometry),
            );

            if is_open && !disabled {
                let mut menu = div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .mt(px(4.0))
                    .p(px(4.0))
                    .gap(px(2.0))
                    .bg(palette.surface_bg)
                    .border_1()
                    .border_color(palette.border)
                    .rounded(px(8.0))
                    .shadow_lg();

                for (opt_val, opt_label) in options {
                    let is_sel = opt_val == selected;
                    let on_in = Arc::clone(&callbacks.on_input);
                    let open_close = Arc::clone(&open_picker_arc);
                    let val_clone = opt_val.clone();
                    let hover_bg = palette.surface_alt;
                    menu = menu.child(
                        div()
                            .id(ElementId::Name(format!("fyre-pick-{}-{}", nid.0, opt_val).into()))
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(6.0))
                            .bg(if is_sel { palette.accent } else { gpui::transparent_black() })
                            .text_color(if is_sel {
                                palette.accent_text
                            } else {
                                palette.text_primary
                            })
                            .text_size(px(13.0))
                            .cursor_pointer()
                            .hover(move |s| if is_sel { s } else { s.bg(hover_bg) })
                            .on_click(move |_, w, cx| {
                                {
                                    let mut g = open_close
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                                    *g = None;
                                }
                                on_in(
                                    tab_id,
                                    FyreInputEvent::EditControl {
                                        node_id: nid,
                                        state: FyreControlState::single_selection(
                                            val_clone.clone(),
                                        ),
                                        edit_revision: 0,
                                    },
                                    w,
                                    cx,
                                );
                            })
                            .child(opt_label)
                            .child(if is_sel { "✓" } else { "" }),
                    );
                }

                // Render floating popup via `deferred` so it paints cleanly above sibling cards.
                container = container.child(
                    deferred(
                        div()
                            .absolute()
                            .top_full()
                            .left_0()
                            .right_0()
                            .child(menu),
                    )
                    .with_priority(10),
                );
            }

            container.into_any_element()
        }
        "TextField" | "SecureField" | "TextEditor" => {
            let committed = node
                .control_state
                .as_ref()
                .and_then(FyreControlState::as_text)
                .or_else(|| node.attr("value"))
                .unwrap_or("");
            let placeholder = node.attr("placeholder").unwrap_or("Type here...").to_owned();
            let is_secure = node.tag == "SecureField";
            let is_editor = node.tag == "TextEditor";
            let readonly = SafeAttributes::presence_bool(&node.attributes, "readonly")
                || SafeAttributes::presence_bool(&node.attributes, "readOnly");

            let state_arc = handles.text_input_state(node.id, committed);
            let fh = handles.focus_handle(node.id, cx);
            let nid = node.id;

            let on_focus_in = Arc::clone(&callbacks.on_input);
            let on_focus = Arc::new(move |w: &mut Window, cx: &mut App| {
                on_focus_in(tab_id, FyreInputEvent::Focus { node_id: Some(nid) }, w, cx);
            });

            let on_change_in = Arc::clone(&callbacks.on_input);
            let st_for_sel = Arc::clone(&state_arc);
            let on_change = Arc::new(move |next: String, w: &mut Window, cx: &mut App| {
                let (sel_start, sel_end) = st_for_sel
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .selection_utf16();
                on_change_in(
                    tab_id,
                    FyreInputEvent::EditControl {
                        node_id: nid,
                        state: FyreControlState::Text {
                            value: next,
                            selection_start: Some(sel_start),
                            selection_end: Some(sel_end),
                        },
                        edit_revision: 0,
                    },
                    w,
                    cx,
                );
            });

            let on_submit_in = Arc::clone(&callbacks.on_input);
            let on_submit = Arc::new(move |_val: String, w: &mut Window, cx: &mut App| {
                on_submit_in(tab_id, FyreInputEvent::Activate { node_id: nid }, w, cx);
            });

            render_interactive_text_input(
                ElementId::Name(format!("fyre-input-{}", nid.0).into()),
                state_arc,
                fh,
                placeholder,
                is_secure,
                is_editor,
                disabled,
                readonly,
                Some(style),
                palette,
                Some((nid, my_z, Arc::clone(geometry))),
                Some(on_focus),
                on_change,
                Some(on_submit),
                window,
            )
        }
        _ => div().into_any_element(),
    }
}
