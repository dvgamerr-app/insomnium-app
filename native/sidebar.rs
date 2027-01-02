use crate::model::{FOLDER_DEPTH_LIMIT, Workspace, canonical_folder};
use gpui::SharedString;
use std::collections::HashSet;

pub(crate) struct Row {
    pub action: &'static str,
    pub index: usize,
    pub label: SharedString,
    pub depth: usize,
}

#[derive(Default)]
pub(crate) struct Sidebar {
    pub rows: Vec<Row>,
    pub counts: std::collections::HashMap<String, usize>,
    pub fold_paths: Vec<String>,
    pub single_collection: bool,
    indexed_count: Option<usize>,
    search: String,
    collection: Option<String>,
}

impl Sidebar {
    pub(crate) fn invalidate(&mut self) {
        self.indexed_count = None;
    }

    pub(crate) fn searching(&self) -> bool {
        !self.search.is_empty()
    }

    pub(crate) fn update(&mut self, data: &Workspace, search: &str, only_collection: bool) -> bool {
        let collection = if only_collection {
            Some(data.editor_request().collection.as_str())
        } else {
            None
        };
        let searching = !search.is_empty();
        if self.search == search
            && self.collection.as_deref() == collection
            && self.indexed_count == Some(data.requests.len())
        {
            return false;
        }

        self.search = search.to_owned();
        self.collection = collection.map(str::to_owned);
        self.indexed_count = Some(data.requests.len());
        self.single_collection = !searching
            && data.requests.first().is_some_and(|request| {
                let name = request.collection.as_str();
                !name.is_empty()
                    && data
                        .requests
                        .iter()
                        .all(|request| request.collection == name)
                    && !data
                        .preferences
                        .collapsed
                        .iter()
                        .any(|path| path.strip_suffix('/') == Some(name))
            });
        self.rows.clear();
        self.fold_paths.clear();
        self.counts.clear();

        let collapsed: HashSet<_> = data
            .preferences
            .collapsed
            .iter()
            .map(String::as_str)
            .collect();
        let mut seen = HashSet::new();
        let mut path = String::new();
        for (index, item) in data.sidebar() {
            if collection.is_some_and(|collection| item.collection != collection) {
                continue;
            }
            if searching
                && ![
                    &item.collection,
                    &item.name,
                    &item.url,
                    &item.kind,
                    &item.method,
                ]
                .iter()
                .any(|value| value.to_lowercase().contains(search))
                && !canonical_folder(&item.folder)
                    .to_lowercase()
                    .contains(search)
            {
                continue;
            }

            path.clear();
            path.push_str(&item.collection);
            path.push('/');
            let mut depth = 0;
            let mut hidden = false;
            for (level, part) in std::iter::once(item.collection.as_str())
                .chain(
                    item.folder
                        .split('/')
                        .filter(|part| !part.is_empty())
                        .take(FOLDER_DEPTH_LIMIT),
                )
                .enumerate()
            {
                if level > 1 {
                    path.push('/');
                }
                if level > 0 {
                    path.push_str(part);
                }
                *self.counts.entry(path.clone()).or_default() += 1;
                let folded = !searching && collapsed.contains(path.as_str());
                if !seen.contains(path.as_str()) {
                    seen.insert(path.clone());
                    let arrow = if folded { "Collapsed" } else { "Expanded" };
                    self.rows.push(Row {
                        action: "Fold",
                        index: self.fold_paths.len(),
                        label: format!("{arrow} {part}").into(),
                        depth: level.min(8),
                    });
                    self.fold_paths.push(path.clone());
                }
                if folded {
                    hidden = true;
                    break;
                }
                depth = level + 1;
            }
            if !hidden {
                let pin = if item.pinned { "Pinned " } else { "" };
                self.rows.push(Row {
                    action: "Select",
                    index,
                    label: format!("{pin}{}  {}", item.request_badge(), item.name).into(),
                    depth: depth.min(9),
                });
            }
        }
        for name in data
            .library
            .empty_collections
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
        {
            let path = format!("{name}/");
            if !seen.contains(&path)
                && collection.is_none_or(|current| current == name)
                && (!searching || name.to_lowercase().contains(search))
                && !data
                    .requests
                    .iter()
                    .any(|request| request.collection == *name)
            {
                self.rows.push(Row {
                    action: "Fold",
                    index: self.fold_paths.len(),
                    label: format!(
                        "{} {name}",
                        if collapsed.contains(path.as_str()) {
                            "Collapsed"
                        } else {
                            "Expanded"
                        }
                    )
                    .into(),
                    depth: 0,
                });
                seen.insert(path.clone());
                self.fold_paths.push(path);
                self.single_collection = false;
            }
        }
        if !searching {
            let mut extra = Vec::new();
            for scope in data.preferences.scopes.keys() {
                let Some((name, folder)) = scope.split_once('/') else {
                    continue;
                };
                if folder.is_empty()
                    || collection.is_some_and(|n| n != name)
                    || !seen.contains(&format!("{name}/"))
                {
                    continue;
                }
                let mut parent = format!("{name}/");
                for (level, part) in folder.split('/').filter(|p| !p.is_empty()).enumerate() {
                    if collapsed.contains(parent.as_str()) {
                        break;
                    }
                    let path = format!("{}/{part}", parent.trim_end_matches('/'));
                    if seen.insert(path.clone()) {
                        let arrow = if collapsed.contains(path.as_str()) {
                            "Collapsed"
                        } else {
                            "Expanded"
                        };
                        extra.push((
                            name,
                            Row {
                                action: "Fold",
                                index: self.fold_paths.len(),
                                label: format!("{arrow} {part}").into(),
                                depth: (level + 1).min(8),
                            },
                        ));
                        self.fold_paths.push(path.clone());
                    }
                    parent = path;
                }
            }
            if !extra.is_empty() {
                let mut by_parent = std::collections::HashMap::<String, Vec<Row>>::new();
                for (_, row) in extra {
                    let parent = self.fold_paths[row.index].rsplit_once('/').unwrap().0;
                    by_parent.entry(parent.into()).or_default().push(row);
                }
                fn append(
                    rows: &mut Vec<Row>,
                    paths: &[String],
                    extra: &mut std::collections::HashMap<String, Vec<Row>>,
                    row: Row,
                ) {
                    let children = if row.action == "Fold" {
                        extra.remove(paths[row.index].trim_end_matches('/'))
                    } else {
                        None
                    };
                    rows.push(row);
                    for child in children.into_iter().flatten() {
                        append(rows, paths, extra, child);
                    }
                }
                for row in std::mem::take(&mut self.rows) {
                    append(&mut self.rows, &self.fold_paths, &mut by_parent, row);
                }
            }
        }
        true
    }
}
