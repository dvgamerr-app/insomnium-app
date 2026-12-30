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
                && ![&item.collection, &item.name, &item.url, &item.method]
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
                let folded = !searching && collapsed.contains(path.as_str());
                if !seen.contains(path.as_str()) {
                    seen.insert(path.clone());
                    let arrow = if folded { "▸" } else { "▾" };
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
                let pin = if item.pinned { "★ " } else { "" };
                self.rows.push(Row {
                    action: "Select",
                    index,
                    label: format!("{pin}{}  {}", item.method, item.name).into(),
                    depth: depth.min(9),
                });
            }
        }
        for name in data.library.items.keys() {
            let path = format!("{name}/");
            if data.library.empty_collections.contains(name)
                && !seen.contains(&path)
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
                    label: format!("▸ {name}").into(),
                    depth: 0,
                });
                self.fold_paths.push(path);
                self.single_collection = false;
            }
        }
        true
    }
}
