//! A one-line text box.
//!
//! Adapted from `examples/input.rs` in GPUI 0.3.0, copyright Zed Industries,
//! Inc., under the Apache License 2.0. Changed for Truce: long text scrolls, the
//! colours come from Truce's palette, and Enter submits.

use std::ops::Range;

use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, ElementId, ElementInputHandler, Entity,
    EntityInputHandler, EventEmitter, FocusHandle, Focusable, GlobalElementId, InspectorElementId,
    KeyBinding, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad,
    Pixels, Point, Role, ShapedLine, SharedString, Style, TextAlign, TextRun, UTF16Selection,
    UnderlineStyle, Window, actions, div, fill, point, prelude::*, px, relative, rgb, rgba, size,
};
use unicode_segmentation::UnicodeSegmentation;

use crate::ui::{EDGE, INK, MUTED, PAPER, TEAL};

actions!(
    text_input,
    [
        Backspace,
        Delete,
        Left,
        Right,
        SelectLeft,
        SelectRight,
        SelectAll,
        Home,
        End,
        Paste,
        Cut,
        Copy,
        Enter,
    ]
);

fn os_key(mac: &'static str, others: &'static str) -> &'static str {
    if cfg!(target_os = "macos") {
        mac
    } else {
        others
    }
}

pub fn bind_keys(cx: &mut App) {
    let here = Some("TextInput");
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, here),
        KeyBinding::new("delete", Delete, here),
        KeyBinding::new("left", Left, here),
        KeyBinding::new("right", Right, here),
        KeyBinding::new("shift-left", SelectLeft, here),
        KeyBinding::new("shift-right", SelectRight, here),
        KeyBinding::new("home", Home, here),
        KeyBinding::new("end", End, here),
        KeyBinding::new("enter", Enter, here),
        KeyBinding::new(os_key("cmd-a", "ctrl-a"), SelectAll, here),
        KeyBinding::new(os_key("cmd-v", "ctrl-v"), Paste, here),
        KeyBinding::new(os_key("cmd-c", "ctrl-c"), Copy, here),
        KeyBinding::new(os_key("cmd-x", "ctrl-x"), Cut, here),
    ]);
}

/// Enter was pressed.
pub struct Submitted;

pub struct TextInput {
    focus_handle: FocusHandle,
    label: SharedString,
    content: SharedString,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    last_layout: Option<ShapedLine>,
    /// Where the text was painted, which is left of the box once it scrolls.
    last_bounds: Option<Bounds<Pixels>>,
    is_selecting: bool,
}

impl EventEmitter<Submitted> for TextInput {}

impl TextInput {
    /// `label` is the placeholder, and what screen readers say.
    pub fn new(label: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle().tab_stop(true),
            label: label.into(),
            content: "".into(),
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            last_layout: None,
            last_bounds: None,
            is_selecting: false,
        }
    }

    pub fn text(&self) -> &str {
        &self.content
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.content = "".into();
        self.selected_range = 0..0;
        self.selection_reversed = false;
        self.marked_range = None;
        cx.notify();
    }

    fn left(&mut self, _: &Left, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.previous_boundary(self.cursor_offset()), window, cx);
        } else {
            self.move_to(self.selected_range.start, window, cx);
        }
    }

    fn right(&mut self, _: &Right, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.next_boundary(self.selected_range.end), window, cx);
        } else {
            self.move_to(self.selected_range.end, window, cx);
        }
    }

    fn select_left(&mut self, _: &SelectLeft, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.previous_boundary(self.cursor_offset()), window, cx);
    }

    fn select_right(&mut self, _: &SelectRight, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_boundary(self.cursor_offset()), window, cx);
    }

    fn select_all(&mut self, _: &SelectAll, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, window, cx);
        self.select_to(self.content.len(), window, cx);
    }

    fn home(&mut self, _: &Home, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, window, cx);
    }

    fn end(&mut self, _: &End, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.content.len(), window, cx);
    }

    fn enter(&mut self, _: &Enter, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(Submitted);
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.select_to(self.previous_boundary(self.cursor_offset()), window, cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.select_to(self.next_boundary(self.cursor_offset()), window, cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.is_selecting = true;
        let index = self.index_for_mouse_position(event.position);
        if event.modifiers.shift {
            self.select_to(index, window, cx);
        } else {
            self.move_to(index, window, cx);
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.is_selecting = false;
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_selecting {
            self.select_to(self.index_for_mouse_position(event.position), window, cx);
        }
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.replace_text_in_range(None, &text, window, cx);
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            let text = self.content[self.selected_range.clone()].to_owned();
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            self.copy(&Copy, window, cx);
            self.replace_text_in_range(None, "", window, cx);
        }
    }

    fn move_to(&mut self, offset: usize, window: &Window, cx: &mut Context<Self>) {
        self.selected_range = offset..offset;
        self.selection_reversed = false;
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    fn index_for_mouse_position(&self, position: Point<Pixels>) -> usize {
        match (&self.last_bounds, &self.last_layout) {
            (Some(bounds), Some(line)) if !self.content.is_empty() => {
                line.closest_index_for_x(position.x - bounds.left())
            }
            _ => 0,
        }
    }

    fn select_to(&mut self, offset: usize, window: &Window, cx: &mut Context<Self>) {
        if self.selection_reversed {
            self.selected_range.start = offset;
        } else {
            self.selected_range.end = offset;
        }
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        let mut utf16_count = 0;
        let before = self.content.chars().take_while(|ch| {
            let more = utf16_count < offset;
            utf16_count += ch.len_utf16();
            more
        });
        before.map(char::len_utf8).sum()
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        self.content[..offset].encode_utf16().count()
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range.start)..self.offset_from_utf16(range.end)
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        let mut starts = self.content.grapheme_indices(true).rev();
        starts
            .find_map(|(start, _)| (start < offset).then_some(start))
            .unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        let mut starts = self.content.grapheme_indices(true);
        starts
            .find_map(|(start, _)| (start > offset).then_some(start))
            .unwrap_or(self.content.len())
    }

    /// Puts `new_text` in place of the given range, or else of the text being
    /// composed or selected. Returns where it starts and its length.
    fn splice(&mut self, range_utf16: Option<Range<usize>>, new_text: &str) -> (usize, usize) {
        let range = range_utf16
            .map(|range| self.range_from_utf16(&range))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());
        // The box shows one line, and a line can't be drawn with breaks in it.
        let new_text = new_text.replace("\r\n", " ").replace(char::is_control, " ");
        let (before, after) = (&self.content[..range.start], &self.content[range.end..]);
        self.content = format!("{before}{new_text}{after}").into();
        self.selection_reversed = false;
        (range.start, new_text.len())
    }
}

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        Some(self.content[range].to_owned())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_range = self.range_from_utf16(&range_utf16);
        self.selection_reversed = false;
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.content.encode_utf16().count())
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        let marked = self.marked_range.as_ref()?;
        Some(self.range_to_utf16(marked))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.marked_range = None;
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (start, len) = self.splice(range_utf16, new_text);
        self.selected_range = start + len..start + len;
        self.marked_range = None;
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (start, len) = self.splice(range_utf16, new_text);
        let end = start + len;
        self.marked_range = (len > 0).then_some(start..end);
        let start_utf16 = self.offset_to_utf16(start);
        self.selected_range = new_selected_range_utf16.map_or(end..end, |selected| {
            let range =
                self.range_from_utf16(&(start_utf16 + selected.start..start_utf16 + selected.end));
            range.start.min(end)..range.end.min(end)
        });
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let (line, bounds) = (self.last_layout.as_ref()?, self.last_bounds?);
        if line.text != self.content {
            return None;
        }
        let range = self.range_from_utf16(&range_utf16);
        let x = |index| bounds.left() + line.x_for_index(index);
        Some(Bounds::from_corners(
            point(x(range.start), bounds.top()),
            point(x(range.end), bounds.bottom()),
        ))
    }

    fn selection_bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Bounds<Pixels>> {
        self.bounds_for_range(range_utf16, bounds, window, cx)
            .into_iter()
            .collect()
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let (line, bounds) = (self.last_layout.as_ref()?, self.last_bounds?);
        if line.text != self.content {
            return None;
        }
        let index = line.closest_index_for_x(point.x - bounds.left());
        Some(self.offset_to_utf16(index))
    }
}

struct TextElement(Entity<TextInput>);

struct Prepared {
    line: ShapedLine,
    /// The box, moved left so that the cursor stays inside it.
    text_bounds: Bounds<Pixels>,
    cursor: Option<PaintQuad>,
    selection: Option<PaintQuad>,
}

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = Option<Prepared>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Prepared> {
        let input = self.0.read(cx);
        let style = window.text_style();
        let (text, color) = if input.content.is_empty() {
            (input.label.clone(), rgb(MUTED).into())
        } else {
            (input.content.clone(), style.color)
        };
        let run = |range: Range<usize>, underline| TextRun {
            len: range.len(),
            font: style.font(),
            color,
            background_color: None,
            underline,
            strikethrough: None,
        };
        let marked = input.marked_range.clone().unwrap_or(0..0);
        let underline = UnderlineStyle {
            color: Some(color),
            thickness: px(1.),
            wavy: false,
        };
        let runs: Vec<_> = [
            run(0..marked.start, None),
            run(marked.clone(), Some(underline)),
            run(marked.end..text.len(), None),
        ]
        .into_iter()
        .filter(|run| run.len > 0)
        .collect();
        let font_size = style.font_size.to_pixels(window.rem_size());
        let line = window
            .text_system()
            .shape_line(text, font_size, &runs, None);

        let cursor_x = line.x_for_index(input.cursor_offset());
        let cursor_width = px(2.);
        let mut text_bounds = bounds;
        text_bounds.origin.x -= (cursor_x + cursor_width - bounds.size.width).max(px(0.));
        let corner = |x, y| point(text_bounds.left() + x, y);
        let selected = &input.selected_range;
        let (mut cursor, mut selection) = (None, None);
        if selected.is_empty() {
            cursor = Some(fill(
                Bounds::new(
                    corner(cursor_x, bounds.top()),
                    size(cursor_width, bounds.size.height),
                ),
                rgb(TEAL),
            ));
        } else {
            selection = Some(fill(
                Bounds::from_corners(
                    corner(line.x_for_index(selected.start), bounds.top()),
                    corner(line.x_for_index(selected.end), bounds.bottom()),
                ),
                rgba((TEAL << 8) | 0x60),
            ));
        }
        Some(Prepared {
            line,
            text_bounds,
            cursor,
            selection,
        })
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        prepared: &mut Option<Prepared>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(prepared) = prepared.take() else {
            return;
        };
        let focus_handle = self.0.read(cx).focus_handle.clone();
        let handler = ElementInputHandler::new(bounds, self.0.clone());
        window.handle_input(&focus_handle, handler, cx);
        if let Some(selection) = prepared.selection {
            window.paint_quad(selection);
        }
        let origin = prepared.text_bounds.origin;
        let height = window.line_height();
        // A failed glyph is only a drawing problem, so carry on.
        let _ = prepared
            .line
            .paint(origin, height, TextAlign::Left, None, window, cx);
        if let Some(cursor) = prepared.cursor
            && focus_handle.is_focused(window)
        {
            window.paint_quad(cursor);
        }
        self.0.update(cx, |input, _| {
            input.last_layout = Some(prepared.line);
            input.last_bounds = Some(prepared.text_bounds);
        });
    }
}

impl Render for TextInput {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("text-input")
            .role(Role::TextInput)
            .aria_label(self.label.clone())
            .aria_value(self.content.clone())
            .key_context("TextInput")
            .track_focus(&self.focus_handle)
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::enter))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::copy))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .w_full()
            .px_3()
            .py_2()
            .rounded_lg()
            .border_1()
            .border_color(rgb(EDGE))
            .hover(|style| style.border_color(rgb(MUTED)))
            .focus(|style| style.border_color(rgb(TEAL)))
            .bg(rgb(INK))
            .text_color(rgb(PAPER))
            .child(
                div()
                    .w_full()
                    .overflow_hidden()
                    .child(TextElement(cx.entity())),
            )
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, VisualTestContext};

    use super::*;

    fn focused(cx: &mut TestAppContext) -> (Entity<TextInput>, &mut VisualTestContext) {
        cx.update(bind_keys);
        let (input, cx) = cx.add_window_view(|_, cx| TextInput::new("Say something", cx));
        input.update_in(cx, |input, window, cx| {
            window.focus(&input.focus_handle, cx);
        });
        (input, cx)
    }

    #[gpui::test]
    fn edits_whole_characters(cx: &mut TestAppContext) {
        let (input, cx) = focused(cx);
        cx.simulate_input("a🙂漢b");
        cx.simulate_keystrokes("left backspace backspace");
        input.read_with(cx, |input, _| assert_eq!(input.text(), "ab"));
        cx.simulate_keystrokes("end shift-left delete home delete");
        input.read_with(cx, |input, _| assert_eq!(input.text(), ""));
        cx.simulate_keystrokes("backspace delete left right");
        input.read_with(cx, |input, _| assert_eq!(input.text(), ""));
    }

    #[gpui::test]
    fn pasted_lines_become_one(cx: &mut TestAppContext) {
        let (input, cx) = focused(cx);
        cx.write_to_clipboard(ClipboardItem::new_string("one\r\ntwo\nthree\tfour".into()));
        cx.simulate_keystrokes(os_key("cmd-v", "ctrl-v"));
        input.read_with(cx, |input, _| {
            assert_eq!(input.text(), "one two three four")
        });
        cx.simulate_keystrokes(os_key("cmd-a cmd-x", "ctrl-a ctrl-x"));
        input.read_with(cx, |input, _| assert_eq!(input.text(), ""));
        cx.simulate_keystrokes(os_key("cmd-v", "ctrl-v"));
        input.read_with(cx, |input, _| {
            assert_eq!(input.text(), "one two three four")
        });
    }

    #[gpui::test]
    fn composed_text_uses_utf16_ranges(cx: &mut TestAppContext) {
        let (input, cx) = focused(cx);
        cx.simulate_input("A🙂Z");
        input.update_in(cx, |input, window, cx| {
            input.replace_and_mark_text_in_range(Some(1..3), "é🙂", Some(1..3), window, cx);
            assert_eq!(input.text(), "Aé🙂Z");
            assert_eq!(
                (input.marked_range.clone(), input.selected_range.clone()),
                (Some(1..7), 3..7)
            );
            input.replace_and_mark_text_in_range(None, "", Some(0..9), window, cx);
            assert_eq!(input.text(), "AZ");
            assert_eq!(
                (input.marked_range.clone(), input.selected_range.clone()),
                (None, 1..1)
            );
        });
    }
}
