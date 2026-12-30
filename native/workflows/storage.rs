use std::{fs, os::windows::fs::OpenOptionsExt};

use crate::{
    collection::{Collection, Data},
    cookies,
    model::{Request, Response, Workspace},
};

const PHASE: &str = "INSOMNIUM_STORAGE_WORKFLOW";
const RECOVERY: &str = "INSOMNIUM_STORAGE_RECOVERY";
const CORRUPT_PRIMARY: &[u8] = b"{ incomplete primary";
const CONFLICTING_JOURNAL: &[u8] = b"{ conflicting journal";
const COOKIE_URL: &str = "https://storage-fixture.invalid/";
const PRIVATE_ENVIRONMENT: &str = "fixture_secret=storage-private-environment-marker";
const HISTORY_BODY: &str = "storage-protected-history-marker";
const PREVIOUS_AUTH: &str = "Bearer storage-fixture-previous";
const CURRENT_AUTH: &str = "Bearer storage-fixture-current";

fn assert_reopened_storage(workspace: &Workspace) {
    assert_eq!(workspace.private_environment, PRIVATE_ENVIRONMENT);
    assert_eq!(workspace.history.len(), 2);
    assert_eq!(workspace.history[0].recorded_at_ms, Some(1000));
    assert_eq!(workspace.history[0].environment.as_deref(), Some("Fixture"));
    assert_eq!(
        workspace.history[0].response.headers,
        "X-Fixture: survives\n"
    );
    assert_eq!(workspace.history[1].response.body, HISTORY_BODY);
    assert!(
        workspace
            .history
            .iter()
            .all(|item| item.request.id == workspace.requests[0].id && !item.detached)
    );
}

fn read_environment(profile: &[u8]) -> String {
    let yaml: serde_yaml_ng::Value = serde_yaml_ng::from_slice(profile).unwrap();
    yaml["environment"].as_str().unwrap().into()
}

fn record_history(workspace: &mut Workspace, body: &str) {
    assert!(workspace.record(
        workspace.requests[0].clone(),
        Response {
            status: "200 OK".into(),
            body: body.into(),
            ..Response::default()
        },
        Some("Fixture".into()),
    ));
}

fn assert_private_rotation() {
    let primary = Workspace::load().unwrap();
    assert_eq!(primary.requests[0].auth, CURRENT_AUTH);
    assert_eq!(primary.history.len(), 4);
    assert_eq!(primary.history[0].response.body, "Current protected row");
    assert!(
        primary
            .history
            .iter()
            .all(|entry| entry.request.auth.is_empty())
    );
    let backup = Workspace::restore_backup().unwrap();
    assert_eq!(backup.requests[0].auth, PREVIOUS_AUTH);
    assert_eq!(backup.history.len(), 3);
    assert_eq!(backup.history[0].response.body, "Previous protected row");
    assert!(
        backup
            .history
            .iter()
            .all(|entry| entry.request.auth.is_empty())
    );
}

fn verify_private_rotation() {
    let check = std::panic::catch_unwind(|| {
        let mut workspace = Workspace::load().unwrap();
        workspace.requests[0].auth = PREVIOUS_AUTH.into();
        record_history(&mut workspace, "Previous protected row");
        workspace.save().unwrap();
        workspace.requests[0].auth = CURRENT_AUTH.into();
        record_history(&mut workspace, "Current protected row");
        workspace.save().unwrap();
        assert_private_rotation();

        record_history(&mut workspace, "Uninstalled protected row");
        crate::model::NEXT_STAGE_QUOTA.set(Some(32));
        let error = workspace.save().unwrap_err();
        assert!(error.starts_with("Could not write workspace:"), "{error}");
        assert_private_rotation();
    });
    let cleanup = (|| -> Result<(), String> {
        let mut workspace = Workspace::load()?;
        workspace.requests[0].auth.clear();
        workspace.save()?;
        workspace.save()
    })();
    if let Err(panic) = check {
        if let Err(error) = cleanup {
            eprintln!("Could not clear fixture Auth after test failure: {error}");
        }
        std::panic::resume_unwind(panic);
    }
    cleanup.unwrap();
    assert!(Workspace::load().unwrap().requests[0].auth.is_empty());
    assert!(
        Workspace::restore_backup().unwrap().requests[0]
            .auth
            .is_empty()
    );
}

#[test]
fn portable_save_conflict_and_backup_repair() {
    if let Ok(phase) = std::env::var(PHASE) {
        let profile = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .join("profile");
        match (phase.as_str(), std::env::var(RECOVERY).as_deref()) {
            ("save", Ok("")) => {
                let mut workspace = Workspace::load().unwrap();
                assert!(workspace.requests.is_empty());
                assert!(workspace.preferences.tabs.is_empty());
                assert!(workspace.editor_request().id.is_empty());
                assert!(workspace.editor_request().name.is_empty());
                assert_eq!(workspace.editor_request().method, "GET");
                workspace
                    .preferences
                    .environments
                    .insert("Default/Development".into(), "origin=local".into());
                workspace
                    .preferences
                    .scopes
                    .insert("Default/".into(), "region=test".into());
                workspace.save().unwrap();
                let mut workspace = Workspace::load().unwrap();
                assert!(workspace.requests.is_empty());
                assert!(workspace.preferences.tabs.is_empty());
                assert_eq!(
                    workspace.preferences.environments["Default/Development"],
                    "origin=local"
                );
                assert_eq!(workspace.preferences.scopes["Default/"], "region=test");
                workspace.requests.push(Request::new());
                workspace.requests[0].name = "Storage request".into();
                workspace.requests[0].url = COOKIE_URL.into();
                workspace.environment = "phase=before".into();
                workspace.private_environment = PRIVATE_ENVIRONMENT.into();
                let key = workspace.requests[0].collection.clone();
                workspace.set_collection_auth(
                    &key,
                    crate::model::SessionToken {
                        environment_key: key.clone(),
                        origin: "https://storage-fixture.invalid".into(),
                        value: "Bearer profile-access-marker".into(),
                        oauth_prefix: Some(String::new()),
                        expires: Some(
                            std::time::Instant::now() + std::time::Duration::from_secs(3600),
                        ),
                        refresh: Some(crate::model::RefreshToken {
                            url: "https://provider.test/token".into(),
                            client: "client".into(),
                            value: "profile-refresh-marker".into(),
                        }),
                    },
                    &Default::default(),
                );
                assert!(workspace.record(
                    workspace.requests[0].clone(),
                    Response {
                        status: "200 OK".into(),
                        body: HISTORY_BODY.into(),
                        ..Response::default()
                    },
                    Some("Fixture".into()),
                ));
                workspace.save().unwrap();
                let mut stale = Workspace::load().unwrap();
                workspace.environment = "phase=after".into();
                assert!(workspace.record_at(
                    workspace.requests[0].clone(),
                    Response {
                        status: "204 No Content".into(),
                        headers:
                            "Set-Cookie: fixture-private-history=one\nX-Fixture: survives\n".into(),
                        ..Response::default()
                    },
                    Some("Fixture".into()),
                    Some(1000),
                    false,
                ));
                let collection = workspace.requests[0].collection.clone();
                cookies::edit(&collection, COOKIE_URL, "stored=one; Max-Age=86400; Path=/")
                    .unwrap();
                workspace
                    .preferences
                    .saved_cookies
                    .insert(collection.clone(), String::new());
                cookies::snapshot(&mut workspace.preferences.saved_cookies).unwrap();
                workspace.save().unwrap();
                stale.environment = "phase=stale".into();
                assert!(stale.save().is_err());
                let primary = profile.join("profile.yaml");
                let backup = profile.join("profile.backup.yaml");
                let primary_before = fs::read(&primary).unwrap();
                let backup_before = fs::read(&backup).unwrap();
                for bytes in [&primary_before, &backup_before] {
                    let text = String::from_utf8_lossy(bytes);
                    assert!(
                        !text.contains("profile-access-marker")
                            && !text.contains("profile-refresh-marker")
                    );
                }
                let files_before = fs::read_dir(&profile).unwrap().count();
                workspace.environment = "phase=incomplete".into();
                cookies::edit(
                    &collection,
                    COOKIE_URL,
                    "pending=two; Max-Age=86400; Path=/",
                )
                .unwrap();
                cookies::snapshot(&mut workspace.preferences.saved_cookies).unwrap();
                crate::model::NEXT_STAGE_QUOTA.set(Some(32));
                let error = workspace.save().unwrap_err();
                assert!(
                    error.starts_with("Could not write workspace:")
                        && error.contains("os error 112"),
                    "{error}"
                );
                assert_eq!(fs::read_dir(&profile).unwrap().count(), files_before);
                assert_eq!(fs::read(&primary).unwrap(), primary_before);
                assert_eq!(fs::read(&backup).unwrap(), backup_before);
                assert!(!profile.join("profile.pending").exists());
                let reopened = Workspace::load().unwrap();
                assert_eq!(reopened.environment, "phase=after");
                assert_reopened_storage(&reopened);
                let restored = &reopened.collection_auth[&key].token;
                assert!(
                    restored
                        .expires
                        .is_some_and(|end| end > std::time::Instant::now())
                );
                assert_eq!(
                    reopened.render(&reopened.requests[0]).unwrap().auth,
                    "Bearer profile-access-marker"
                );
                assert_eq!(
                    reopened
                        .refresh_for(
                            Some(&key),
                            "",
                            "https://storage-fixture.invalid",
                            "https://provider.test/token",
                            "client"
                        )
                        .unwrap(),
                    "profile-refresh-marker"
                );
                let current = cookies::inspect(&collection, COOKIE_URL).unwrap();
                assert!(current.contains("stored=one") && current.contains("pending=two"));
                cookies::restore(&reopened.preferences.saved_cookies).unwrap();
                assert_eq!(
                    cookies::inspect(&collection, COOKIE_URL).unwrap(),
                    "stored=one"
                );
                cookies::restore(&workspace.preferences.saved_cookies).unwrap();
                let primary_lock = fs::OpenOptions::new()
                    .read(true)
                    .share_mode(1 | 2)
                    .open(&primary)
                    .unwrap();
                workspace.environment = "phase=uninstalled".into();
                assert!(workspace.save().is_err());
                drop(primary_lock);
                assert!(profile.join("profile.pending").exists());
                assert_eq!(Workspace::load().unwrap().environment, "phase=after");
                assert_eq!(fs::read(&primary).unwrap(), primary_before);
                assert_eq!(fs::read(&backup).unwrap(), backup_before);
                assert!(!profile.join("profile.pending").exists());
                // Refuse replacement of the backup while allowing its validation reads.
                let backup_lock = fs::OpenOptions::new()
                    .read(true)
                    .share_mode(1 | 2)
                    .open(backup)
                    .unwrap();
                workspace.environment = "phase=interrupted".into();
                let error = workspace.save().unwrap_err();
                assert!(
                    error.starts_with("Primary workspace saved. Backup pending."),
                    "{error}"
                );
                drop(backup_lock);
            }
            ("recover", Ok("refuse")) => {
                let error = Workspace::load()
                    .err()
                    .expect("Replacement must be rejected");
                assert!(
                    error.contains("Profile changed during interrupted save"),
                    "{error}"
                );
            }
            ("recover", Ok("cleanup-blocked")) => {
                let pending_lock = fs::OpenOptions::new()
                    .read(true)
                    .share_mode(1 | 2)
                    .open(profile.join("profile.pending"))
                    .unwrap();
                let error = Workspace::load().err().expect(
                    "Journal removal must fail while its file is open without delete sharing",
                );
                assert!(
                    error.starts_with("Could not complete profile journal:"),
                    "{error}"
                );
                drop(pending_lock);
            }
            ("recover", Ok("rotate")) => {
                let reopened = Workspace::load().unwrap();
                assert_eq!(reopened.environment, "phase=interrupted");
                assert_reopened_storage(&reopened);
                cookies::restore(&reopened.preferences.saved_cookies).unwrap();
                let header =
                    cookies::inspect(&reopened.requests[0].collection, COOKIE_URL).unwrap();
                assert!(header.contains("stored=one") && header.contains("pending=two"));
            }
            ("recover", Ok("repair")) => {
                assert!(Workspace::load().is_err());
                let mut reviewed = Workspace::restore_backup().unwrap();
                assert_eq!(reviewed.environment, "phase=after");
                assert_reopened_storage(&reviewed);
                assert!(reviewed.save().is_err());
                let backup = profile.join("profile.backup.yaml");
                let original = profile.join("reviewed.backup");
                let backup_bytes = fs::read(&backup).unwrap();
                fs::rename(&backup, &original).unwrap();
                fs::write(&backup, &backup_bytes).unwrap();
                assert!(
                    reviewed
                        .repair_primary()
                        .unwrap_err()
                        .contains("Backup changed")
                );
                assert_eq!(
                    fs::read(profile.join("profile.yaml")).unwrap(),
                    CORRUPT_PRIMARY
                );
                assert_eq!(
                    fs::read(profile.join("profile.pending")).unwrap(),
                    CONFLICTING_JOURNAL
                );
                assert_eq!(fs::read(&original).unwrap(), backup_bytes);
                assert_eq!(fs::read(&backup).unwrap(), backup_bytes);
                fs::remove_file(&backup).unwrap();
                fs::rename(&original, backup).unwrap();
                reviewed.repair_primary().unwrap();
                let reopened = Workspace::load().unwrap();
                assert_eq!(reopened.environment, "phase=after");
                assert_reopened_storage(&reopened);
                cookies::restore(&reopened.preferences.saved_cookies).unwrap();
                assert_eq!(
                    cookies::inspect(&reopened.requests[0].collection, COOKIE_URL).unwrap(),
                    "stored=one"
                );
            }
            ("recover", Ok("private-rotation")) => verify_private_rotation(),
            ("recover", Ok("paged")) => {
                let mut workspace = Workspace::load().unwrap();
                workspace.history.clear();
                for i in 0..57 {
                    record_history(&mut workspace, &format!("row {i}"));
                }
                workspace.save().unwrap();
                assert!(
                    workspace.history[25..]
                        .iter()
                        .all(|entry| entry.deferred.is_some() && entry.response.body.is_empty())
                );
                assert_eq!(
                    workspace
                        .history_entry(&workspace.history[56])
                        .unwrap()
                        .response
                        .body,
                    "row 0"
                );
                let mut reopened = Workspace::load().unwrap();
                assert_eq!(reopened.history.len(), 57);
                assert_eq!(reopened.history[24].response.body, "row 32");
                assert!(
                    reopened.history[25..]
                        .iter()
                        .all(|h| h.deferred.is_some() && h.response.body.is_empty())
                );
                assert_eq!(
                    reopened
                        .history_entry(&reopened.history[52])
                        .unwrap()
                        .response
                        .body,
                    "row 4"
                );
                record_history(&mut reopened, "latest");
                reopened.history.remove(7);
                reopened.save().unwrap();
                reopened.save().unwrap();
                assert_eq!(
                    reopened
                        .history_entry(&reopened.history[52])
                        .unwrap()
                        .response
                        .body,
                    "row 4"
                );
                let checked = Workspace::load().unwrap();
                assert_eq!(
                    checked
                        .history_entry(&checked.history[56])
                        .unwrap()
                        .response
                        .body,
                    "row 0"
                );
                assert_eq!(checked.history[0].response.body, "latest");
            }
            ("recover", Ok("empty")) => {
                let mut workspace = Workspace::load().unwrap();
                assert_eq!(workspace.requests.len(), 1);
                workspace
                    .group("Delete collection", "", "Default/")
                    .unwrap();
                workspace.retire_collection("Default");
                assert!(workspace.requests.is_empty());
                workspace.save().unwrap();
                let reopened = Workspace::load().unwrap();
                assert!(reopened.requests.is_empty());
                assert!(reopened.preferences.tabs.is_empty());
                assert!(!reopened.library.items.contains_key("Default"));
                assert!(
                    !reopened
                        .preferences
                        .environments
                        .contains_key("Default/Development")
                );
                assert!(!reopened.preferences.scopes.contains_key("Default/"));

                let root = profile.join("named");
                let binding = crate::workspace_git::Binding::create(&root, "Empty").unwrap();
                let mut named = Workspace::open_workspace(&root).unwrap();
                assert!(named.requests.is_empty());
                assert!(named.preferences.tabs.is_empty());
                assert_eq!(named.library.items.len(), 1);
                named.reload_workspace(binding, &[]).unwrap();
                assert!(named.requests.is_empty());
                assert_eq!(named.library.items.len(), 1);
            }
            _ => panic!("Unexpected portable workflow phase {phase}"),
        }
        return;
    }

    let fixture = tempfile::tempdir().unwrap();
    let executable = fixture.path().join("insomnium-storage-workflow.exe");
    fs::copy(std::env::current_exe().unwrap(), &executable).unwrap();
    let (module, name) = module_path!().split_once("::").unwrap();
    assert!(!module.is_empty());
    let test = format!("{name}::portable_save_conflict_and_backup_repair");
    let run = |phase: &str, recovery: &str| {
        let output = crate::background::command(&executable)
            .args(["--exact", &test, "--nocapture"])
            .env(PHASE, phase)
            .env(RECOVERY, recovery)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{phase}/{recovery}: {stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    run("save", "");
    let profile = fixture.path().join("profile");
    let primary = profile.join("profile.yaml");
    let backup = profile.join("profile.backup.yaml");
    let pending = profile.join("profile.pending");
    let before = fs::read(&backup).unwrap();
    let installed = fs::read(&primary).unwrap();
    let journal = fs::read(&pending).unwrap();
    let local: serde_yaml_ng::Value = serde_yaml_ng::from_slice(&installed).unwrap();
    assert!(local.get("requests").is_none());
    assert!(
        local["private"]
            .as_str()
            .is_some_and(|value| !value.is_empty())
    );
    assert!(local["history"].as_str().is_some());
    let collection = local["collections"][0].as_str().unwrap();
    let collection = std::path::Path::new(collection);
    let (_, data) = Collection::open(collection).unwrap();
    assert_eq!(data.requests[0].name, "Storage request");
    assert_eq!(data.requests[0].url, COOKIE_URL);
    assert!(!String::from_utf8_lossy(&installed).contains(PRIVATE_ENVIRONMENT));
    assert!(!String::from_utf8_lossy(&installed).contains(HISTORY_BODY));
    let sqlite = fs::read(profile.join("history.sqlite")).unwrap();
    assert!(sqlite.starts_with(b"SQLite format 3\0"));
    assert!(
        !sqlite
            .windows(HISTORY_BODY.len())
            .any(|window| window == HISTORY_BODY.as_bytes())
    );
    assert!(journal.starts_with(b"INSOMNIUM-PROFILE-2\n"));
    assert_eq!(read_environment(&installed), "phase=interrupted");
    let original = profile.join("original.backup");
    fs::rename(&backup, &original).unwrap();
    fs::write(&backup, &before).unwrap();
    run("recover", "refuse");
    assert_eq!(fs::read(&primary).unwrap(), installed);
    assert_eq!(fs::read(&backup).unwrap(), before);
    assert_eq!(fs::read(&original).unwrap(), before);
    assert_eq!(fs::read(&pending).unwrap(), journal);
    fs::remove_file(&backup).unwrap();
    fs::rename(&original, &backup).unwrap();
    run("recover", "cleanup-blocked");
    assert_eq!(fs::read(&primary).unwrap(), installed);
    assert_eq!(fs::read(&pending).unwrap(), journal);
    let already_rotated = fs::read(&backup).unwrap();
    assert_ne!(already_rotated, before);
    assert!(journal.ends_with(&already_rotated));
    run("recover", "rotate");
    assert_eq!(fs::read(&primary).unwrap(), installed);
    assert!(!pending.exists());
    let rotated = fs::read(&backup).unwrap();
    assert_eq!(rotated, already_rotated);
    assert_eq!(read_environment(&rotated), "phase=after");
    fs::write(&primary, CORRUPT_PRIMARY).unwrap();
    fs::write(&pending, CONFLICTING_JOURNAL).unwrap();
    run("recover", "repair");
    assert_eq!(fs::read(backup).unwrap(), rotated);
    assert!(!pending.exists());
    for (extension, expected) in [("yaml", CORRUPT_PRIMARY), ("pending", CONFLICTING_JOURNAL)] {
        let mut copies = fs::read_dir(&profile)
            .unwrap()
            .map(Result::unwrap)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("profile.quarantine-")
                    && entry
                        .path()
                        .extension()
                        .is_some_and(|value| value == extension)
            });
        assert_eq!(fs::read(copies.next().unwrap().path()).unwrap(), expected);
        assert!(copies.next().is_none());
    }
    run("recover", "private-rotation");
    run("recover", "paged");
    run("recover", "empty");
}

#[test]
fn collection_yaml_refuses_untrusted_credentials_without_replacing_files() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let mut collection = Collection::create(root, "Fixture").unwrap();
    let request = Request {
        collection: "Fixture".into(),
        name: "Stored request".into(),
        url: COOKIE_URL.into(),
        ..Request::new()
    };
    let mut data = Data {
        requests: vec![request],
        ..Data::default()
    };
    collection.save("Fixture", &data).unwrap();
    let relative = collection.request_path(&data.requests[0].id).unwrap();
    let target = root.join(relative);
    let relative = relative.to_string_lossy().replace('\\', "/");
    let manifest = fs::read(root.join("collection.yaml")).unwrap();
    let initial = fs::read(&target).unwrap();
    let private = [
        "auth: Bearer fixture-unknown-private-field\n".into(),
        "headers: 'Authorization: Bearer fixture-only-token'\n".into(),
        format!(
            "body:\n  type: binary\n  content: {}\n",
            STANDARD.encode(br#"{"profile":{"client_secret":"fixture-binary-secret"}}"#)
        ),
    ];
    for field in private {
        let mut input = initial.clone();
        input.extend_from_slice(field.as_bytes());
        assert!(
            crate::collection::validate_yaml(&relative, &input).is_err(),
            "{field}"
        );
        fs::write(&target, &input).unwrap();
        assert!(Collection::open(root).is_err());
        assert_eq!(fs::read(&target).unwrap(), input);
    }
    fs::write(&target, &initial).unwrap();
    let (mut collection, _) = Collection::open(root).unwrap();
    data.requests[0].headers = "Authorization: Bearer fixture-only-token".into();
    assert!(collection.save("Fixture", &data).is_err());
    assert_eq!(fs::read(&target).unwrap(), initial);
    assert_eq!(fs::read(root.join("collection.yaml")).unwrap(), manifest);
}
