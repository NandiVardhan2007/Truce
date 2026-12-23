//! The look that every screen shares.

use std::{
    sync::{Arc, LazyLock},
    time::Duration,
};

use gpui::{
    Animation, AnimationExt, BoxShadow, Div, ElementId, FontWeight, Image, ImageFormat, Rgba, Role,
    SharedString, Stateful, div, ease_out_quint, prelude::*, pulsating_between, px, rgb, rgba,
};

// The palette from assets/BRAND.md. PANEL to MUTED are mixes of Ink and Paper.
pub const INK: u32 = 0x14182B;
pub const TEAL: u32 = 0x12A594;
pub const CORAL: u32 = 0xFF6B4A;
pub const PAPER: u32 = 0xFAF7F2;
pub const DEEP: u32 = 0x0F1221;
pub const PANEL: u32 = 0x1E233A;
pub const LINE: u32 = 0x2A3049;
/// Outlines of things to click or type in, which need more contrast.
pub const EDGE: u32 = 0x666C8A;
pub const MUTED: u32 = 0xA3A5B3;

/// Tells members apart, in the order they joined.
const MEMBERS: [u32; 6] = [0x2CC4B1, 0xFF8A6E, 0xF2B84B, 0x8FA8F7, 0xCB98F2, 0x9AD67C];

pub const MONOSPACE: &str = if cfg!(windows) {
    "Cascadia Code"
} else if cfg!(target_os = "macos") {
    "Menlo"
} else {
    "DejaVu Sans Mono"
};

fn png(bytes: &[u8]) -> Arc<Image> {
    Arc::new(Image::from_bytes(ImageFormat::Png, bytes.to_vec()))
}

pub static LOGO: LazyLock<Arc<Image>> =
    LazyLock::new(|| png(include_bytes!("../../../assets/favicon.png")));
pub static LOGO_LEFT: LazyLock<Arc<Image>> =
    LazyLock::new(|| png(include_bytes!("../../../assets/logo-left.png")));
pub static LOGO_RIGHT: LazyLock<Arc<Image>> =
    LazyLock::new(|| png(include_bytes!("../../../assets/logo-right.png")));

/// `colour` as a see-through layer.
pub fn tint(colour: u32, alpha: u8) -> Rgba {
    rgba((colour << 8) | u32::from(alpha))
}

pub fn member_colour(place: usize) -> u32 {
    MEMBERS[place % MEMBERS.len()]
}

/// A member's initials in their colour.
pub fn avatar(name: &str, colour: u32) -> Div {
    let initials: String = name.chars().take(2).collect();
    div()
        .relative()
        .size_8()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(tint(colour, 0x2E))
        .border_1()
        .border_color(tint(colour, 0x80))
        .text_color(rgb(colour))
        .text_xs()
        .font_weight(FontWeight::BOLD)
        .child(initials.to_uppercase())
}

/// A small label with a tinted background.
pub fn badge(text: impl Into<SharedString>, colour: u32) -> Div {
    div()
        .flex_none()
        .px_2()
        .py(px(2.))
        .rounded_md()
        .bg(tint(colour, 0x26))
        .text_xs()
        .font_weight(FontWeight::BOLD)
        .text_color(rgb(colour))
        .child(text.into())
}

pub fn card() -> Div {
    div()
        .flex()
        .flex_col()
        .flex_none()
        .gap_2()
        .p_3()
        .rounded_xl()
        .bg(rgb(PANEL))
        .border_1()
        .border_color(rgb(LINE))
}

pub fn lifted() -> Vec<BoxShadow> {
    vec![BoxShadow::new(px(0.), px(12.), tint(0x05070F, 0x99).into()).blur_radius(px(36.))]
}

pub fn heading(text: &'static str) -> impl IntoElement {
    div()
        .id(text)
        .role(Role::Heading)
        .aria_label(text)
        .flex_none()
        .text_sm()
        .font_weight(FontWeight::BOLD)
        .text_color(rgb(MUTED))
        .child(text)
}

pub fn muted(text: impl Into<SharedString>) -> Div {
    div().text_sm().text_color(rgb(MUTED)).child(text.into())
}

pub fn problem(text: String) -> impl IntoElement {
    div()
        .id("problem")
        .role(Role::Alert)
        .aria_label(text.clone())
        .px_3()
        .py_2()
        .rounded_lg()
        .bg(tint(CORAL, 0x1F))
        .text_sm()
        .text_color(rgb(0xFF9A82))
        .child(text)
}

/// What every button shares, without its colours.
fn pressable(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    let (id, label) = (id.into(), label.into());
    let selector = id.to_string();
    div()
        .id(id)
        .debug_selector(move || selector)
        .role(Role::Button)
        .aria_label(label.clone())
        .focusable()
        .tab_stop(true)
        .flex_none()
        .px_3()
        .rounded_lg()
        .border_1()
        .text_sm()
        .font_weight(FontWeight::SEMIBOLD)
        .cursor_pointer()
        .active(|style| style.opacity(0.7))
        .focus_visible(|style| style.border_color(rgb(PAPER)))
        .child(label)
}

/// A button filled with `colour`, or only outlined.
pub fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    colour: Option<u32>,
) -> Stateful<Div> {
    let button = pressable(id, label).py(px(6.));
    match colour {
        Some(colour) => button
            .bg(rgb(colour))
            .border_color(rgb(colour))
            .text_color(rgb(INK))
            .hover(|style| style.opacity(0.88)),
        None => button
            .border_color(rgb(EDGE))
            .hover(|style| style.bg(rgb(LINE)).border_color(rgb(MUTED))),
    }
}

/// A small choice that can be on or off.
pub fn chip(id: impl Into<ElementId>, label: impl Into<SharedString>, on: bool) -> Stateful<Div> {
    let chip = pressable(id, label).py(px(3.)).aria_selected(on);
    match on {
        true => chip
            .bg(tint(TEAL, 0x38))
            .border_color(rgb(TEAL))
            .hover(|style| style.bg(tint(TEAL, 0x55))),
        false => chip
            .border_color(rgb(EDGE))
            .hover(|style| style.bg(rgb(LINE)).border_color(rgb(MUTED))),
    }
}

/// One choice of a few, side by side in a `segments` box.
pub fn segment(
    id: &'static str,
    label: impl Into<SharedString>,
    chosen: bool,
    colour: u32,
) -> Stateful<Div> {
    let label = label.into();
    div()
        .id(id)
        .debug_selector(move || id.into())
        .role(Role::Tab)
        .aria_label(label.clone())
        .aria_selected(chosen)
        .focusable()
        .tab_stop(true)
        .flex_1()
        .flex()
        .justify_center()
        .items_center()
        .gap_2()
        .py(px(6.))
        .rounded_lg()
        .border_1()
        .border_color(tint(0, 0))
        .text_sm()
        .font_weight(FontWeight::SEMIBOLD)
        .cursor_pointer()
        .map(|tab| match chosen {
            true => tab.bg(tint(colour, 0x30)).text_color(rgb(PAPER)),
            false => tab
                .text_color(rgb(MUTED))
                .hover(|style| style.text_color(rgb(PAPER)).bg(rgb(LINE))),
        })
        .focus_visible(|style| style.border_color(rgb(PAPER)))
        .child(label)
}

pub fn segments() -> Div {
    div()
        .flex()
        .flex_none()
        .gap_1()
        .p_1()
        .rounded_xl()
        .bg(rgb(DEEP))
        .border_1()
        .border_color(rgb(LINE))
}

/// A dot that breathes while something is in progress.
pub fn dot(id: &'static str, colour: u32, busy: bool) -> impl IntoElement {
    let dot = div().size_2().flex_none().rounded_full().bg(rgb(colour));
    if busy {
        let breathe = Animation::new(Duration::from_millis(1400))
            .repeat()
            .with_max_fps(30.)
            .with_easing(pulsating_between(0.25, 1.));
        dot.with_animation(id, breathe, |dot, now| dot.opacity(now))
            .into_any_element()
    } else {
        dot.into_any_element()
    }
}

/// Fades an element in while it rises into place.
pub fn appear(id: impl Into<ElementId>, element: Div) -> impl IntoElement {
    let rise = Animation::new(Duration::from_millis(320)).with_easing(ease_out_quint());
    element.relative().with_animation(id, rise, |element, now| {
        element.opacity(now).top(px(10. * (1. - now)))
    })
}
