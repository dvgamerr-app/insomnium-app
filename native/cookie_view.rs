use super::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub(super) struct CookieEditor {
    scope: Option<(Option<String>, String)>,
    search: Option<Entity<InputState>>,
    _search_subscription: Option<Subscription>,
    entries: Vec<cookies::Entry>,
    domains: Vec<String>,
    folded: BTreeSet<String>,
    draft: Option<CookieDraft>,
}

struct CookieDraft {
    old: Option<cookies::Entry>,
    fields: [Entity<InputState>; 4],
    secure: bool,
    http_only: bool,
    confirming_remove: bool,
}

const FIELDS: [&str; 4] = ["Name", "Value", "Domain", "Path"];

impl CookieDraft {
    fn new(
        entry: cookies::Entry,
        editing: bool,
        window: &mut Window,
        cx: &mut Context<Client>,
    ) -> Self {
        let values = [&entry.name, &entry.value, &entry.domain, &entry.path];
        let fields = std::array::from_fn(|index| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(values[index].clone())
                    .placeholder(FIELDS[index])
                    .masked(index == 1)
            })
        });
        Self {
            secure: entry.secure,
            http_only: entry.http_only,
            old: editing.then_some(entry),
            fields,
            confirming_remove: false,
        }
    }
}

impl Client {
    pub(super) fn prepare_cookie_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let scope = (self.workspace_root(), self.ui.collection.clone());
        if self.cookie_editor.scope.as_ref() != Some(&scope) {
            let search =
                cx.new(|cx| InputState::new(window, cx).placeholder("Search name or domain"));
            let subscription = cx.observe(&search, |_, _, cx| cx.notify());
            self.cookie_editor = CookieEditor {
                scope: Some(scope),
                search: Some(search),
                _search_subscription: Some(subscription),
                ..Default::default()
            };
        }
        let editor = &mut self.cookie_editor;
        editor.entries = cookies::entries(&self.ui.collection);
        editor.domains = editor
            .entries
            .iter()
            .map(|entry| entry.domain.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
    }

    pub(super) fn cookie_action(
        &mut self,
        action: &'static str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let collection = self.ui.collection.clone();
        if self.ui.active_tool != Some(navigation::Tool::Manage)
            || self.ui.manage_section != 3
            || self.cookie_editor.scope.as_ref()
                != Some(&(self.workspace_root(), collection.clone()))
        {
            return Err("Open the collection's Cookies section first.".into());
        }
        let editor = &mut self.cookie_editor;
        match action {
            "Cookie:fold" => {
                if let Some(domain) = editor.domains.get(index)
                    && !editor.folded.remove(domain)
                {
                    editor.folded.insert(domain.clone());
                }
            }
            "Cookie:add" | "Cookie:edit" => {
                if editor.draft.is_some() {
                    return Err("Save or discard the open cookie draft first.".into());
                }
                let editing = action == "Cookie:edit";
                let entry = if editing {
                    editor
                        .entries
                        .get(index)
                        .filter(|entry| cookies::entries(&collection).contains(entry))
                        .cloned()
                        .ok_or("The cookie has changed. Select it again.")?
                } else {
                    let request = self.data.editor_request();
                    let url = (request.collection == collection)
                        .then(|| reqwest::Url::parse(&request.url).ok())
                        .flatten()
                        .filter(|url| matches!(url.scheme(), "http" | "https" | "ws" | "wss"));
                    cookies::Entry {
                        domain: url
                            .as_ref()
                            .and_then(reqwest::Url::host_str)
                            .unwrap_or_default()
                            .into(),
                        path: "/".into(),
                        secure: url.is_some_and(|url| matches!(url.scheme(), "https" | "wss")),
                        host_only: true,
                        ..Default::default()
                    }
                };
                editor.folded.remove(&entry.domain);
                let draft = CookieDraft::new(entry, editing, window, cx);
                draft.fields[usize::from(editing)]
                    .read(cx)
                    .focus_handle(cx)
                    .focus(window);
                editor.draft = Some(draft);
            }
            "Cookie:discard" => editor.draft = None,
            action => {
                let draft = editor.draft.as_mut().ok_or("Open a cookie draft first.")?;
                match action {
                    "Cookie:secure" => draft.secure = !draft.secure,
                    "Cookie:http-only" => draft.http_only = !draft.http_only,
                    "Cookie:remove" => draft.confirming_remove = draft.old.is_some(),
                    "Cookie:keep" => draft.confirming_remove = false,
                    "Cookie:save" | "Cookie:confirm-remove" => {
                        if action == "Cookie:confirm-remove" {
                            let old = draft
                                .old
                                .as_ref()
                                .filter(|_| draft.confirming_remove)
                                .ok_or("Confirm which cookie to remove first.")?;
                            cookies::remove_entry(&collection, old)?;
                        } else {
                            let [name, value, domain, path] = draft
                                .fields
                                .each_ref()
                                .map(|input| input.read(cx).value().to_string());
                            let mut entry = draft.old.clone().unwrap_or(cookies::Entry {
                                host_only: true,
                                ..Default::default()
                            });
                            entry.name = name;
                            entry.value = value;
                            entry.domain = domain;
                            entry.path = path;
                            entry.secure = draft.secure;
                            entry.http_only = draft.http_only;
                            cookies::save_entry(&collection, draft.old.as_ref(), &entry)?;
                            editor.folded.remove(&entry.domain);
                        }
                        editor.draft = None;
                        cookies::snapshot(&mut self.data.preferences.saved_cookies)?;
                        self.schedule_save(cx);
                    }
                    _ => return Err("Unknown cookie action.".into()),
                }
            }
        }
        cx.notify();
        Ok(())
    }

    pub(super) fn cookie_view(&self, cx: &Context<Self>) -> Div {
        let editor = &self.cookie_editor;
        let palette = theme::Palette::new(&self.data.preferences);
        let query = editor.search.as_ref().map_or_else(String::new, |search| {
            search.read(cx).value().trim().to_ascii_lowercase()
        });
        let mut groups = BTreeMap::<&str, Vec<(usize, &cookies::Entry)>>::new();
        for (index, entry) in editor.entries.iter().enumerate() {
            let editing = editor.draft.as_ref().and_then(|draft| draft.old.as_ref()) == Some(entry);
            if editing
                || query.is_empty()
                || entry.name.to_ascii_lowercase().contains(&query)
                || entry.domain.to_ascii_lowercase().contains(&query)
            {
                groups
                    .entry(&entry.domain)
                    .or_default()
                    .push((index, entry));
            }
        }
        let toolbar = h_flex()
            .gap_2()
            .flex_wrap()
            .when_some(editor.search.as_ref(), |bar, search| {
                bar.child(
                    div().flex_1().min_w(rems(10.)).child(
                        self.accessibility
                            .environment_import_field(
                                11_000,
                                search.read(cx).focus_handle(cx),
                                "Search cookies by name or domain".into(),
                                false,
                            )
                            .child(Input::new(search)),
                    ),
                )
            })
            .when(editor.draft.is_none(), |bar| {
                bar.child(self.button("Cookie:add", 0, "Add cookie", false, cx))
            });
        v_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .child(toolbar)
            .when_some(editor.draft.as_ref(), |view, draft| {
                let original_visible = draft
                    .old
                    .as_ref()
                    .is_some_and(|old| editor.entries.contains(old));
                view.when(!original_visible, |view| {
                    view.child(self.cookie_form(draft, cx))
                })
            })
            .when(groups.is_empty() && editor.draft.is_none(), |view| {
                view.child(div().text_color(palette.muted).child(if query.is_empty() {
                    "No cookies in this collection."
                } else {
                    "No cookies match your search."
                }))
            })
            .children(
                editor
                    .domains
                    .iter()
                    .enumerate()
                    .filter_map(|(index, domain)| {
                        let entries = groups.get(domain.as_str())?;
                        let folded = query.is_empty()
                            && editor.folded.contains(domain)
                            && !editor
                                .draft
                                .as_ref()
                                .and_then(|draft| draft.old.as_ref())
                                .is_some_and(|old| &old.domain == domain);
                        let marker = if folded { "Collapsed" } else { "Expanded" };
                        Some(
                            v_flex()
                                .min_w_0()
                                .gap_1()
                                .border_1()
                                .border_color(palette.divider)
                                .rounded_md()
                                .p_2()
                                .child(self.button(
                                    "Cookie:fold",
                                    index,
                                    format!("{marker} {domain} ({})", entries.len()),
                                    false,
                                    cx,
                                ))
                                .when(!folded, |group| {
                                    group.children(entries.iter().map(|&(index, entry)| {
                                        if let Some(draft) = editor
                                            .draft
                                            .as_ref()
                                            .filter(|draft| draft.old.as_ref() == Some(entry))
                                        {
                                            return self.cookie_form(draft, cx);
                                        }
                                        let expiry = if entry.expires.is_empty() {
                                            "Session"
                                        } else {
                                            &entry.expires
                                        };
                                        h_flex()
                                            .w_full()
                                            .min_w_0()
                                            .flex_wrap()
                                            .gap_2()
                                            .border_t_1()
                                            .border_color(palette.divider)
                                            .pt_1()
                                            .child(self.button(
                                                "Cookie:edit",
                                                index,
                                                entry.name.clone(),
                                                false,
                                                cx,
                                            ))
                                            .child(div().text_color(palette.muted).child("••••••"))
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .truncate()
                                                    .child(entry.path.clone()),
                                            )
                                            .child(
                                                div()
                                                    .text_color(palette.muted)
                                                    .child(expiry.to_owned()),
                                            )
                                            .when(entry.secure, |row| row.child("Secure"))
                                            .when(entry.http_only, |row| row.child("HttpOnly"))
                                    }))
                                }),
                        )
                    }),
            )
    }

    fn cookie_form(&self, draft: &CookieDraft, cx: &Context<Self>) -> Div {
        let stale = draft
            .old
            .as_ref()
            .is_some_and(|old| !self.cookie_editor.entries.contains(old));
        v_flex()
            .min_w_0()
            .gap_2()
            .child(if draft.old.is_some() {
                "Edit cookie"
            } else {
                "New cookie"
            })
            .when(stale, |form| {
                form.child("This cookie changed. Discard this draft and reopen the cookie.")
            })
            .child(
                h_flex().flex_wrap().gap_2().children(
                    FIELDS.into_iter().zip(&draft.fields).enumerate().map(
                        |(index, (label, input))| {
                            v_flex()
                                .flex_1()
                                .min_w(rems(9.))
                                .gap_1()
                                .child(label)
                                .child(
                                    self.accessibility
                                        .environment_import_field(
                                            11_001 + index,
                                            input.read(cx).focus_handle(cx),
                                            label.into(),
                                            index == 1,
                                        )
                                        .child(
                                            Input::new(input)
                                                .disabled(stale || draft.confirming_remove),
                                        ),
                                )
                        },
                    ),
                ),
            )
            .when(draft.confirming_remove && !stale, |form| {
                let old = draft
                    .old
                    .as_ref()
                    .expect("removal requires an existing cookie");
                form.child(format!(
                    "Remove 1 cookie, {} on {}{}?",
                    old.name, old.domain, old.path
                ))
                .child(
                    h_flex()
                        .gap_2()
                        .flex_wrap()
                        .child(self.button("Cookie:confirm-remove", 0, "Remove cookie", false, cx))
                        .child(self.button("Cookie:keep", 0, "Keep cookie", false, cx)),
                )
            })
            .when(!draft.confirming_remove || stale, |form| {
                form.child(
                    h_flex()
                        .gap_2()
                        .flex_wrap()
                        .when(!stale, |bar| {
                            bar.child(self.button(
                                "Cookie:secure",
                                0,
                                if draft.secure {
                                    "Secure: On"
                                } else {
                                    "Secure: Off"
                                },
                                draft.secure,
                                cx,
                            ))
                            .child(self.button(
                                "Cookie:http-only",
                                0,
                                if draft.http_only {
                                    "HttpOnly: On"
                                } else {
                                    "HttpOnly: Off"
                                },
                                draft.http_only,
                                cx,
                            ))
                            .child(self.button("Cookie:save", 0, "Save cookie", false, cx))
                            .when(draft.old.is_some(), |bar| {
                                bar.child(self.button("Cookie:remove", 0, "Remove…", false, cx))
                            })
                        })
                        .child(self.button("Cookie:discard", 0, "Discard", false, cx)),
                )
            })
    }
}
