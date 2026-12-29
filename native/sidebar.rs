use crate::model::{FOLDER_DEPTH_LIMIT, Request, Workspace, canonical_folder};
use gpui::SharedString;
use std::collections::{BTreeMap, HashSet};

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
    requests: Vec<u8>,
    group_order: BTreeMap<String, Vec<String>>,
    collapsed: Vec<String>,
    search: String,
    collection: Option<String>,
}

fn request_fields(request: &Request, searching: bool) -> impl Iterator<Item = &[u8]> {
    [
        request.collection.as_bytes(),
        request.folder.as_bytes(),
        request.name.as_bytes(),
        request.method.as_bytes(),
    ]
    .into_iter()
    .chain(searching.then_some(request.url.as_bytes()))
}

impl Sidebar {
    fn matches_requests(&self, requests: &[Request], searching: bool) -> bool {
        let mut packed = self.requests.as_slice();
        for request in requests {
            let Some(rest) = packed.strip_prefix(&[u8::from(request.pinned)]) else {
                return false;
            };
            packed = rest;
            for field in request_fields(request, searching) {
                let Some(rest) = packed
                    .strip_prefix(&field.len().to_ne_bytes())
                    .and_then(|bytes| bytes.strip_prefix(field))
                else {
                    return false;
                };
                packed = rest;
            }
        }
        packed.is_empty()
    }

    pub(crate) fn update(&mut self, data: &Workspace, search: &str, only_collection: bool) -> bool {
        let collection = if only_collection {
            Some(data.requests[data.selected].collection.as_str())
        } else {
            None
        };
        let searching = !search.is_empty();
        if self.search == search
            && self.collection.as_deref() == collection
            && self.group_order == data.preferences.group_order
            && self.collapsed == data.preferences.collapsed
            && self.matches_requests(&data.requests, searching)
        {
            return false;
        }

        self.search = search.to_owned();
        self.collection = collection.map(str::to_owned);
        self.group_order.clone_from(&data.preferences.group_order);
        self.collapsed.clone_from(&data.preferences.collapsed);
        self.requests.clear();
        for request in &data.requests {
            self.requests.push(u8::from(request.pinned));
            for field in request_fields(request, searching) {
                self.requests.extend_from_slice(&field.len().to_ne_bytes());
                self.requests.extend_from_slice(field);
            }
        }
        self.single_collection = !searching
            && data.requests.first().is_some_and(|request| {
                let name = request.collection.as_str();
                !name.is_empty()
                    && data
                        .requests
                        .iter()
                        .all(|request| request.collection == name)
                    && !self
                        .collapsed
                        .iter()
                        .any(|path| path.strip_suffix('/') == Some(name))
            });
        self.rows.clear();
        self.fold_paths.clear();

        let collapsed: HashSet<_> = self.collapsed.iter().map(String::as_str).collect();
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
        true
    }
}
