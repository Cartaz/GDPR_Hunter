//! Pixel-faithful Dark Neumorphism helper widgets for GDPR Hunter matching `ui/web/css/app.css`.

use iced::widget::{button, container, pick_list, rule, text, text_editor, text_input};
use iced::{Alignment, Background, Border, Color, Element, Font, Length, Padding, Shadow, Theme};
use suite_ui::{NeuKind, NeuSurface, ThemeTokens, styles};

pub const BORDER_SUBTLE: Color = Color::from_rgb(38.0 / 255.0, 38.0 / 255.0, 38.0 / 255.0);
pub const SIDEBAR_DIVIDER: Color = Color::from_rgb(34.0 / 255.0, 34.0 / 255.0, 34.0 / 255.0);
pub const ACCENT_BORDER: Color = Color::from_rgba(1.0, 102.0 / 255.0, 0.0, 0.62);
pub const ACCENT_SELECTED_BORDER: Color = Color::from_rgba(1.0, 102.0 / 255.0, 0.0, 0.85);
pub const STATUS_ERROR_COLOR: Color = Color::from_rgb(225.0 / 255.0, 135.0 / 255.0, 90.0 / 255.0);

pub const FONT_BOLD: Font = Font {
    family: iced::font::Family::Name(ThemeTokens::FONT_NAME),
    weight: iced::font::Weight::Bold,
    stretch: iced::font::Stretch::Normal,
    style: iced::font::Style::Normal,
};

pub const FONT_EXTRABOLD: Font = Font {
    family: iced::font::Family::Name(ThemeTokens::FONT_NAME),
    weight: iced::font::Weight::ExtraBold,
    stretch: iced::font::Stretch::Normal,
    style: iced::font::Style::Normal,
};

pub fn eyebrow<'a, Message: 'a>(label: &'a str) -> Element<'a, Message> {
    text(label)
        .size(12)
        .font(FONT_EXTRABOLD)
        .color(ThemeTokens::ACCENT)
        .into()
}

pub fn card<'a, Message: 'a>(content: impl Into<Element<'a, Message>>) -> NeuSurface<'a, Message> {
    NeuSurface::new(content, NeuKind::RaisedStrong)
        .radius(28.0)
        .padding(27.0)
        .width(Length::Fill)
}

pub fn inset_record<'a, Message: 'a>(
    content: impl Into<Element<'a, Message>>,
) -> NeuSurface<'a, Message> {
    NeuSurface::new(content, NeuKind::Inset)
        .radius(16.0)
        .padding(Padding::from([15.0, 17.0]))
        .width(Length::Fill)
}

pub fn inset_box<'a, Message: 'a>(
    content: impl Into<Element<'a, Message>>,
) -> NeuSurface<'a, Message> {
    NeuSurface::new(content, NeuKind::Inset)
        .radius(16.0)
        .padding(16.0)
        .border_color(BORDER_SUBTLE)
        .width(Length::Fill)
}

pub fn badge_pill<'a, Message: 'a>(label: impl Into<String>) -> Element<'a, Message> {
    NeuSurface::new(
        text(label.into()).size(14).color(ThemeTokens::ACCENT),
        NeuKind::Inset,
    )
    .radius(22.0)
    .padding(Padding::from([10.0, 18.0]))
    .into()
}

pub fn nav_item<'a, Message: Clone + 'a>(
    label: &'a str,
    selected: bool,
    enabled: bool,
    on_press: Option<Message>,
) -> Element<'a, Message> {
    let text_color = if selected {
        ThemeTokens::ACCENT
    } else if enabled {
        ThemeTokens::MUTED
    } else {
        Color {
            a: 0.45,
            ..ThemeTokens::MUTED
        }
    };

    let btn_label = text(label).size(15).color(text_color);
    let mut btn = button(btn_label)
        .width(Length::Fill)
        .padding(Padding::from([15.0, 18.0]))
        .style(styles::neu_button_inner(selected, selected, enabled));

    if enabled && let Some(msg) = on_press {
        btn = btn.on_press(msg);
    }

    if selected {
        NeuSurface::new(btn, NeuKind::Inset)
            .radius(16.0)
            .border_color(ACCENT_SELECTED_BORDER)
            .width(Length::Fill)
            .into()
    } else {
        NeuSurface::new(btn, NeuKind::RaisedSoft)
            .radius(16.0)
            .opacity(if enabled { 1.0 } else { 0.45 })
            .width(Length::Fill)
            .into()
    }
}

pub fn neu_text_input<'a, Message: Clone + 'a>(
    placeholder: &str,
    value: &str,
    on_input: Option<impl Fn(String) -> Message + 'a>,
) -> Element<'a, Message> {
    let mut input = text_input(placeholder, value)
        .size(14)
        .padding(Padding::from([12.0, 14.0]))
        .style(styles::neu_text_input)
        .width(Length::Fill);

    if let Some(handler) = on_input {
        input = input.on_input(handler);
    }

    NeuSurface::new(input, NeuKind::Inset)
        .radius(14.0)
        .border_color(BORDER_SUBTLE)
        .width(Length::Fill)
        .into()
}

pub fn neu_compact_input<'a, Message: Clone + 'a>(
    placeholder: &str,
    value: &str,
    width: f32,
    on_input: impl Fn(String) -> Message + 'a,
) -> Element<'a, Message> {
    let input = text_input(placeholder, value)
        .size(12)
        .padding(Padding::from([8.0, 9.0]))
        .style(styles::neu_text_input)
        .width(Length::Fixed(width))
        .on_input(on_input);

    NeuSurface::new(input, NeuKind::Inset)
        .radius(12.0)
        .border_color(BORDER_SUBTLE)
        .into()
}

pub fn neu_text_editor<'a, Message: Clone + 'a>(
    content: &'a text_editor::Content,
    placeholder: &'a str,
    height: f32,
    on_action: Option<impl Fn(text_editor::Action) -> Message + 'a>,
) -> Element<'a, Message> {
    let mut editor = text_editor(content)
        .placeholder(placeholder)
        .height(Length::Fixed(height))
        .padding(Padding::from([12.0, 14.0]))
        .size(14)
        .style(neu_editor_style);

    if let Some(handler) = on_action {
        editor = editor.on_action(handler);
    }

    NeuSurface::new(editor, NeuKind::Inset)
        .radius(14.0)
        .border_color(BORDER_SUBTLE)
        .width(Length::Fill)
        .into()
}

pub fn neu_editor_style(_theme: &Theme, _status: text_editor::Status) -> text_editor::Style {
    text_editor::Style {
        background: Background::Color(Color::TRANSPARENT),
        border: Border::default(),
        icon: ThemeTokens::MUTED,
        placeholder: ThemeTokens::MUTED,
        value: ThemeTokens::TEXT,
        selection: ThemeTokens::ACCENT,
    }
}

pub fn neu_pick<'a, T, L, V, Message>(
    options: L,
    selected: V,
    placeholder: &str,
    on_selected: impl Fn(T) -> Message + 'a,
) -> Element<'a, Message>
where
    T: ToString + PartialEq + Clone + 'a,
    L: std::borrow::Borrow<[T]> + 'a,
    V: std::borrow::Borrow<T> + 'a,
    Message: Clone + 'a,
{
    let picker = pick_list(options, Some(selected), on_selected)
        .placeholder(placeholder)
        .text_size(14)
        .padding(Padding::from([12.0, 14.0]))
        .width(Length::Fill)
        .style(styles::neu_pick_list)
        .menu_style(styles::neu_pick_list_menu);

    NeuSurface::new(picker, NeuKind::Inset)
        .radius(14.0)
        .border_color(BORDER_SUBTLE)
        .width(Length::Fill)
        .into()
}

pub fn neu_pick_optional<'a, T, L, Message>(
    options: L,
    selected: Option<T>,
    placeholder: &str,
    on_selected: impl Fn(T) -> Message + 'a,
) -> Element<'a, Message>
where
    T: ToString + PartialEq + Clone + 'a,
    L: std::borrow::Borrow<[T]> + 'a,
    Message: Clone + 'a,
{
    let picker = pick_list(options, selected, on_selected)
        .placeholder(placeholder)
        .text_size(14)
        .padding(Padding::from([12.0, 14.0]))
        .width(Length::Fill)
        .style(styles::neu_pick_list)
        .menu_style(styles::neu_pick_list_menu);

    NeuSurface::new(picker, NeuKind::Inset)
        .radius(14.0)
        .border_color(BORDER_SUBTLE)
        .width(Length::Fill)
        .into()
}

/// Primary orange-bordered raised submit button matching `button[type="submit"]`.
pub fn submit_button<'a, Message: Clone + 'a>(
    label: &'a str,
    enabled: bool,
    on_press: Message,
) -> Element<'a, Message> {
    let mut btn = button(
        container(text(label).size(14).color(if enabled {
            ThemeTokens::ACCENT
        } else {
            Color {
                a: 0.45,
                ..ThemeTokens::ACCENT
            }
        }))
        .width(Length::Fill)
        .align_x(Alignment::Center),
    )
    .width(Length::Fill)
    .padding(Padding::from([11.0, 17.0]))
    .style(styles::neu_button_inner(true, false, enabled));

    if enabled {
        btn = btn.on_press(on_press);
    }

    NeuSurface::new(btn, NeuKind::RaisedSoft)
        .radius(14.0)
        .border_color(ACCENT_BORDER)
        .opacity(if enabled { 1.0 } else { 0.45 })
        .width(Length::Fill)
        .into()
}

/// Compact orange-bordered action button matching `.action-button`.
pub fn action_button<'a, Message: Clone + 'a>(
    label: &'a str,
    enabled: bool,
    on_press: Message,
) -> Element<'a, Message> {
    let mut btn = button(text(label).size(12).color(if enabled {
        ThemeTokens::ACCENT
    } else {
        Color {
            a: 0.45,
            ..ThemeTokens::ACCENT
        }
    }))
    .padding(Padding::from([8.0, 11.0]))
    .style(styles::neu_button_inner(true, false, enabled));

    if enabled {
        btn = btn.on_press(on_press);
    }

    NeuSurface::new(btn, NeuKind::RaisedSoft)
        .radius(12.0)
        .border_color(ACCENT_BORDER)
        .opacity(if enabled { 1.0 } else { 0.45 })
        .into()
}

pub fn subtle_divider<'a, Message: 'a>() -> Element<'a, Message> {
    rule::Rule::horizontal(1)
        .style(|_theme| rule::Style {
            color: BORDER_SUBTLE,
            width: 1,
            radius: 0.0.into(),
            fill_mode: rule::FillMode::Full,
        })
        .into()
}

pub fn sidebar_rule<'a, Message: 'a>() -> Element<'a, Message> {
    rule::Rule::vertical(1)
        .style(|_theme| rule::Style {
            color: SIDEBAR_DIVIDER,
            width: 1,
            radius: 0.0.into(),
            fill_mode: rule::FillMode::Full,
        })
        .into()
}

pub fn modal_backdrop(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(Color::from_rgba(0.0, 0.0, 0.0, 0.72))),
        text_color: Some(ThemeTokens::TEXT),
        border: Border::default(),
        shadow: Shadow::default(),
    }
}
