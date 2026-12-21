use denial_look::{
    CONTROL_FILL, INSET, Look, PRESSED_FILL, mobile, nested_radius, palette,
};
use denial_look_gpui::{
    Icon, backing, chip, color, control_fill, control_radius, glass_group, icon, solid,
};
use gpui::{
    AnyElement, ClickEvent, Div, ElementId, FocusHandle, Font, FontWeight, ScrollHandle,
    SharedString, Window, div, prelude::*, px,
};

pub const ROW_PAD: f32 = 16.0;
pub const ROW_GAP: f32 = 14.0;
pub const TILE: f32 = 33.0;
pub const ICON_SIZE: f32 = 22.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ButtonFill {
    Accent,
    Control,
    Destructive,
}

#[derive(Clone)]
pub struct Notice {
    pub text: String,
    pub error: bool,
}

pub fn top_bar(
    look: &Look,
    title: impl Into<SharedString>,
    trailing: Option<AnyElement>,
) -> Div {
    div()
        .absolute()
        .top(px(INSET))
        .left(px(INSET))
        .right(px(INSET))
        .h(px(mobile::GROUP_HEIGHT))
        .child(
            glass_group(look)
                .size_full()
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(4.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .pl(px(12.))
                        .truncate()
                        .text_size(px(20.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title.into()),
                )
                .children(trailing),
        )
}

pub fn top_icon_button(
    look: &Look,
    id: impl Into<ElementId>,
    glyph: Icon,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    let fg = look.palette.foreground;
    let base = div()
        .id(id)
        .flex_none()
        .size(px(mobile::TOUCH))
        .flex()
        .items_center()
        .justify_center()
        .rounded(control_radius(look))
        .child(icon(glyph, px(ICON_SIZE), solid(fg)));

    if enabled {
        base.cursor_pointer()
            .active(move |s| s.bg(color(fg, PRESSED_FILL)))
            .on_click(on_click)
            .into_any_element()
    } else {
        base.opacity(0.4).into_any_element()
    }
}

pub fn root_shell(
    look: &Look,
    font: Font,
    focus_handle: &FocusHandle,
    scroll_id: impl Into<ElementId>,
    scroll_handle: &ScrollHandle,
    header: Div,
    body_children: Vec<AnyElement>,
    notice: Option<&Notice>,
) -> Div {
    let fg = look.palette.foreground;
    let err = look.palette.error;

    div()
        .size_full()
        .relative()
        .track_focus(focus_handle)
        .bg(backing(look))
        .font(font)
        .text_color(solid(fg))
        .child(
            div()
                .absolute()
                .top(px(INSET))
                .left_0()
                .right_0()
                .bottom_0()
                .child(
                    div()
                        .id(scroll_id)
                        .size_full()
                        .overflow_y_scroll()
                        .track_scroll(scroll_handle)
                        .px(px(INSET))
                        .pt(px(mobile::content_top()))
                        .pb(px(mobile::content_bottom(0., 0., 0.)))
                        .flex()
                        .flex_col()
                        .gap(px(INSET))
                        .children(body_children),
                ),
        )
        .child(header)
        .when_some(notice, |root, note| {
            let ink = if note.error { err } else { fg };
            root.child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .px(px(INSET))
                    .pb(px(mobile::bottom_inset(0.)))
                    .flex()
                    .justify_center()
                    .child(
                        chip(look)
                            .text_color(solid(ink))
                            .child(note.text.clone()),
                    ),
            )
        })
}

pub fn section_chip(look: &Look, label: impl Into<SharedString>) -> Div {
    div()
        .pt(px(6.))
        .flex()
        .child(chip(look).child(label.into()))
}

pub fn separator(look: &Look, indent: f32) -> Div {
    div()
        .h(px(1.))
        .ml(px(indent))
        .bg(color(look.palette.separator, look.palette.separator_alpha))
}

pub fn icon_tile(look: &Look, glyph: Icon) -> Div {
    div()
        .flex_none()
        .size(px(TILE))
        .flex()
        .items_center()
        .justify_center()
        .rounded(control_radius(look))
        .bg(control_fill(look))
        .child(icon(
            glyph,
            px(TILE * 0.58),
            solid(look.palette.foreground),
        ))
}

pub fn info_row(
    look: &Look,
    label: impl Into<SharedString>,
    value: impl Into<SharedString>,
) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(ROW_GAP))
        .px(px(ROW_PAD))
        .py(px(12.))
        .child(div().flex_1().min_w_0().child(label.into()))
        .child(
            div()
                .flex_none()
                .max_w(gpui::relative(0.55))
                .truncate()
                .text_color(solid(look.palette.secondary))
                .child(value.into()),
        )
}

pub fn radio_dot(look: &Look, selected: bool) -> Div {
    let ring = if selected {
        look.accent
    } else {
        look.palette.secondary
    };
    div()
        .flex_none()
        .size(px(22.))
        .rounded_full()
        .border(px(2.))
        .border_color(solid(ring))
        .flex()
        .items_center()
        .justify_center()
        .when(selected, |d| {
            d.child(
                div()
                    .size(px(10.))
                    .rounded_full()
                    .bg(solid(look.accent)),
            )
        })
}

pub fn action_button(
    look: &Look,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    fill: ButtonFill,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    let fg = look.palette.foreground;
    let (bg, ink, pressed) = match fill {
        ButtonFill::Accent => (
            solid(look.accent),
            solid(look.on_accent),
            solid(look.accent),
        ),
        ButtonFill::Control => (
            control_fill(look),
            solid(fg),
            color(fg, PRESSED_FILL),
        ),
        ButtonFill::Destructive => (
            solid(palette::DESTRUCTIVE),
            solid(0xFFFFFF),
            color(palette::DESTRUCTIVE, 0.85),
        ),
    };

    let base = div()
        .id(id)
        .flex_1()
        .min_w_0()
        .h(px(mobile::TOUCH))
        .px(px(18.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(control_radius(look))
        .truncate()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(ink)
        .bg(bg)
        .child(label.into());

    if enabled {
        base.cursor_pointer()
            .active(move |s| s.bg(pressed))
            .on_click(on_click)
            .into_any_element()
    } else {
        base.opacity(0.5).into_any_element()
    }
}

pub fn segmented_option(
    look: &Look,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    let inner_radius = px(nested_radius(control_radius(look).as_f32(), 3.0));
    let fg = look.palette.foreground;
    let bg = if selected {
        solid(look.accent)
    } else {
        color(fg, 0.0)
    };
    let ink = if selected {
        solid(look.on_accent)
    } else {
        solid(fg)
    };

    div()
        .id(id)
        .flex_1()
        .min_w_0()
        .h(px(36.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(inner_radius)
        .truncate()
        .font_weight(FontWeight::SEMIBOLD)
        .bg(bg)
        .text_color(ink)
        .cursor_pointer()
        .active(move |s| {
            if selected {
                s
            } else {
                s.bg(color(fg, CONTROL_FILL))
            }
        })
        .on_click(on_click)
        .child(label.into())
        .into_any_element()
}

pub fn progress_bar(look: &Look, fraction: f32) -> Div {
    let clamped = fraction.clamp(0.0, 1.0);
    div()
        .w_full()
        .h(px(4.))
        .rounded_full()
        .overflow_hidden()
        .bg(control_fill(look))
        .child(
            div()
                .h_full()
                .w(gpui::relative(clamped))
                .rounded_full()
                .bg(solid(look.accent)),
        )
}
