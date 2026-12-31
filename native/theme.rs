use gpui::{App, Hsla, Rgba, rgb};
use gpui_component::{Theme, ThemeMode};
use std::sync::Arc;

use super::model::Preferences;

pub(super) struct Accent {
    pub name: &'static str,
    bright: u32,
    solid: u32,
    hover: u32,
}

impl Accent {
    pub fn swatch(&self, light: bool) -> Rgba {
        rgb(if light { self.solid } else { self.bright })
    }
}

pub(super) const ACCENTS: [Accent; 11] = [
    Accent {
        name: "Purple",
        bright: 0xb387ff,
        solid: 0x653ac0,
        hover: 0x754bd1,
    },
    Accent {
        name: "Blue",
        bright: 0x75b6ff,
        solid: 0x195acb,
        hover: 0x2167df,
    },
    Accent {
        name: "Sky",
        bright: 0x62d2ff,
        solid: 0x03628d,
        hover: 0x0374a5,
    },
    Accent {
        name: "Teal",
        bright: 0x46dacc,
        solid: 0x00665f,
        hover: 0x007771,
    },
    Accent {
        name: "Green",
        bright: 0x68da88,
        solid: 0x166633,
        hover: 0x18763b,
    },
    Accent {
        name: "Lime",
        bright: 0xb2da60,
        solid: 0x496416,
        hover: 0x55751a,
    },
    Accent {
        name: "Amber",
        bright: 0xffca50,
        solid: 0x865400,
        hover: 0x996100,
    },
    Accent {
        name: "Orange",
        bright: 0xff994e,
        solid: 0xa54208,
        hover: 0xbc4d0c,
    },
    Accent {
        name: "Red",
        bright: 0xff8181,
        solid: 0xb52735,
        hover: 0xc93340,
    },
    Accent {
        name: "Pink",
        bright: 0xff91c7,
        solid: 0xa82067,
        hover: 0xbd2874,
    },
    Accent {
        name: "Indigo",
        bright: 0x9da6ff,
        solid: 0x493bbf,
        hover: 0x5b4bd6,
    },
];

pub(super) fn accent_index(p: &Preferences) -> usize {
    ACCENTS
        .iter()
        .position(|a| Some(a.name) == p.accent_color.as_deref())
        .unwrap_or(0)
}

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
    pub(super) fn new(p: &Preferences) -> Self {
        let (light, nocturne) = (p.light, p.nocturne);
        let color = |dark, light_color, nocturne_color| {
            rgb(if light {
                light_color
            } else if nocturne {
                nocturne_color
            } else {
                dark
            })
        };
        let mut palette = Self {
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
        };
        let index = accent_index(p);
        if index != 0 {
            let color = &ACCENTS[index];
            palette.accent = color.swatch(light);
            palette.focus = palette.accent;
            palette.primary = rgb(color.solid);
            palette.primary_hover = rgb(color.hover);
            let tint = if light { 0.14 } else { 0.22 };
            let mix = |base: f32, accent: f32| base + (accent - base) * tint;
            let base = palette.sidebar;
            let accent = palette.accent;
            palette.selected = Rgba {
                r: mix(base.r, accent.r),
                g: mix(base.g, accent.g),
                b: mix(base.b, accent.b),
                a: 1.,
            };
        }
        palette
    }
}

pub(super) fn apply(p: &Preferences, cx: &mut App) {
    let light = p.light;
    let mode = if light {
        ThemeMode::Light
    } else {
        ThemeMode::Dark
    };
    Theme::change(mode, None, cx);
    let palette = Palette::new(p);
    let theme = Theme::global_mut(cx);
    theme.background = palette.workspace.into();
    theme.foreground = palette.text.into();
    theme.muted_foreground = palette.muted.into();
    theme.border = palette.divider.into();
    theme.input = rgb(if light { 0xb3a9c2 } else { 0x484955 }).into();
    theme.caret = palette.accent.into();
    theme.ring = theme.input;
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
        "QUERY" => (0x42d9d2, 0x006963),
        "POST" => (0xffd06a, 0x805400),
        "PUT" => (0x8acbff, 0x135c89),
        "PATCH" => (0xc49aff, 0x6b3ba8),
        "DELETE" => (0xff7e86, 0xa92e3e),
        _ => (0xb9bfd2, 0x584f6a),
    };
    rgb(if light { pale } else { dark }).into()
}
