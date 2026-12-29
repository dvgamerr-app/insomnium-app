use gpui::{App, Hsla, Rgba, rgb};
use gpui_component::{Theme, ThemeMode};
use std::sync::Arc;

pub(super) struct Palette {
    pub(super) workspace: Rgba,
    pub(super) text: Rgba,
    pub(super) sidebar: Rgba,
    pub(super) editor: Rgba,
    pub(super) response: Rgba,
    pub(super) muted: Rgba,
    pub(super) secondary_text: Rgba,
    pub(super) accent: Rgba,
    pub(super) focus: Rgba,
    pub(super) divider: Rgba,
    pub(super) hover: Rgba,
    pub(super) selected: Rgba,
    pub(super) primary: Rgba,
    pub(super) primary_hover: Rgba,
}

impl Palette {
    pub(super) fn new(light: bool, nocturne: bool) -> Self {
        let color = |dark, light_color, nocturne_color| {
            rgb(if light {
                light_color
            } else if nocturne {
                nocturne_color
            } else {
                dark
            })
        };
        Self {
            workspace: color(0x101116, 0xf6f5fa, 0x141021),
            text: color(0xf2f1f6, 0x211b2d, 0xf4eefc),
            sidebar: color(0x121319, 0xf0eef6, 0x191427),
            editor: color(0x0e1015, 0xffffff, 0x171223),
            response: color(0x0e1015, 0xffffff, 0x171223),
            muted: color(0xadadb9, 0x625a71, 0xb9accf),
            secondary_text: color(0xd5d3de, 0x4d435e, 0xe0d5f0),
            accent: color(0xb387ff, 0x643bb9, 0xc5a1ff),
            focus: color(0xc4a5ff, 0x663cbc, 0xd2b5ff),
            divider: color(0x30323c, 0xd8d2e1, 0x393049),
            hover: color(0x22242d, 0xe8e3f1, 0x2b233a),
            selected: color(0x33294d, 0xeaddfc, 0x3f2c55),
            primary: color(0x7044d0, 0x653ac0, 0x7445c8),
            primary_hover: color(0x7d50de, 0x754bd1, 0x8452da),
        }
    }
}

pub(super) fn apply(light: bool, nocturne: bool, cx: &mut App) {
    let mode = if light {
        ThemeMode::Light
    } else {
        ThemeMode::Dark
    };
    Theme::change(mode, None, cx);
    let palette = Palette::new(light, nocturne);
    let theme = Theme::global_mut(cx);
    theme.background = palette.workspace.into();
    theme.foreground = palette.text.into();
    theme.muted_foreground = palette.muted.into();
    theme.border = palette.divider.into();
    theme.input = rgb(if light { 0xb3a9c2 } else { 0x484955 }).into();
    theme.caret = palette.accent.into();
    theme.ring = palette.focus.into();
    theme.selection = Hsla::from(palette.accent).opacity(0.32);
    theme.primary = palette.primary.into();
    theme.primary_active = palette.primary.into();
    theme.primary_hover = palette.primary_hover.into();
    theme.primary_foreground = rgb(0xffffff).into();
    theme.secondary = palette.sidebar.into();
    theme.secondary_hover = palette.hover.into();
    theme.secondary_active = palette.selected.into();
    theme.secondary_foreground = palette.secondary_text.into();
    theme.accent = palette.hover.into();
    theme.accent_foreground = palette.text.into();
    theme.list_hover = palette.hover.into();
    theme.list_active = palette.selected.into();
    theme.popover = palette.hover.into();
    theme.popover_foreground = palette.text.into();
    theme.sidebar = palette.sidebar.into();
    theme.sidebar_border = palette.divider.into();
    theme.sidebar_foreground = palette.text.into();
    theme.title_bar = palette.sidebar.into();
    theme.title_bar_border = palette.divider.into();
    let editor = &mut Arc::make_mut(&mut theme.highlight_theme).style;
    editor.editor_background = Some(palette.editor.into());
    editor.editor_foreground = Some(palette.text.into());
    editor.editor_line_number = Some(palette.muted.into());
}

pub(super) fn method(method: &str, light: bool) -> Hsla {
    let (dark, pale) = match method {
        "GET" => (0x7deba2, 0x17663b),
        "POST" => (0xffd06a, 0x805400),
        "PUT" => (0x8acbff, 0x135c89),
        "PATCH" => (0xc49aff, 0x6b3ba8),
        "DELETE" => (0xff7e86, 0xa92e3e),
        _ => (0xb9bfd2, 0x584f6a),
    };
    rgb(if light { pale } else { dark }).into()
}
