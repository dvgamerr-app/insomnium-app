use crate::model::{FOLDER_DEPTH_LIMIT, Request, Workspace, canonical_folder};
use std::collections::{BTreeMap, HashMap, HashSet};

fn within(value: &str, base: &str) -> bool {
    value == base
        || value
            .strip_prefix(base)
            .is_some_and(|tail| tail.starts_with('/'))
}

impl Workspace {
    pub(crate) fn group_folder(&self, folder_path: Option<&str>) -> Result<String, String> {
        let current = canonical_folder(&self.requests[self.selected].folder);
        let Some(path) = folder_path else {
            return Ok(current);
        };
        if path.is_empty() || canonical_folder(path) != path || !within(&current, path) {
            return Err("Choose a folder in the selected request's path".into());
        }
        Ok(path.to_owned())
    }

    pub fn sidebar(&self) -> Vec<(usize, &Request)> {
        let mut ordered = self.requests.iter().enumerate().collect::<Vec<_>>();
        if self.preferences.group_order.is_empty() {
            let compare = |(left_index, left): &(usize, &Request),
                           (right_index, right): &(usize, &Request)| {
                left.collection
                    .cmp(&right.collection)
                    .then_with(|| {
                        left.folder
                            .split('/')
                            .filter(|part| !part.is_empty())
                            .cmp(right.folder.split('/').filter(|part| !part.is_empty()))
                    })
                    .then_with(|| right.pinned.cmp(&left.pinned))
                    .then_with(|| left_index.cmp(right_index))
            };
            if !ordered.is_sorted_by(|left, right| compare(left, right).is_le()) {
                ordered.sort_unstable_by(compare);
            }
            return ordered;
        }
        let by_parent: std::collections::HashMap<_, std::collections::HashMap<_, _>> = self
            .preferences
            .group_order
            .iter()
            .map(|(parent, names)| {
                (
                    parent.as_str(),
                    names
                        .iter()
                        .enumerate()
                        .map(|(rank, name)| (name.as_str(), rank))
                        .collect(),
                )
            })
            .collect();
        ordered.sort_by_cached_key(|(_, r)| {
            let mut path = String::new();
            let key = std::iter::once(r.collection.as_str())
                .chain(r.folder.split('/').filter(|s| !s.is_empty()))
                .map(|name| {
                    let rank = by_parent
                        .get(path.as_str())
                        .and_then(|order| order.get(name))
                        .copied()
                        .unwrap_or(usize::MAX);
                    if !path.is_empty() {
                        path.push('/')
                    }
                    path.push_str(name);
                    (rank, name)
                })
                .collect::<Vec<_>>();
            (key, !r.pinned)
        });
        ordered
    }

    pub fn shift_group(
        &mut self,
        folder: bool,
        up: bool,
        folder_path: Option<&str>,
    ) -> Result<(), String> {
        let current = &self.requests[self.selected];
        let current_folder = if folder {
            self.group_folder(folder_path)?
        } else {
            String::new()
        };
        let (parent, selected) = if folder {
            if current_folder.is_empty() {
                return Err("Select a request in a folder".into());
            }
            let (path, name) = current_folder
                .rsplit_once('/')
                .unwrap_or(("", &current_folder));
            (
                if path.is_empty() {
                    current.collection.clone()
                } else {
                    format!("{}/{path}", current.collection)
                },
                name,
            )
        } else {
            (String::new(), current.collection.as_str())
        };
        let mut names = Vec::new();
        for (_, item) in self.sidebar() {
            let item_folder;
            let name = if folder {
                item_folder = canonical_folder(&item.folder);
                let Some(rest) = item_folder
                    .strip_prefix(&current_folder[..current_folder.len() - selected.len()])
                else {
                    continue;
                };
                if item.collection != current.collection || rest.is_empty() {
                    continue;
                }
                rest.split('/').next().unwrap()
            } else {
                item.collection.as_str()
            };
            if !name.is_empty() && names.last().map(String::as_str) != Some(name) {
                names.push(name.to_owned())
            }
        }
        let i = names
            .iter()
            .position(|name| name == selected)
            .ok_or("Group missing")?;
        let target = i
            .checked_add_signed(if up { -1 } else { 1 })
            .filter(|j| *j < names.len())
            .ok_or("No more sibling groups in that direction")?;
        names.swap(i, target);
        self.preferences.group_order.insert(parent, names);
        Ok(())
    }

    pub fn detach_history(&mut self, removed: impl Fn(&str) -> bool) {
        for entry in &mut self.history {
            if removed(&entry.request.id) {
                entry.detached = true;
            }
        }
    }
    pub fn retire_collection(&mut self, name: &str) {
        let p = &mut self.preferences;
        let prefix = format!("{name}/");
        p.scopes.retain(|key, _| !key.starts_with(&prefix));
        p.environments.retain(|key, _| !key.starts_with(&prefix));
        p.group_order
            .retain(|key, _| key != name && !key.starts_with(&prefix));
        if let Some(names) = p.group_order.get_mut("") {
            names.retain(|n| n != name)
        }
        p.selected_env.remove(name);
        p.saved_cookies.remove(name);
        p.collapsed.retain(|key| !key.starts_with(&prefix));
    }
    pub fn reserved_collection(&self, name: &str) -> bool {
        let p = &self.preferences;
        let prefix = format!("{name}/");
        p.scopes
            .keys()
            .chain(p.environments.keys())
            .any(|key| key.starts_with(&prefix))
            || p.selected_env.contains_key(name)
            || p.saved_cookies.contains_key(name)
    }

    pub fn new_folder_request(&self, raw: &str) -> Result<Request, String> {
        let name = raw.trim();
        if raw.chars().any(char::is_control)
            || name
                .split('/')
                .any(|part| matches!(part.trim(), "" | "." | ".."))
        {
            return Err(
                "Enter a group name without empty, dot, or control-character components".into(),
            );
        }
        if name.split('/').count() > FOLDER_DEPTH_LIMIT {
            return Err(format!(
                "Folder paths support up to {FOLDER_DEPTH_LIMIT} levels"
            ));
        }
        let collection = &self.requests[self.selected].collection;
        if self.requests.iter().any(|request| {
            &request.collection == collection && within(&canonical_folder(&request.folder), name)
        }) {
            return Err("That folder is already in use".into());
        }
        let prefix = format!("{collection}/");
        if self.preferences.scopes.keys().any(|key| {
            key.strip_prefix(&prefix)
                .is_some_and(|path| within(&canonical_folder(path), name))
        }) {
            return Err("That folder is reserved by existing workspace settings".into());
        }
        Ok(Request {
            collection: collection.clone(),
            folder: name.into(),
            ..Request::new()
        })
    }

    pub fn duplicate_request(
        &self,
        source: &Request,
    ) -> Result<(Request, Option<Vec<String>>), String> {
        let id = uuid::Uuid::new_v4().to_string();
        let (mut copy, drafts) = self.copy_request(source, &id, |owner| {
            (owner == source.id).then_some(id.as_str())
        })?;
        let names: HashSet<_> = self
            .requests
            .iter()
            .filter(|request| request.collection == source.collection)
            .map(|request| request.name.as_str())
            .collect();
        let base = format!("{} copy", source.name);
        let mut name = base.clone();
        let mut suffix = 2;
        while names.contains(name.as_str()) {
            name = format!("{base} {suffix}");
            suffix += 1;
        }
        copy.name = name;
        Ok((copy, drafts))
    }

    fn copy_request<'id>(
        &self,
        source: &Request,
        id: &str,
        resolve: impl Fn(&str) -> Option<&'id str> + Copy,
    ) -> Result<(Request, Option<Vec<String>>), String> {
        let mut copy = source.clone();
        copy.id = id.to_owned();
        copy.file_cookies.clear();
        for field in [
            &mut copy.method,
            &mut copy.url,
            &mut copy.headers,
            &mut copy.body,
            &mut copy.query,
            &mut copy.auth,
        ]
        .into_iter()
        .chain(copy.disabled_headers.iter_mut().map(|(_, row)| row))
        .chain(copy.disabled_query.iter_mut().map(|(_, row)| row))
        .chain(copy.disabled_form.iter_mut().map(|(_, row)| row))
        {
            *field = crate::templates::copy_response_owners(field, resolve)?;
        }
        let drafts = self
            .preferences
            .socket_messages
            .get(&source.id)
            .map(|messages| {
                messages
                    .iter()
                    .map(|text| crate::templates::copy_response_owners(text, resolve))
                    .collect::<Result<Vec<_>, String>>()
            })
            .transpose()?;
        if drafts.as_ref().is_some_and(|messages| {
            messages.len() > 32
                || messages.iter().any(|msg| msg.len() > 2 * 1024 * 1024)
                || messages.iter().map(String::len).sum::<usize>() > 4 * 1024 * 1024
        }) {
            return Err("Copied WebSocket drafts exceed the workspace size limits".into());
        }
        Ok((copy, drafts))
    }

    pub fn group(
        &mut self,
        action: &str,
        name: &str,
        folder_path: Option<&str>,
    ) -> Result<usize, String> {
        let current = &self.requests[self.selected];
        let folder = action.ends_with("folder");
        let old = if folder {
            self.group_folder(folder_path)?
        } else {
            current.collection.clone()
        };
        let collection = current.collection.clone();
        let target = name.trim();
        let moving = action == "Move folder";
        if old.is_empty() && folder {
            return Err("Assign a folder first".into());
        }
        let deleting = action.starts_with("Delete");
        if !deleting
            && (target.is_empty()
                || (!moving && target.contains('/'))
                || target
                    .split('/')
                    .any(|part| part.trim().is_empty() || matches!(part, "." | ".."))
                || target.chars().any(char::is_control))
        {
            return Err("Enter a name without / or control characters".into());
        }
        let new = if !moving && folder && old.contains('/') {
            format!("{}/{}", old.rsplit_once('/').unwrap().0, target)
        } else {
            target.to_string()
        };
        if moving && within(&new, &old) {
            return Err("Cannot move a folder into itself".into());
        }
        let matches = |r: &Request| {
            r.collection == collection && (!folder || within(&canonical_folder(&r.folder), &old))
        };
        if !deleting
            && self.requests.iter().any(|r| {
                if folder {
                    r.collection == collection && within(&canonical_folder(&r.folder), &new)
                } else {
                    r.collection == new
                }
            })
        {
            return Err("That name is already in use".into());
        }
        let before = if folder {
            format!("{collection}/{old}")
        } else {
            old.clone()
        };
        let after = if folder {
            format!("{collection}/{new}")
        } else {
            new.clone()
        };
        if folder && !deleting {
            let depth = new.split('/').count();
            let too_deep = |suffix: &str| {
                depth + suffix.split('/').filter(|part| !part.is_empty()).count()
                    > FOLDER_DEPTH_LIMIT
            };
            if depth > FOLDER_DEPTH_LIMIT
                || self.requests.iter().filter(|r| matches(r)).any(|r| {
                    let path = canonical_folder(&r.folder);
                    too_deep(&path[old.len()..])
                })
                || self
                    .preferences
                    .scopes
                    .keys()
                    .chain(self.preferences.group_order.keys())
                    .chain(self.preferences.collapsed.iter())
                    .filter(|path| within(path, &before))
                    .any(|path| too_deep(&path[before.len()..]))
            {
                return Err(format!(
                    "Folder paths support up to {FOLDER_DEPTH_LIMIT} levels"
                ));
            }
        }
        if !deleting
            && (if folder {
                self.preferences
                    .scopes
                    .keys()
                    .any(|key| within(key, &after))
            } else {
                self.reserved_collection(&new)
            })
        {
            return Err("That name is reserved by existing workspace settings".into());
        }
        let copying = action.starts_with("Copy");
        let relocate = |dest: &mut Request| {
            if folder {
                let path = canonical_folder(&dest.folder);
                dest.folder = format!("{new}{}", &path[old.len()..])
            } else {
                dest.collection.clone_from(&new)
            }
        };
        let mut copied_scopes = BTreeMap::new();
        let mut copied_environments = BTreeMap::new();
        if deleting {
            let ids: std::collections::HashSet<_> = self
                .requests
                .iter()
                .filter(|r| matches(r))
                .map(|r| r.id.clone())
                .collect();
            self.detach_history(|id| ids.contains(id));
            self.requests.retain(|r| !ids.contains(&r.id));
            self.tokens.retain(|id, _| !ids.contains(id));
            self.preferences
                .socket_messages
                .retain(|id, _| !ids.contains(id));
            self.preferences
                .socket_message_names
                .retain(|id, _| !ids.contains(id));
            self.preferences.tabs.retain(|id| !ids.contains(id));
            if self.requests.is_empty() {
                self.requests.push(Request::new())
            }
        } else if copying {
            let ids: HashMap<_, _> = self
                .requests
                .iter()
                .filter(|r| matches(r))
                .map(|r| (r.id.as_str(), uuid::Uuid::new_v4().to_string()))
                .collect();
            let resolve = |owner: &str| ids.get(owner).map(String::as_str);
            let mut copies = Vec::with_capacity(ids.len());
            let mut messages = BTreeMap::new();
            let mut labels = BTreeMap::new();
            let mut copied_selection = 0;
            for (index, r) in self.requests.iter().enumerate().filter(|(_, r)| matches(r)) {
                let (mut dest, drafts) = self.copy_request(r, &ids[r.id.as_str()], resolve)?;
                if let Some(drafts) = drafts {
                    if let Some(names) = self.preferences.socket_message_names.get(&r.id) {
                        labels.insert(dest.id.clone(), names.clone());
                    }
                    messages.insert(dest.id.clone(), drafts);
                }
                relocate(&mut dest);
                if index == self.selected {
                    copied_selection = copies.len();
                }
                copies.push(dest);
            }
            for (source, target) in [
                (&self.preferences.scopes, &mut copied_scopes),
                (&self.preferences.environments, &mut copied_environments),
            ]
            .into_iter()
            .take(if folder { 1 } else { 2 })
            {
                for (key, value) in source.iter().filter(|(key, _)| within(key, &before)) {
                    target.insert(
                        key.clone(),
                        crate::templates::copy_response_owners(value, resolve)?,
                    );
                }
            }
            self.selected = self.requests.len() + copied_selection;
            self.requests.extend(copies);
            self.preferences.socket_messages.extend(messages);
            self.preferences.socket_message_names.extend(labels);
        } else {
            let mut locations = HashMap::new();
            for r in self.requests.iter_mut().filter(|r| matches(r)) {
                relocate(r);
                locations.insert(r.id.as_str(), (&r.collection, &r.folder));
            }
            for entry in &mut self.history {
                if !entry.detached
                    && entry.request.collection == collection
                    && let Some((collection, folder)) = locations.get(entry.request.id.as_str())
                {
                    entry.request.collection.clone_from(collection);
                    entry.request.folder.clone_from(folder);
                }
            }
        }
        let p = &mut self.preferences;
        for (map, is_scope, copied) in [
            (&mut p.scopes, true, Some(&copied_scopes)),
            (&mut p.environments, false, Some(&copied_environments)),
            (&mut p.selected_env, false, None),
        ] {
            if folder && !is_scope {
                continue;
            }
            let keys: Vec<_> = map.keys().filter(|k| within(k, &before)).cloned().collect();
            for key in keys {
                if !deleting {
                    map.insert(
                        format!("{after}{}", &key[before.len()..]),
                        copied
                            .and_then(|values| values.get(&key))
                            .unwrap_or(&map[&key])
                            .clone(),
                    );
                }
                if !copying {
                    map.remove(&key);
                }
            }
        }
        let (parent, leaf) = before.rsplit_once('/').unwrap_or(("", &before));
        if let Some(names) = p.group_order.get_mut(parent) {
            if deleting || moving {
                names.retain(|n| n != leaf)
            } else if !copying && let Some(item) = names.iter_mut().find(|n| *n == leaf) {
                *item = target.into()
            }
        }
        let paths = p
            .group_order
            .keys()
            .filter(|k| within(k, &before))
            .cloned()
            .collect::<Vec<_>>();
        for path in paths {
            if !deleting {
                p.group_order.insert(
                    format!("{after}{}", &path[before.len()..]),
                    p.group_order[&path].clone(),
                );
            }
            if !copying {
                p.group_order.remove(&path);
            }
        }
        if !copying {
            p.collapsed.retain_mut(|path| {
                if !within(path, &before) {
                    return true;
                }
                if deleting {
                    return false;
                }
                path.replace_range(..before.len(), &after);
                true
            });
        }
        Ok(self.selected.min(self.requests.len() - 1))
    }
}
