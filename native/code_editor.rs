use super::*;
use gpui_component::highlighter::{LanguageRegistry, SyntaxColors};

pub(super) fn language(json: bool) -> &'static str {
    if json {
        return "json";
    }

    // GPUI's minimal grammar bundle needs an explicit plain-text configuration.
    const PLAIN: &str = "insomnium-text";
    static REGISTER_PLAIN: std::sync::Once = std::sync::Once::new();
    REGISTER_PLAIN.call_once(|| {
        let registry = LanguageRegistry::singleton();
        let mut plain = registry.language("json").expect("built-in JSON grammar");
        plain.name = PLAIN.into();
        plain.highlights = "".into();
        registry.register(PLAIN, &plain);
    });
    PLAIN
}

pub(super) fn state(
    value: impl Into<SharedString>,
    hint: &'static str,
    json: bool,
    window: &mut Window,
    cx: &mut Context<InputState>,
) -> InputState {
    InputState::new(window, cx)
        .code_editor(language(json))
        .rows(14)
        .placeholder(hint)
        .default_value(value)
}

pub(super) fn view(
    editor: &Entity<InputState>,
    read_only: bool,
    window: &Window,
    cx: &App,
) -> Input {
    let focused = editor.read(cx).focus_handle(cx).is_focused(window);
    Input::new(editor)
        .h_full()
        .disabled(read_only)
        .appearance(false)
        .font_family("Consolas")
        .text_size(rems(1.0))
        .line_height(rems(1.4))
        .px_3()
        .py_2()
        .min_w_0()
        .border_1()
        .border_color(if focused {
            cx.theme().ring
        } else {
            Hsla::transparent_black()
        })
}

pub(super) fn address(
    editor: &Entity<InputState>,
    method: bool,
    light: bool,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let state = editor.read(cx);
    let (font_size, inset_left, inset_right) = if method {
        (rems(0.875), rems(0.375), rems(0.125))
    } else {
        (rems(0.95), rems(0.75), rems(0.75))
    };
    let input = Input::new(editor)
        .appearance(false)
        .font_family("Consolas")
        .text_size(font_size)
        .line_height(rems(1.25))
        .pl(inset_left)
        .pr(inset_right)
        .py_0()
        .when(method, |input| input.font_weight(FontWeight::SEMIBOLD));
    if state.focus_handle(cx).is_focused(window) || !(1..=8 * 1024).contains(&state.text().len()) {
        return input.into_any_element();
    }

    let value = state.value();
    let mut colors = Vec::new();
    if method {
        colors.push((
            0..value.len(),
            HighlightStyle {
                color: Some(theme::method(value.as_ref(), light)),
                ..Default::default()
            },
        ));
    } else {
        let variable = HighlightStyle {
            color: Some(rgb(if light { 0x70299a } else { 0xd4a0ff }).into()),
            ..Default::default()
        };
        let mut offset = 0;
        while let Some(start) = value[offset..].find("{{") {
            let start = offset + start;
            let Some(end) = value[start + 2..].find("}}") else {
                break;
            };
            if colors.len() == 64 {
                return input.into_any_element();
            }
            offset = start + 2 + end + 2;
            colors.push((start..offset, variable));
        }
    }
    if colors.is_empty() {
        return input.into_any_element();
    }

    // The original input keeps its layout and hit target beneath the display text.
    div()
        .relative()
        .w_full()
        .child(input.opacity(0.))
        .child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .pl(inset_left)
                .pr(inset_right)
                .font_family("Consolas")
                .text_size(font_size)
                .line_height(rems(1.25))
                .when(method, |d| d.font_weight(FontWeight::SEMIBOLD))
                .overflow_hidden()
                .whitespace_nowrap()
                .child(StyledText::new(value).with_highlights(colors)),
        )
        .into_any_element()
}

pub(super) fn apply_theme(cx: &mut App) {
    let theme = Theme::global_mut(cx);
    let (key, string, literal) = if theme.is_dark() {
        ("#d4a0ff", "#92eea7", "#ffcf70")
    } else {
        ("#70299a", "#12613a", "#854900")
    };
    let colors: SyntaxColors = serde_json::from_value(serde_json::json!({
        "property": { "color": key },
        "string": { "color": string },
        "string.escape": { "color": string },
        "number": { "color": literal },
        "boolean": { "color": literal },
        "constant": { "color": literal }
    }))
    .expect("valid editor syntax colors");
    let style = &mut Arc::make_mut(&mut theme.highlight_theme).style;
    style.editor_background = Some(Hsla::transparent_black());
    style.editor_active_line = None;
    style.syntax = colors;
}
