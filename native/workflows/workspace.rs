use crate::model::{Request, Response, Workspace};

#[test]
fn saved_window_returns_to_a_fractional_dpi_display_left_of_primary() {
    use gpui::{Bounds, point, px, size};
    let primary = Bounds::new(point(px(0.), px(0.)), size(px(1920.), px(1080.)));
    for dpi in [96, 120, 144, 168, 192] {
        let width = 2560. * 96. / dpi as f32;
        let left = Bounds::new(
            point(px(-width), px(0.)),
            size(px(width), px(1440. * 96. / dpi as f32)),
        );
        let saved = [(-width).round() as i32, 40, 900, 620];
        assert!(crate::saved_bounds(saved, primary).is_none());
        let restored =
            crate::saved_bounds(saved, left).unwrap_or_else(|| panic!("lost display at {dpi} DPI"));
        let rect = crate::display_placement::physical_rect(restored, dpi).unwrap();
        assert!((-2560..=-2559).contains(&rect.left));
        assert!(rect.right <= 0 && rect.bottom <= 1440);
        assert!(crate::saved_bounds([saved[0] - 10, 40, 900, 620], left).is_none());
    }
}

#[test]
fn copy_move_and_delete_keep_folder_ownership_consistent() {
    let first = Request {
        collection: "Examples".into(),
        folder: "Parent".into(),
        name: "Source".into(),
        ..Request::new()
    };
    let source_id = first.id.clone();
    let second = Request {
        collection: "Examples".into(),
        folder: "Parent//Child".into(),
        kind: "WebSocket".into(),
        name: "Dependent".into(),
        body: format!("{{{{ response.raw('{source_id}') }}}}"),
        ..Request::new()
    };
    let mut workspace = Workspace::default();
    workspace.requests = vec![first, second];
    workspace.selected = 1;
    let dependent_id = workspace.requests[1].id.clone();
    workspace.requests[1].switch_protocol("HTTP", &mut workspace.preferences.body_drafts);
    workspace.requests[1].body = format!("{{{{ response.raw('{source_id}') }}}}");
    workspace.requests[1].switch_protocol("WebSocket", &mut workspace.preferences.body_drafts);
    let (mut duplicate, _) = workspace.duplicate_request(1).unwrap();
    duplicate.switch_protocol("HTTP", &mut workspace.preferences.body_drafts);
    assert!(duplicate.body.contains(&source_id));
    workspace.preferences.body_drafts.remove(&duplicate.id);
    workspace.preferences.tabs.push(dependent_id.clone());
    workspace
        .preferences
        .scopes
        .insert("Examples/Parent/Child".into(), "NAME=child".into());
    workspace.preferences.socket_messages.insert(
        dependent_id.clone(),
        vec![workspace.requests[1].body.clone()],
    );
    assert!(workspace.record_now(
        workspace.requests[0].clone(),
        Response {
            status: "200 OK".into(),
            body: "source response".into(),
            ..Response::default()
        },
        None,
        false
    ));

    let copy = workspace
        .group("Copy folder", "Copy", "Examples/Parent")
        .unwrap();
    let copied_source = workspace
        .requests
        .iter()
        .find(|r| r.folder == "Copy")
        .unwrap()
        .id
        .clone();
    assert_ne!(copied_source, source_id);
    let copied = &workspace.requests[copy];
    assert_eq!(copied.folder, "Copy/Child");
    assert_ne!(copied.id, dependent_id);
    assert!(copied.body.contains(&copied_source));
    let mut restored = copied.clone();
    restored.switch_protocol("HTTP", &mut workspace.preferences.body_drafts);
    assert!(restored.body.contains(&copied_source));
    assert_eq!(
        workspace.preferences.socket_messages[&copied.id],
        [copied.body.clone()]
    );
    assert_eq!(
        workspace.preferences.scopes["Examples/Copy/Child"],
        "NAME=child"
    );
    assert_eq!(workspace.history.len(), 1);

    workspace.selected = 1;
    workspace
        .group("Move folder", "Moved/Parent", "Examples/Parent")
        .unwrap();
    assert_eq!(workspace.requests[1].id, dependent_id);
    assert_eq!(workspace.requests[1].folder, "Moved/Parent/Child");
    assert_eq!(workspace.history[0].request.folder, "Moved/Parent");
    assert!(
        !workspace
            .preferences
            .scopes
            .contains_key("Examples/Parent/Child")
    );
    assert_eq!(
        workspace.preferences.scopes["Examples/Moved/Parent/Child"],
        "NAME=child"
    );

    workspace.selected = workspace
        .group("Delete folder", "", "Examples/Moved/Parent")
        .unwrap();
    assert_eq!(workspace.requests.len(), 2);
    assert!(workspace.history[0].detached);
    assert!(!workspace.preferences.tabs.contains(&dependent_id));
    assert!(
        !workspace
            .preferences
            .body_drafts
            .contains_key(&dependent_id)
    );
    assert!(
        !workspace
            .preferences
            .socket_messages
            .contains_key(&dependent_id)
    );
    assert_eq!(
        workspace.preferences.scopes["Examples/Copy/Child"],
        "NAME=child"
    );
}

#[test]
fn home_preserves_custom_http_methods_for_pinned_and_recent_requests() {
    let mut workspace = Workspace::default();
    for (method, expected, pinned) in [
        ("REPORT2", "REPORT2", true),
        ("X_CUSTOM", "X_CUSTOM", false),
        ("BAD METHOD", "", true),
    ] {
        let request = Request {
            method: method.into(),
            pinned,
            ..Request::new()
        };
        let used = std::collections::BTreeMap::from([(request.id.clone(), 1)]);
        workspace.requests = vec![request];
        let rows = crate::home_index::current_rows(&workspace, &used);
        assert_eq!(rows[0].method, expected);
    }
}

#[test]
fn pinned_requests_do_not_consume_home_recent_slots() {
    let mut workspace = Workspace::default();
    let mut used = std::collections::BTreeMap::new();
    workspace.requests = (1..=201u64)
        .map(|n| {
            let request = Request {
                id: uuid::Uuid::from_u128(n as u128).to_string(),
                pinned: n > 101,
                ..Request::new()
            };
            used.insert(request.id.clone(), n);
            request
        })
        .collect();
    let rows = crate::home_index::current_rows(&workspace, &used);
    assert_eq!(rows.iter().filter(|row| row.pinned).count(), 100);
    assert_eq!(
        rows.iter()
            .filter(|row| !row.pinned)
            .map(|row| row.used)
            .collect::<Vec<_>>(),
        (2..=101).rev().collect::<Vec<_>>()
    );
    workspace.requests[100].pinned = true;
    let rows = crate::home_index::current_rows(&workspace, &used);
    assert_eq!(
        rows.iter()
            .filter(|row| !row.pinned)
            .map(|row| row.used)
            .collect::<Vec<_>>(),
        (1..=100).rev().collect::<Vec<_>>()
    );
    workspace.requests[200].pinned = false;
    let rows = crate::home_index::current_rows(&workspace, &used);
    assert_eq!(
        rows.iter()
            .filter(|row| !row.pinned)
            .map(|row| row.used)
            .collect::<Vec<_>>(),
        std::iter::once(201)
            .chain((2..=100).rev())
            .collect::<Vec<_>>()
    );
}

#[test]
fn sibling_order_changes_sidebar_without_reordering_requests() {
    let mut workspace = Workspace::default();
    workspace.requests[0].folder = "Parent/B".into();
    workspace.requests.push(Request {
        folder: "Parent/A//Nested".into(),
        ..Request::new()
    });
    let original: Vec<_> = workspace.requests.iter().map(|r| r.id.clone()).collect();
    workspace.selected = 1;
    assert_eq!(
        workspace
            .sidebar()
            .iter()
            .map(|(i, _)| *i)
            .collect::<Vec<_>>(),
        [1, 0]
    );
    workspace.shift_group("Default/Parent/A", false).unwrap();
    assert_eq!(
        workspace
            .sidebar()
            .iter()
            .map(|(i, _)| *i)
            .collect::<Vec<_>>(),
        [0, 1]
    );
    assert_eq!(
        workspace
            .requests
            .iter()
            .map(|r| r.id.clone())
            .collect::<Vec<_>>(),
        original
    );
    assert!(
        workspace
            .new_folder_request("Default/", "Parent/A")
            .is_err()
    );
    assert_eq!(
        workspace
            .new_folder_request("Default/", "Parent/Fresh")
            .unwrap()
            .folder,
        "Parent/Fresh"
    );
}
