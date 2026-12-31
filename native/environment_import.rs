use super::*;
use std::collections::{HashMap, HashSet};

const PAGE_SIZE: usize = 20;

struct Variable {
    name: String,
    value: String,
}

struct Edit {
    name: Entity<InputState>,
    value: Entity<InputState>,
}

struct Destination {
    name: String,
    original: Option<String>,
    current: HashMap<usize, String>,
    changes: Vec<usize>,
}

pub(super) struct Review {
    source: SharedString,
    editor: Entity<InputState>,
    original: SharedString,
    collection: String,
    environment: String,
    target: Entity<InputState>,
    destination: Destination,
    variables: Vec<Variable>,
    edits: HashMap<usize, Edit>,
    expanded: bool,
    update: bool,
    page: usize,
}

pub(super) struct Undo {
    collection: String,
    destination: String,
    previous_selection: String,
    original: Option<String>,
    imported: String,
}

fn assignment(line: &str) -> Option<(&str, &str)> {
    if line.trim_start().starts_with('#') {
        return None;
    }
    line.split_once('=')
        .map(|(name, value)| (name.trim(), value))
        .filter(|(name, _)| !name.is_empty())
}

fn valid_environment_name(name: &str) -> bool {
    name.len() <= 1024
        && !name.contains('/')
        && !matches!(name, "." | "..")
        && !name.chars().any(char::is_control)
        && !git::private_literal(name)
}

fn private_value(name: &str, value: &str) -> bool {
    git::private_literal(&format!("{name}={value}"))
        || git::private_literal(value)
        || git::private_json_fields(value)
}

impl Destination {
    fn new(name: String, original: Option<String>, variables: &[Variable]) -> Self {
        let assignments: HashMap<_, _> = original
            .as_deref()
            .unwrap_or_default()
            .lines()
            .filter_map(assignment)
            .collect();
        let current: HashMap<_, _> = variables
            .iter()
            .enumerate()
            .filter_map(|(i, row)| assignments.get(row.name.as_str()).map(|v| (i, (*v).into())))
            .collect();
        let changes = variables
            .iter()
            .enumerate()
            .filter(|(i, row)| current.get(i) != Some(&row.value))
            .map(|(i, _)| i)
            .collect();
        Self {
            name,
            original,
            current,
            changes,
        }
    }
}

impl Review {
    fn incoming(&self, index: usize, cx: &Context<Client>) -> (SharedString, SharedString) {
        let row = &self.variables[index];
        self.edits.get(&index).map_or_else(
            || (row.name.clone().into(), row.value.clone().into()),
            |edit| (edit.name.read(cx).value(), edit.value.read(cx).value()),
        )
    }

    fn keeps(&self, index: usize, name: &str) -> bool {
        !self.update
            && name == self.variables[index].name
            && self.destination.current.contains_key(&index)
    }

    fn visible_rows(&self) -> &[usize] {
        let start = self.page * PAGE_SIZE;
        &self.destination.changes[start..(start + PAGE_SIZE).min(self.destination.changes.len())]
    }

    fn prepare_edits(&mut self, window: &mut Window, cx: &mut Context<Client>) {
        if !self.expanded {
            return;
        }
        for index in self.visible_rows().to_vec() {
            self.edits.entry(index).or_insert_with(|| {
                let row = &self.variables[index];
                let name = cx.new(|cx| InputState::new(window, cx).default_value(row.name.clone()));
                let value = cx.new(|cx| {
                    InputState::new(window, cx)
                        .default_value(row.value.clone())
                        .masked(private_value(&row.name, &row.value))
                });
                for input in [&name, &value] {
                    cx.subscribe(input, |_, _, event: &InputEvent, cx| {
                        if matches!(event, InputEvent::Change) {
                            cx.notify();
                        }
                    })
                    .detach();
                }
                Edit { name, value }
            });
        }
    }
}

fn merge<'a>(
    original: &'a str,
    vars: impl Iterator<Item = (&'a str, &'a str, &'a str)>,
) -> Result<String, String> {
    let lines = original.split_inclusive('\n');
    // Environment evaluation uses the last assignment when a name occurs twice.
    let existing: HashMap<_, _> = lines
        .clone()
        .enumerate()
        .filter_map(|(i, line)| assignment(line).map(|(name, _)| (name, i)))
        .collect();
    let mut replace = HashMap::new();
    let mut append = Vec::new();
    let mut destinations = HashSet::new();
    for (name, destination, value) in vars {
        if let Some(i) = existing.get(destination) {
            if name != destination {
                return Err("A renamed variable would overwrite an existing variable".into());
            }
            replace.insert(*i, value);
        } else {
            append.push((destination, value));
        }
        if !destinations.insert(destination) {
            return Err("Two imported variables would have the same destination name".into());
        }
    }

    let mut output = String::with_capacity(original.len());
    for (i, line) in lines.enumerate() {
        if let Some(value) = replace.get(&i) {
            let (name, _) = line.split_once('=').expect("replacement is an assignment");
            output.push_str(name);
            output.push('=');
            output.push_str(value);
            if line.ends_with("\r\n") {
                output.push('\r');
            }
            if line.ends_with('\n') {
                output.push('\n');
            }
        } else {
            output.push_str(line);
        }
    }
    let newline = if original.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    for (name, value) in append {
        if !output.is_empty() && !output.ends_with('\n') {
            output.push_str(newline);
        }
        output.push_str(name);
        output.push('=');
        output.push_str(value);
    }
    Ok(output)
}

impl Client {
    fn environment_import_destination(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(review) = &mut self.env_review else {
            return;
        };
        let name = review.target.read(cx).value().trim().to_owned();
        if name == review.destination.name {
            return;
        }
        let original = self
            .data
            .preferences
            .environments
            .get(&format!("{}/{name}", review.collection))
            .cloned();
        review.destination = Destination::new(name, original, &review.variables);
        review.page = 0;
        review.prepare_edits(window, cx);
        cx.notify();
    }

    pub(super) fn import_environment(
        &mut self,
        action: &str,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if action == "Env cancel" {
            self.env_review = None;
            self.message = "Environment import cancelled.".into();
            return Ok(());
        }
        if action == "Env undo" {
            return self.undo_environment_import(window, cx);
        }

        let collection = self.ui.collection.clone();
        let environment = self.context_environment().to_owned();
        let source = self.fields[5].read(cx).value();
        let editor = self.fields[29].clone();
        let original = editor.read(cx).value();
        if action == "Import env" {
            self.env_review = None;
            if source.len() > 32 * 1024 * 1024 {
                return Err("Import exceeds 32 MiB".into());
            }
            let imported = transfer::postman_environment(&source)?
                .filter(|item| !item.variables.is_empty())
                .ok_or("No enabled public environment variables")?;
            let name = imported
                .name
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty() && valid_environment_name(name))
                .unwrap_or(&environment)
                .to_owned();
            let target = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Base environment")
                    .default_value(name.clone())
            });
            cx.subscribe_in(
                &target,
                window,
                |app, input, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::Change)
                        && app
                            .env_review
                            .as_ref()
                            .is_some_and(|review| review.target == *input)
                    {
                        app.environment_import_destination(window, cx);
                    }
                },
            )
            .detach();
            let variables: Vec<_> = imported
                .variables
                .lines()
                .filter_map(assignment)
                .map(|(name, value)| Variable {
                    name: name.into(),
                    value: value.into(),
                })
                .collect();
            let existing = self
                .data
                .preferences
                .environments
                .get(&format!("{collection}/{name}"))
                .cloned();
            self.env_review = Some(Review {
                source,
                editor,
                original,
                collection,
                environment,
                target,
                destination: Destination::new(name, existing, &variables),
                variables,
                edits: HashMap::new(),
                expanded: false,
                update: false,
                page: 0,
            });
            self.show_tool(Tool::Import);
            self.message = "Review the destination before importing.".into();
            return Ok(());
        }

        let review = self
            .env_review
            .as_mut()
            .ok_or("Review the environment import first")?;
        let prefix = format!("{}/", review.collection);
        let key = format!("{prefix}{}", review.destination.name);
        if review.collection != collection
            || review.environment != environment
            || review.source != source
            || review.editor != editor
            || review.original != original
            || self.data.preferences.environments.get(&key) != review.destination.original.as_ref()
        {
            self.env_review = None;
            return Err(
                "The import source or destination changed. Review the import again.".into(),
            );
        }

        match action {
            "Env destination" => {
                let name = if index == 0 {
                    String::new()
                } else {
                    self.data
                        .preferences
                        .environments
                        .keys()
                        .filter_map(|key| key.strip_prefix(&prefix))
                        .filter(|name| !name.is_empty())
                        .nth(index - 1)
                        .ok_or("Environment missing")?
                        .to_owned()
                };
                review
                    .target
                    .update(cx, |state, cx| state.set_value(name, window, cx));
                self.environment_import_destination(window, cx);
            }
            "Env changes" => review.expanded = !review.expanded,
            "Env policy" => review.update = index == 1,
            "Env previous" => review.page = review.page.saturating_sub(1),
            "Env next" => {
                let pages = review.destination.changes.len().div_ceil(PAGE_SIZE);
                review.page = (review.page + 1).min(pages.saturating_sub(1));
            }
            "Env apply" => {
                let name = review.target.read(cx).value();
                let name = name.trim();
                if !valid_environment_name(name) {
                    return Err("Enter a valid environment name".into());
                }
                if name != review.destination.name {
                    return Err("The destination changed. Review the import again.".into());
                }
                let names: HashSet<_> = review
                    .variables
                    .iter()
                    .map(|row| row.name.as_str())
                    .collect();
                let mut vars = Vec::new();
                for &index in &review.destination.changes {
                    let row = &review.variables[index];
                    let (destination, value) = review.incoming(index, cx);
                    if review.keeps(index, &destination) {
                        continue;
                    }
                    if !transfer::valid_postman_variable_key(&destination) {
                        return Err("Enter a valid name for each imported variable".into());
                    }
                    if destination.as_str() != row.name && names.contains(destination.as_str()) {
                        return Err(
                            "A new variable name must differ from every imported name".into()
                        );
                    }
                    if value.chars().any(char::is_control) {
                        return Err("Imported variable values must be single-line text".into());
                    }
                    if private_value(&destination, &value) {
                        return Err(
                            "Move credentials and local paths to private variables before saving"
                                .into(),
                        );
                    }
                    vars.push((row.name.as_str(), destination, value));
                }
                if vars
                    .iter()
                    .map(|(_, name, value)| name.len() + value.len() + 2)
                    .sum::<usize>()
                    .saturating_sub(1)
                    > 64 * 1024
                {
                    return Err("Imported variables exceed 64 KiB".into());
                }
                let before = review.destination.original.as_deref().unwrap_or_default();
                let output = merge(
                    before,
                    vars.iter().map(|(name, destination, value)| {
                        (*name, destination.as_str(), value.as_str())
                    }),
                )?;
                if output == before {
                    self.env_review = None;
                    self.message = "No environment values changed.".into();
                    return Ok(());
                }
                if git::private_literal(&output) || git::private_json_fields(&output) {
                    return Err(
                        "Move credentials and local paths to private variables before saving"
                            .into(),
                    );
                }
                let undo = Undo {
                    collection: review.collection.clone(),
                    destination: name.to_owned(),
                    previous_selection: environment,
                    original: review.destination.original.clone(),
                    imported: output,
                };
                self.env_review = None;
                self.data
                    .preferences
                    .environments
                    .insert(key, undo.imported.clone());
                if undo.destination == undo.previous_selection {
                    editor.update(cx, |state, cx| {
                        state.set_value(undo.imported.clone(), window, cx)
                    });
                } else {
                    self.select_import_environment(&undo.collection, &undo.destination, window, cx);
                }
                self.env_import_undo = Some(undo);
                self.schedule_save(cx);
                self.show_tool(Tool::Environment);
                self.message = "Environment imported.".into();
                return Ok(());
            }
            _ => unreachable!(),
        }
        if let Some(review) = &mut self.env_review {
            review.prepare_edits(window, cx);
        }
        Ok(())
    }

    fn select_import_environment(
        &mut self,
        collection: &str,
        environment: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selection = &mut self.data.preferences.selected_env;
        if environment.is_empty() {
            selection.remove(collection);
        } else {
            selection.insert(collection.into(), environment.into());
        }
        self.refresh_environment(window, cx);
    }

    fn undo_environment_import(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let undo = self
            .env_import_undo
            .take()
            .ok_or("No environment import to undo")?;

        let key = format!("{}/{}", undo.collection, undo.destination);
        if self.context_collection() != undo.collection
            || self.context_environment() != undo.destination
            || self.data.preferences.environments.get(&key) != Some(&undo.imported)
            || self.fields[29].read(cx).value().as_str() != undo.imported
        {
            return Err("The destination changed. The import could not be undone.".into());
        }
        if let Some(original) = &undo.original {
            self.data
                .preferences
                .environments
                .insert(key, original.clone());
        } else {
            self.data.preferences.environments.remove(&key);
            if !undo.destination.is_empty() {
                self.data
                    .tokens
                    .retain(|_, token| token.environment_key != key);
                for entry in &mut self.data.history {
                    if entry.request.collection == undo.collection
                        && entry.environment.as_deref() == Some(undo.destination.as_str())
                    {
                        entry.detached = true;
                    }
                }
            }
        }
        if undo.destination == undo.previous_selection {
            self.fields[29].update(cx, |state, cx| {
                state.set_value(undo.original.unwrap_or_default(), window, cx)
            });
        } else {
            self.select_import_environment(&undo.collection, &undo.previous_selection, window, cx);
        }
        self.schedule_save(cx);
        self.message = "Environment import undone.".into();
        Ok(())
    }

    pub(super) fn environment_import_undo(&self, cx: &Context<Self>) -> Option<Div> {
        self.env_import_undo
            .as_ref()
            .filter(|undo| {
                self.context_collection() == undo.collection
                    && self.context_environment() == undo.destination
                    && self.fields[29].read(cx).value().as_str() == undo.imported
                    && self
                        .data
                        .preferences
                        .environments
                        .get(&format!("{}/{}", undo.collection, undo.destination))
                        == Some(&undo.imported)
            })
            .map(|_| {
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(self.button("Env undo", 0, "Undo", false, cx))
                    .child(
                        div()
                            .text_sm()
                            .child("Restore the values before the last import."),
                    )
            })
    }

    pub(super) fn environment_review(&self, cx: &Context<Self>) -> Option<Div> {
        let review = self.env_review.as_ref()?;
        let destination = &review.destination;
        let has_conflict = destination
            .changes
            .iter()
            .any(|index| destination.current.contains_key(index));
        let mut added = 0;
        let mut updated = 0;
        let mut kept = 0;
        for &index in &destination.changes {
            let (name, value) = review.incoming(index, cx);
            if review.keeps(index, &name) {
                kept += 1;
            } else if let Some(current) = destination
                .current
                .get(&index)
                .filter(|_| name.as_str() == review.variables[index].name)
            {
                updated += usize::from(current != value.as_str());
            } else {
                added += 1;
            }
        }
        let pages = destination.changes.len().div_ceil(PAGE_SIZE);
        let key = |action, label| self.button(action, 0, label, false, cx);
        let prefix = format!("{}/", review.collection);
        Some(
            v_flex()
                .gap_3()
                .child(div().text_sm().child(format!(
                    "{} / {} · {} variables",
                    review.collection,
                    if destination.name.is_empty() {
                        "Base environment"
                    } else {
                        &destination.name
                    },
                    review.variables.len()
                )))
                .child(div().text_sm().child("Import as"))
                .child(
                    self.accessibility
                        .environment_import_field(
                            0,
                            review.target.read(cx).focus_handle(cx),
                            "Import as".into(),
                            false,
                        )
                        .child(Input::new(&review.target).disabled(self.job.is_some())),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .flex_wrap()
                        .child(self.button(
                            "Env destination",
                            0,
                            "Base environment",
                            destination.name.is_empty(),
                            cx,
                        ))
                        .children(
                            self.data
                                .preferences
                                .environments
                                .keys()
                                .filter_map(|key| key.strip_prefix(&prefix))
                                .filter(|name| !name.is_empty())
                                .enumerate()
                                .map(|(i, name)| {
                                    self.button(
                                        "Env destination",
                                        i + 1,
                                        name.to_owned(),
                                        destination.name == name,
                                        cx,
                                    )
                                }),
                        ),
                )
                .when(has_conflict, |ui| {
                    ui.child(
                        h_flex()
                            .gap_1()
                            .flex_wrap()
                            .child(self.button(
                                "Env policy",
                                0,
                                "Keep existing values",
                                !review.update,
                                cx,
                            ))
                            .child(self.button("Env policy", 1, "Update all", review.update, cx)),
                    )
                })
                .when(!destination.changes.is_empty(), |ui| {
                    ui.child(key(
                        "Env changes",
                        if review.expanded {
                            "Hide changes"
                        } else {
                            "View changes"
                        },
                    ))
                })
                .when(review.expanded && !destination.changes.is_empty(), |ui| {
                    ui.child(columns("Name", "Current", "Incoming"))
                        .children(review.visible_rows().iter().map(|&index| {
                            let row = &review.variables[index];
                            let edit = &review.edits[&index];
                            let field = |offset, input: &Entity<InputState>, label, masked| {
                                self.accessibility
                                    .environment_import_field(
                                        1 + index * 2 + offset,
                                        input.read(cx).focus_handle(cx),
                                        label,
                                        masked,
                                    )
                                    .child(Input::new(input).disabled(self.job.is_some()))
                            };
                            let current = destination.current.get(&index).map_or_else(
                                || "—".to_owned(),
                                |value| {
                                    if private_value(&row.name, value) {
                                        "••••".to_owned()
                                    } else {
                                        let mut preview: String = value.chars().take(160).collect();
                                        if preview.len() < value.len() {
                                            preview.push('…');
                                        }
                                        preview
                                    }
                                },
                            );
                            h_flex()
                                .gap_1()
                                .child(div().flex_1().min_w_0().child(field(
                                    0,
                                    &edit.name,
                                    format!("New name for {}", row.name),
                                    false,
                                )))
                                .child(div().flex_1().min_w_0().truncate().text_sm().child(current))
                                .child(div().flex_1().min_w_0().child(field(
                                    1,
                                    &edit.value,
                                    format!("Incoming value for {}", row.name),
                                    private_value(&row.name, &row.value),
                                )))
                        }))
                        .when(pages > 1, |ui| {
                            ui.child(
                                h_flex()
                                    .gap_1()
                                    .when(review.page > 0, |d| {
                                        d.child(key("Env previous", "Previous variables"))
                                    })
                                    .child(format!("Page {} of {pages}", review.page + 1))
                                    .when(review.page + 1 < pages, |d| {
                                        d.child(key("Env next", "Next variables"))
                                    }),
                            )
                        })
                })
                .child(
                    h_flex()
                        .gap_2()
                        .flex_wrap()
                        .child(div().text_sm().flex_1().child(format!(
                            "{} · {added} new · {updated} changed · {kept} kept",
                            if review.update {
                                "Update all"
                            } else {
                                "Keep existing values"
                            }
                        )))
                        .child(key("Env cancel", "Cancel"))
                        .child(key("Env apply", "Import")),
                ),
        )
    }
}

fn columns(
    name: impl Into<SharedString>,
    current: impl Into<SharedString>,
    incoming: impl Into<SharedString>,
) -> Div {
    h_flex()
        .gap_1()
        .text_sm()
        .child(div().flex_1().min_w_0().truncate().child(name.into()))
        .child(div().flex_1().min_w_0().truncate().child(current.into()))
        .child(div().flex_1().min_w_0().truncate().child(incoming.into()))
}
#[cfg(test)]
mod tests {
    use super::merge;

    #[test]
    fn applies_reviewed_variables_and_preserves_other_lines() {
        let original = "# A=comment\r\n A =old\r\nA=effective\r\nB=keep";
        assert_eq!(
            merge(
                original,
                [("A", "A", "new=value"), ("B", "C", "other"), ("D", "D", "")].into_iter()
            )
            .unwrap(),
            "# A=comment\r\n A =old\r\nA=new=value\r\nB=keep\r\nC=other\r\nD=",
        );
    }

    #[test]
    fn rejects_existing_and_shared_rename_destinations() {
        assert!(merge("A=old", [("B", "A", "new")].into_iter()).is_err());
        assert!(merge("", [("A", "X", "1"), ("B", "X", "2")].into_iter()).is_err());
    }
}
