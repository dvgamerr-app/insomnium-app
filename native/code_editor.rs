use super::*;
use gpui_component::{
    highlighter::{LanguageConfig, LanguageRegistry, SyntaxColors},
    input::RopeExt,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Syntax {
    Text,
    Json,
    Script,
    Pairs,
    Timeline,
    Results,
}

impl Syntax {
    pub(super) fn body(json: bool) -> Self {
        if json { Self::Json } else { Self::Text }
    }

    pub(super) fn language(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Script => "typescript",
            Self::Pairs => "insomnium-pairs",
            Self::Timeline => "insomnium-timeline",
            Self::Results => "insomnium-results",
            Self::Text => "insomnium-text",
        }
    }

    pub(super) fn numbered(self) -> bool {
        !matches!(self, Self::Timeline | Self::Results)
    }
}

fn register_languages() {
    static REGISTER: std::sync::Once = std::sync::Once::new();
    REGISTER.call_once(|| {
        let registry = LanguageRegistry::singleton();
        let mut plain = registry.language("json").expect("built-in JSON grammar");
        plain.name = Syntax::Text.language().into();
        plain.highlights = "".into();
        registry.register(Syntax::Text.language(), &plain);
        let script = format!(r#"{}
            (comment) @comment
            [(string) (template_string) (regex)] @string
            (number) @number
            [(true) (false) (null) (undefined)] @constant
            (property_identifier) @property
            (call_expression function: (identifier) @function)
            (call_expression function: (member_expression property: (property_identifier) @function))
            (member_expression object: (identifier) @variable)
            ["const" "let" "var" "function" "return" "if" "else" "for" "of" "in" "while"
             "try" "catch" "throw" "new" "async" "await" "class" "import" "export" "=>"] @keyword
        "#, tree_sitter_typescript::HIGHLIGHTS_QUERY);
        for (syntax, language, query) in [
            (Syntax::Script, tree_sitter_typescript::LANGUAGE_TYPESCRIPT, script.as_str()),
            (Syntax::Pairs, tree_sitter_properties::LANGUAGE, tree_sitter_properties::HIGHLIGHTS_QUERY),
            (Syntax::Timeline, tree_sitter_typescript::LANGUAGE_TYPESCRIPT, r#"
                "*" @keyword
                ">" @function
                "<" @string
                (number) @number
            "#),
            (Syntax::Results, tree_sitter_properties::LANGUAGE, "(key) @keyword"),
        ] {
            let name = syntax.language();
            registry.register(name, &LanguageConfig::new(name, language.into(), vec![], query, "", ""));
        }
    });
}

pub(super) fn state(
    value: impl Into<SharedString>,
    hint: &'static str,
    syntax: Syntax,
    window: &mut Window,
    cx: &mut Context<InputState>,
) -> InputState {
    register_languages();
    InputState::new(window, cx)
        .code_editor(syntax.language())
        .line_number(syntax.numbered())
        .soft_wrap(syntax != Syntax::Timeline)
        .rows(14)
        .placeholder(hint)
        .default_value(value)
}

pub(super) fn view(
    editor: &Entity<InputState>,
    read_only: bool,
    numbered: bool,
    size: u8,
    cx: &App,
) -> Div {
    let font = f32::from(size);
    // Keep the response search panel inside the editor when its gutter is visible.
    let lines = editor.read(cx).text().lines_len();
    let inset = if numbered && !read_only {
        let digits = lines.max(1).ilog10() + 1;
        -font * 0.50 * (5 - digits.clamp(2, 4)) as f32
    } else {
        0.
    };
    div().size_full().overflow_hidden().child(
        div().h_full().ml(px(inset)).child(
            Input::new(editor)
                .h_full()
                .disabled(read_only)
                .appearance(false)
                .font_family("Consolas")
                .text_size(px(font))
                .line_height(px((font * 1.45).round()))
                .pl(px(if numbered { 0. } else { 10. }))
                .pr_2()
                .py_2()
                .min_w_0(),
        ),
    )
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
        "keyword": { "color": key },
        "operator": { "color": key },
        "function": { "color": if theme.is_dark() { "#77caff" } else { "#005dad" } },
        "variable": { "color": literal },
        "type": { "color": literal },
        "comment": { "color": if theme.is_dark() { "#a0b2c7" } else { "#4b6174" } },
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
