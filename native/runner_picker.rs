use super::*;

#[derive(Clone)]
struct RunnerDrag {
    index: usize,
    name: String,
    background: Rgba,
    text: Rgba,
    border: Rgba,
}

impl Render for RunnerDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .max_w(rems(16.))
            .truncate()
            .rounded_md()
            .border_1()
            .border_color(self.border)
            .bg(self.background)
            .text_color(self.text)
            .text_sm()
            .px_3()
            .py_1()
            .child(self.name.clone())
    }
}

impl Client {
    pub(super) fn runner_picker(
        &self,
        items: &[(usize, bool)],
        palette: &theme::Palette,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let selected = items.iter().filter(|(_, checked)| *checked).count();
        let all = !items.is_empty() && selected == items.len();
        let editable = self.job.is_none() && self.confirm.is_none();
        let highlight = palette.selected;
        let mut execution_order = 0;
        self.accessibility
            .pane(v_flex(), "runner-request-list", cx)
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .rounded_lg()
            .border_1()
            .border_color(palette.divider)
            .bg(palette.editor)
            .child(
                h_flex()
                    .flex_none()
                    .flex_wrap()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .bg(palette.sidebar)
                    .child(self.button(
                        "Runner all",
                        0,
                        if all { "Clear all" } else { "Select all" },
                        false,
                        cx,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .text_sm()
                            .text_color(palette.secondary_text)
                            .child(format!("{selected} of {} selected", items.len())),
                    )
                    .when(editable && items.len() > 1, |header| {
                        header.child(
                            div()
                                .text_xs()
                                .text_color(palette.muted)
                                .child("Reorder with the arrows or drag"),
                        )
                    }),
            )
            .when(items.is_empty(), |pane| {
                pane.child(
                    div()
                        .p_3()
                        .text_sm()
                        .text_color(palette.muted)
                        .child("No HTTP or GraphQL requests in this scope."),
                )
            })
            .children(
                items
                    .iter()
                    .enumerate()
                    .map(|(position, &(index, checked))| {
                        let r = &self.data.requests[index];
                        execution_order += usize::from(checked);
                        let folder = if r.folder.is_empty() {
                            r.collection.clone()
                        } else {
                            format!("{} / {}", r.collection, r.folder)
                        };
                        let draggable = editable && items.len() > 1;
                        let grip = controls::drag_grip(("runner-grip", index), &palette, draggable)
                            .size(rems(1.5))
                            .when(draggable, |grip| {
                                grip.on_drag(
                                    RunnerDrag {
                                        index,
                                        name: r.name.clone(),
                                        background: palette.sidebar,
                                        text: palette.text,
                                        border: palette.divider,
                                    },
                                    |drag, _, _, cx| cx.new(|_| drag.clone()),
                                )
                            });
                        h_flex()
                            .id(("runner-request", index))
                            .flex_none()
                            .w_full()
                            .min_w_0()
                            .gap_2()
                            .px_3()
                            .py_2()
                            .border_t_1()
                            .border_color(palette.divider)
                            .when(editable, |row| {
                                row.drag_over::<RunnerDrag>(move |style, drag, _, _| {
                                    if drag.index == index {
                                        style
                                    } else {
                                        style.bg(highlight)
                                    }
                                })
                                .on_drop(cx.listener(
                                    move |app, drag: &RunnerDrag, _, cx| {
                                        if app.job.is_none()
                                            && app.confirm.is_none()
                                            && drag.index != index
                                        {
                                            app.runner_move(drag.index, index, cx);
                                            cx.notify();
                                        }
                                    },
                                ))
                            })
                            .child(grip)
                            .child(div().text_sm().text_color(palette.muted).child(if checked {
                                execution_order.to_string()
                            } else {
                                "–".to_owned()
                            }))
                            .child(
                                div()
                                    .w(rems(3.5))
                                    .flex_none()
                                    .truncate()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_xs()
                                    .text_color(theme::method(
                                        &r.method,
                                        self.data.preferences.light,
                                    ))
                                    .child(if r.kind == "GraphQL" {
                                        "GQL".to_owned()
                                    } else {
                                        r.method.clone()
                                    }),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        self.button(
                                            "Runner toggle",
                                            index,
                                            format!(
                                                "{} {}",
                                                if checked { "Checked" } else { "Unchecked" },
                                                r.name
                                            ),
                                            checked,
                                            cx,
                                        )
                                        .overflow_hidden()
                                        .justify_start(),
                                    )
                                    .child(
                                        div()
                                            .px_2()
                                            .truncate()
                                            .text_xs()
                                            .text_color(palette.muted)
                                            .child(folder),
                                    ),
                            )
                            .when(r.has_tests(), |row| {
                                row.child(
                                    div()
                                        .flex_none()
                                        .rounded_md()
                                        .bg(palette.sidebar)
                                        .px_2()
                                        .py_1()
                                        .text_xs()
                                        .text_color(palette.muted)
                                        .child("JS tests"),
                                )
                            })
                            .when(items.len() > 1, |row| {
                                row.child(
                                    h_flex()
                                        .flex_none()
                                        .gap_1()
                                        .child(if position == 0 {
                                            div().w(rems(2.)).into_any_element()
                                        } else {
                                            self.button("Runner up", index, "Move up", false, cx)
                                                .w(rems(2.))
                                                .into_any_element()
                                        })
                                        .child(if position + 1 == items.len() {
                                            div().w(rems(2.)).into_any_element()
                                        } else {
                                            self.button(
                                                "Runner down",
                                                index,
                                                "Move down",
                                                false,
                                                cx,
                                            )
                                            .w(rems(2.))
                                            .into_any_element()
                                        }),
                                )
                            })
                    }),
            )
    }
}
