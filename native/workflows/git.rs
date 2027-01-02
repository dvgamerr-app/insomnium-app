use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

use crate::git_ops::{self, Action};

static REVIEW_FIXTURES: Mutex<()> = Mutex::new(());
const UNAUTHORIZED: &[u8] = b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"fixture-private-challenge\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

fn read_discovery(socket: &mut impl Read) -> Option<String> {
    let mut headers = String::new();
    let mut reader = BufReader::new(socket).take(8192);
    while !headers.ends_with("\r\n\r\n") {
        assert!(reader.read_line(&mut headers).unwrap() > 0);
    }
    assert!(
        headers.starts_with("GET /fixture/info/refs?service=git-upload-pack HTTP/1.1\r\n"),
        "{headers}"
    );
    let fields = || headers.lines().filter_map(|line| line.split_once(':'));
    assert!(!fields().any(|(name, _)| name.eq_ignore_ascii_case("proxy-authorization")));
    let mut authorization = fields()
        .filter(|(name, _)| name.eq_ignore_ascii_case("authorization"))
        .map(|(_, value)| value.trim());
    let value = authorization.next().map(str::to_owned);
    assert!(authorization.next().is_none());
    value
}

fn run(root: &Path, args: &[&str]) -> String {
    let output = crate::background::command("git")
        .current_dir(root)
        .env_clear()
        .envs(std::env::vars_os().filter(|(name, _)| {
            !name
                .to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("GIT_")
        }))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "NUL")
        .env("GIT_ALLOW_PROTOCOL", "file")
        .args(["-c", "core.hooksPath=NUL", "-c", "core.fsmonitor=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .trim_end_matches(['\r', '\n'])
        .to_owned()
}

fn manifest(name: &str) -> String {
    format!("id: 77777777-7777-4777-8777-777777777777\nname: {name}\n")
}

const WORKSPACE: &str = "collections:\n- Alpha\n- Beta\n";

fn write_workspace(root: &Path) {
    fs::write(root.join("workspace.yaml"), WORKSPACE).unwrap();
    fs::create_dir(root.join("Alpha")).unwrap();
    fs::create_dir(root.join("Beta")).unwrap();
    fs::write(root.join("Alpha/collection.yaml"), manifest("Alpha")).unwrap();
    fs::write(
        root.join("Beta/collection.yaml"),
        manifest("Beta").replace("77777777", "66666666"),
    )
    .unwrap();
}

fn request(name: &str) -> String {
    format!(
        "id: 88888888-8888-4888-8888-888888888888\nname: {name}\nmethod: GET\nurl: https://example.test/\n"
    )
}

#[test]
fn hosted_account_choice_survives_clone_in_each_repository() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    run(root, &["init", "--bare", "--template=", "origin"]);
    let url = "https://github.com/example/collection.git";
    let account = |user: &str| git_ops::HostedAccount {
        username: user.into(),
        github_cli: user == "second",
    };
    for user in ["first", "second"] {
        let options = account(user).clone_options(url).unwrap();
        let mut args = vec!["clone", "--template="];
        args.extend(options.iter().map(String::as_str));
        args.extend(["--", "origin", user]);
        run(root, &args);
    }
    assert_eq!(
        run(
            &root.join("second"),
            &[
                "config",
                "--local",
                "--get-urlmatch",
                "credential.helper",
                url
            ]
        ),
        "!gh auth git-credential"
    );
    for user in ["first", "second"] {
        assert_eq!(
            run(
                &root.join(user),
                &[
                    "config",
                    "--local",
                    "--get-urlmatch",
                    "credential.username",
                    url
                ]
            ),
            user
        );
    }
    assert!(
        account("first")
            .clone_options("https://example.test/team/repo")
            .is_err()
    );
    assert!(
        account("first\npassword=invalid")
            .clone_options(url)
            .is_err()
    );
}

#[test]
fn workspace_git_covers_selected_commits_conflicts_and_local_remotes() {
    let _review_guard = REVIEW_FIXTURES.lock().unwrap();
    let fixture = tempfile::Builder::new()
        .prefix("insomnium-git-workflow-")
        .tempdir()
        .unwrap();
    let root = fixture.path();
    let folder = root.to_str().unwrap();
    let cancel = AtomicBool::new(false);
    let apply = |action| git_ops::run(folder, "origin", action, &cancel).unwrap();
    let reviewed = |action, review: &git_ops::FileReview| {
        git_ops::run_reviewed(folder, "origin", action, review, &cancel)
    };
    let commit = |message: &str, paths: &[&str]| Action::Commit {
        message: message.into(),
        paths: paths.iter().map(|path| (*path).into()).collect(),
        amend: false,
        push: false,
    };
    write_workspace(root);
    let note = root.join("fixture-note.txt");
    fs::write(&note, "keep this unrelated file").unwrap();
    apply(Action::Init);
    assert_eq!(
        fs::read_to_string(root.join("workspace.yaml")).unwrap(),
        WORKSPACE
    );
    assert_eq!(
        fs::read_to_string(&note).unwrap(),
        "keep this unrelated file"
    );
    assert!(git_ops::run(folder, "", Action::Init, &cancel).is_err());
    let status = || git_ops::workspace_status(folder, &cancel).unwrap();
    let unborn = status();
    assert_eq!(unborn.tracking, None);
    assert!(unborn.recent.unwrap().is_empty());
    run(root, &["config", "--local", "core.autocrlf", "false"]);
    let main = run(root, &["symbolic-ref", "--short", "HEAD"]);
    let path = "Alpha/API requests/Get.YAML";
    let retired_path = "Alpha/API requests/retire.yaml";
    let beta_path = "Beta/request.yaml";
    let beta = root.join(beta_path);
    fs::create_dir(root.join("Alpha/API requests")).unwrap();
    let file = root.join(path);
    let retired = root.join(retired_path);
    let retired_yaml = |name| {
        request(name).replace(
            "88888888-8888-4888-8888-888888888888",
            "99999999-9999-4999-8999-999999999999",
        )
    };
    let beta_yaml = |name| retired_yaml(name).replace("99999999-", "77777777-");
    fs::write(&file, request("Base")).unwrap();
    fs::write(&retired, retired_yaml("Retirement base")).unwrap();
    run(root, &["add", "--", "fixture-note.txt"]);
    fs::create_dir(root.join("Unlisted")).unwrap();
    fs::write(root.join("Unlisted/request.yaml"), request("Unlisted")).unwrap();
    assert!(
        git_ops::run(
            folder,
            "",
            commit("Unlisted collection", &["Unlisted/request.yaml"]),
            &cancel,
        )
        .is_err()
    );
    let changes = git_ops::changes(folder, &cancel).unwrap();
    assert_eq!(changes.len(), 5);
    assert!(
        changes
            .iter()
            .any(|change| change.path == path && change.status == '?')
    );
    assert!(
        git_ops::run(
            folder,
            "",
            commit("Incomplete", &["workspace.yaml"]),
            &cancel
        )
        .is_err()
    );
    apply(commit(
        "Initial workspace",
        &[
            "workspace.yaml",
            "Alpha/collection.yaml",
            "Beta/collection.yaml",
        ],
    ));
    assert_eq!(
        run(root, &["ls-tree", "-r", "--name-only", "HEAD"]),
        "Alpha/collection.yaml\nBeta/collection.yaml\nworkspace.yaml"
    );
    assert_eq!(
        run(root, &["diff", "--cached", "--name-only"]),
        "fixture-note.txt"
    );
    fs::remove_file(root.join("Unlisted/request.yaml")).unwrap();
    assert_eq!(
        git_ops::diff(folder, path, &cancel).unwrap(),
        (String::new(), request("Base"))
    );
    assert_eq!(
        run(root, &["log", "-1", "--format=%an <%ae>"]),
        "Insomnium <local@insomnium.invalid>"
    );
    run(
        root,
        &["config", "--local", "user.name", "Synthetic Fixture"],
    );
    run(
        root,
        &["config", "--local", "user.email", "fixture@example.test"],
    );
    fs::write(&beta, beta_yaml("Beta base")).unwrap();
    apply(Action::Sync("Add base request".into()));
    assert_eq!(
        run(root, &["log", "-1", "--format=%an <%ae>"]),
        "Synthetic Fixture <fixture@example.test>"
    );
    assert_eq!(
        run(root, &["show", &format!("HEAD:{path}")]).trim(),
        request("Base").trim()
    );
    let parent = run(root, &["rev-parse", "HEAD^"]);
    apply(Action::Commit {
        message: "Amended base requests".into(),
        paths: Vec::new(),
        amend: true,
        push: false,
    });
    assert_eq!(run(root, &["rev-parse", "HEAD^"]), parent);
    assert_eq!(
        run(root, &["show", "-s", "--format=%s", "HEAD"]),
        "Amended base requests"
    );
    assert_eq!(
        fs::read_to_string(&note).unwrap(),
        "keep this unrelated file"
    );
    assert!(git_ops::run(folder, "", Action::Checkout(main.clone()), &cancel).is_err());
    run(root, &["rm", "--cached", "--", "fixture-note.txt"]);
    fs::remove_file(&note).unwrap();
    fs::write(root.join("README.md"), "fixture documentation\n").unwrap();
    run(root, &["add", "--", "README.md"]);
    run(root, &["commit", "-m", "Fixture documentation"]);

    fs::write(
        &file,
        request("Private") + "headers: 'Authorization: Bearer fixture-secret'\n",
    )
    .unwrap();
    assert!(git_ops::run(folder, "", commit("Refuse private data", &[]), &cancel).is_err());
    let (_, _, _, discard) = git_ops::reviewed_diff(folder, path, &cancel).unwrap();
    fs::write(&file, request("Edited after discard review")).unwrap();
    assert!(
        reviewed(Action::Discard(path.into()), &discard)
            .unwrap_err()
            .contains("Reopen its diff")
    );
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        request("Edited after discard review")
    );
    let (_, _, _, discard) = git_ops::reviewed_diff(folder, path, &cancel).unwrap();
    reviewed(Action::Discard(path.into()), &discard).unwrap();
    assert!(git_ops::run(folder, "", Action::Discard("../get.yaml".into()), &cancel).is_err());
    assert_eq!(fs::read_to_string(&file).unwrap(), request("Base"));

    let base = run(root, &["rev-parse", "HEAD"]);
    apply(Action::NewBranch("topic".into()));
    assert!(apply(Action::Branches).contains("refs/heads/topic"));
    let mine_yaml = request("Ours").replace(
        "https://example.test/",
        "https://example.test/v2/orders?filter=mine-fixture#mine-fragment",
    );
    let team_yaml = request("Theirs").replace(
        "https://example.test/",
        "https://example.test/v3/orders?filter=team-fixture#team-fragment",
    );
    fs::write(&file, &mine_yaml).unwrap();
    fs::write(&retired, retired_yaml("Retirement modified")).unwrap();
    fs::write(&beta, beta_yaml("Beta mine")).unwrap();
    apply(commit("Fixture ours", &[]));
    let ours = run(root, &["rev-parse", "HEAD"]);
    apply(Action::Checkout("topic".into()));
    fs::write(&file, &team_yaml).unwrap();
    fs::write(&beta, beta_yaml("Beta team")).unwrap();
    fs::remove_file(&retired).unwrap();
    apply(commit("Fixture theirs", &[]));
    let theirs = run(root, &["rev-parse", "HEAD"]);
    apply(Action::Checkout(main.clone()));
    assert!(apply(Action::Merge("refs/heads/topic".into())).contains("conflict"));
    assert!(git_ops::merge_in_progress(folder, &cancel).unwrap());
    let merge_status = status();
    assert!(merge_status.merging);
    let conflicts = merge_status.changes;
    assert_eq!(
        conflicts
            .iter()
            .filter(|change| change.status == '!')
            .count(),
        3
    );
    assert!(conflicts.iter().any(|change| change.path == beta_path));
    assert_eq!(
        git_ops::conflict_base(folder, path, &cancel).unwrap(),
        Some(request("Base"))
    );
    let (ours_yaml, theirs_yaml, base_yaml, review) =
        git_ops::reviewed_diff(folder, path, &cancel).unwrap();
    assert_eq!(
        (ours_yaml, theirs_yaml, base_yaml),
        (mine_yaml, team_yaml.clone(), Some(request("Base")))
    );
    let resolve = || Action::Resolve {
        path: path.into(),
        content: team_yaml.clone(),
    };
    fs::write(&file, request("Edited during merge")).unwrap();
    assert!(
        reviewed(resolve(), &review)
            .unwrap_err()
            .contains("Reopen its diff")
    );
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        request("Edited during merge")
    );
    let (_, _, _, review) = git_ops::reviewed_diff(folder, beta_path, &cancel).unwrap();
    reviewed(
        Action::Resolve {
            path: beta_path.into(),
            content: beta_yaml("Beta mine"),
        },
        &review,
    )
    .unwrap();
    let batch = git_ops::review_conflicts(folder, &cancel).unwrap();
    let entries: Vec<_> = batch.entries().collect();
    assert_eq!(
        entries.iter().map(|(path, _)| *path).collect::<Vec<_>>(),
        [path, retired_path]
    );
    assert_eq!(entries[0].1.mine, "GET https://example.test/v2/orders");
    assert_eq!(entries[0].1.team, "GET https://example.test/v3/orders");
    assert_eq!(entries[1].1.team, "Delete this file");
    fs::write(&retired, retired_yaml("Changed after batch review")).unwrap();
    assert!(
        git_ops::run(
            folder,
            "origin",
            Action::ResolveBatch { batch, team: true },
            &cancel
        )
        .unwrap_err()
        .contains("Reopen its diff")
    );
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        request("Edited during merge")
    );
    assert_eq!(
        fs::read_to_string(&retired).unwrap(),
        retired_yaml("Changed after batch review")
    );
    let batch = git_ops::review_conflicts(folder, &cancel).unwrap();
    apply(Action::ResolveBatch { batch, team: true });
    assert_eq!(fs::read_to_string(&file).unwrap(), team_yaml);
    assert!(!retired.exists());
    assert!(run(root, &["ls-files", "--unmerged"]).is_empty());
    apply(Action::FinishMerge("Fixture merge".into()));
    assert_eq!(
        run(root, &["show", "-s", "--format=%P", "HEAD"]),
        format!("{ours} {theirs}")
    );
    assert!(!git_ops::merge_in_progress(folder, &cancel).unwrap());
    assert!(apply(Action::History(0)).contains("Fixture merge"));
    assert!(
        status()
            .recent
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .ends_with("Fixture merge")
    );
    assert!(run(root, &["status", "--porcelain"]).is_empty());
    let merged = run(root, &["rev-parse", "HEAD"]);

    let remote = tempfile::tempdir().unwrap();
    let bare = remote.path();
    run(bare, &["init", "--bare", "-b", &main, "--template="]);
    let alternate = tempfile::tempdir().unwrap();
    run(
        alternate.path(),
        &["init", "--bare", "-b", &main, "--template="],
    );
    let set_remote = |url: &str| git_ops::connect_remote(None, folder, url, None, None, &cancel);
    let alternate_url = alternate.path().to_str().unwrap();
    set_remote(alternate_url).unwrap();
    assert_eq!(run(root, &["remote", "get-url", "origin"]), alternate_url);
    assert!(set_remote("https://fixture-user:fixture-token@example.invalid/repository").is_err());
    assert_eq!(run(root, &["remote", "get-url", "origin"]), alternate_url);
    set_remote("https://github.com/example/workspace.git").unwrap();
    apply(Action::SetAccount("fixture-user".into()));
    assert_eq!(status().account.as_deref(), Some("fixture-user"));
    assert_eq!(
        status().repository.as_deref(),
        Some("HTTPS https://github.com/example/workspace.git")
    );
    let bare_url = bare.to_str().unwrap();
    assert!(
        git_ops::probe_remote(None, bare_url, None, &cancel)
            .unwrap()
            .is_empty()
    );
    set_remote(bare_url).unwrap();
    assert_eq!(
        run(root, &["remote", "get-url", "--push", "origin"]),
        bare_url
    );
    assert!(apply(Action::Remotes).contains("origin"));
    assert!(status().outgoing.iter().any(|change| change.path == path));
    apply(Action::Sync("Publish workspace".into()));
    assert_eq!(
        run(bare, &["rev-parse", &format!("refs/heads/{main}")]),
        merged
    );
    assert!(status().outgoing.is_empty());
    apply(Action::Push);
    run(bare, &["branch", "release", &base]);
    assert_eq!(
        git_ops::probe_remote(None, bare_url, None, &cancel).unwrap(),
        [main.as_str(), "release"]
    );
    apply(Action::Fetch);
    git_ops::connect_remote(None, folder, bare_url, None, Some("release"), &cancel).unwrap();
    assert_eq!(run(root, &["branch", "--show-current"]), main);
    assert_eq!(run(root, &["rev-parse", "HEAD"]), merged);
    let ahead: usize = run(root, &["rev-list", "--count", &format!("{base}..{merged}")])
        .parse()
        .unwrap();
    assert_eq!(status().tracking, Some((ahead, 0)));
    apply(Action::RemoteCheckout("release".into()));
    assert_eq!(
        run(root, &["rev-parse", "--abbrev-ref", "@{upstream}"]),
        "origin/release"
    );
    assert_eq!(status().tracking, Some((0, 0)));
    run(bare, &["update-ref", "refs/heads/release", &merged, &base]);
    assert_eq!(status().tracking, Some((0, 0)));
    apply(Action::Fetch);
    assert_eq!(status().tracking, Some((0, ahead)));
    assert!(status().incoming.iter().any(|change| change.path == path));
    assert_eq!(
        git_ops::revision_diff(folder, path, git_ops::RevisionSide::Incoming, &cancel).unwrap(),
        (request("Base"), team_yaml.clone())
    );
    let (_, paths) =
        git_ops::run_with_changed_paths(folder, "origin", Action::Pull, &cancel).unwrap();
    assert_eq!(
        paths,
        vec![file.clone(), retired.clone(), root.join(beta_path)]
    );
    assert_eq!(status().tracking, Some((0, 0)));
    assert_eq!(run(root, &["rev-parse", "HEAD"]), merged);
    assert_eq!(fs::read_to_string(&file).unwrap(), team_yaml);
    assert_eq!(
        fs::read_to_string(root.join(beta_path)).unwrap(),
        beta_yaml("Beta mine")
    );

    let destination = tempfile::tempdir().unwrap();
    let cloned = destination.path();
    let clone = || {
        git_ops::run(
            cloned.to_str().unwrap(),
            "",
            Action::Clone(bare.to_string_lossy().into()),
            &cancel,
        )
    };
    cancel.store(true, Ordering::Relaxed);
    assert_eq!(clone().unwrap_err(), "Git action canceled");
    cancel.store(false, Ordering::Relaxed);
    assert!(fs::read_dir(cloned).unwrap().next().is_none());
    let note = cloned.join("fixture-note.txt");
    fs::write(&note, "preserve this file").unwrap();
    assert!(clone().unwrap_err().contains("must be empty"));
    assert_eq!(fs::read_to_string(&note).unwrap(), "preserve this file");
    fs::remove_file(note).unwrap();
    clone().unwrap();
    assert_eq!(run(cloned, &["rev-parse", "HEAD"]), merged);
    assert_eq!(fs::read_to_string(cloned.join(path)).unwrap(), team_yaml);
    assert_eq!(
        fs::read_to_string(cloned.join(beta_path)).unwrap(),
        beta_yaml("Beta mine")
    );
    assert_eq!(
        fs::read_to_string(cloned.join("README.md")).unwrap(),
        "fixture documentation\n"
    );
    assert!(run(cloned, &["status", "--porcelain"]).is_empty());

    run(cloned, &["switch", "--track", "origin/release"]);
    run(cloned, &["config", "--local", "user.name", "Peer Fixture"]);
    run(
        cloned,
        &["config", "--local", "user.email", "peer@example.test"],
    );
    let peer = |action| git_ops::run(cloned.to_str().unwrap(), "origin", action, &cancel).unwrap();
    fs::write(cloned.join(path), request("Peer change")).unwrap();
    peer(Action::Sync("Peer change".into()));
    fs::write(root.join(beta_path), request("Local change")).unwrap();
    apply(Action::Sync("Local change".into()));
    let synced = run(root, &["rev-parse", "HEAD"]);
    assert_eq!(run(bare, &["rev-parse", "refs/heads/release"]), synced);
    assert_eq!(
        run(root, &["show", "-s", "--format=%P", "HEAD"])
            .split_whitespace()
            .count(),
        2
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), request("Peer change"));
    assert_eq!(
        fs::read_to_string(root.join(beta_path)).unwrap(),
        request("Local change")
    );
    apply(Action::Sync("Retry".into()));
    assert_eq!(run(root, &["rev-parse", "HEAD"]), synced);

    peer(Action::Sync("Pull merged workspace".into()));
    fs::write(cloned.join(path), request("Peer conflict")).unwrap();
    peer(Action::Sync("Peer conflict".into()));
    let peer_tip = run(cloned, &["rev-parse", "HEAD"]);
    fs::write(&file, request("Local conflict")).unwrap();
    assert!(apply(Action::Sync("Local conflict".into())).contains("conflicts"));
    assert!(status().merging);
    assert_eq!(run(bare, &["rev-parse", "refs/heads/release"]), peer_tip);
    let (_, _, _, review) = git_ops::reviewed_diff(folder, path, &cancel).unwrap();
    reviewed(
        Action::Resolve {
            path: path.into(),
            content: request("Resolved"),
        },
        &review,
    )
    .unwrap();
    apply(Action::FinishMerge("Resolve Sync conflict".into()));
    apply(Action::Sync("Publish resolution".into()));
    assert_eq!(
        run(bare, &["rev-parse", "refs/heads/release"]),
        run(root, &["rev-parse", "HEAD"])
    );
    assert!(status().outgoing.is_empty());

    let missing_remote = tempfile::tempdir().unwrap();
    run(
        root,
        &[
            "remote",
            "add",
            "missing",
            missing_remote.path().to_str().unwrap(),
        ],
    );
    let tip = run(root, &["rev-parse", "HEAD"]);
    for action in [Action::CheckUpdates, Action::Sync("Offline retry".into())] {
        let err = git_ops::run(folder, "missing", action, &cancel).unwrap_err();
        assert!(
            err.contains("fetch failed") && !err.contains("journal was kept"),
            "{err}"
        );
    }
    apply(Action::Sync("Retry without duplicate".into()));
    assert_eq!(run(root, &["rev-parse", "HEAD"]), tip);
    assert!(
        git_ops::run(folder, "missing", Action::Fetch, &cancel)
            .unwrap_err()
            .contains("journal was kept")
    );
    assert!(
        git_ops::run(folder, "", Action::Checkout(main.clone()), &cancel)
            .unwrap_err()
            .contains("interrupted Git transition")
    );
    assert!(apply(Action::Recovery).contains("Interrupted Fetch"));
    let changed = root.join("fixture-changed.txt");
    fs::write(&changed, "keep this working change").unwrap();
    assert!(
        git_ops::recovery(folder, true, &cancel)
            .unwrap_err()
            .contains("Preview")
    );
    apply(Action::Recovery);
    assert!(
        git_ops::recovery(folder, true, &cancel)
            .unwrap()
            .contains("repository was left as-is")
    );
    assert_eq!(
        fs::read_to_string(changed).unwrap(),
        "keep this working change"
    );
    fs::write(root.join("workspace.yaml"), "collections:\n- Alpha\n").unwrap();
    apply(commit("Remove Beta", &["workspace.yaml"]));
    assert!(
        run(
            root,
            &["ls-tree", "-r", "--name-only", "HEAD", "--", "Beta"]
        )
        .is_empty()
    );
    assert_eq!(
        fs::read_to_string(root.join(beta_path)).unwrap(),
        request("Local change")
    );
    assert!(status().changes.is_empty());
}
#[test]
#[ignore = "requires Git for Windows OpenSSL to generate temporary certificates"]
fn git_https_refusal_and_cancel_keep_credentials_out_of_local_state() {
    let _review_guard = REVIEW_FIXTURES.lock().unwrap();
    let certificates = tempfile::tempdir().unwrap();
    super::tls::certificates(certificates.path());
    let server = Arc::new(super::tls::fixture_server(certificates.path()));
    let repository = tempfile::tempdir().unwrap();
    let root = repository.path();
    let folder = root.to_str().unwrap();
    run(root, &["init", "-b", "main", "--template="]);
    let ca = certificates.path().join("ca.pem");
    for (key, value) in [
        ("http.sslBackend", "openssl"),
        ("http.sslCAInfo", ca.to_str().unwrap()),
        ("http.sslVerify", "true"),
        ("http.proxy", ""),
        ("credential.helper", ""),
    ] {
        run(root, &["config", "--local", key, value]);
    }
    let cancel = AtomicBool::new(false);
    write_workspace(root);
    let operate = |action| git_ops::run(folder, "origin", action, &cancel);
    for hold in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("https://{}/fixture", listener.local_addr().unwrap());
        run(root, &["config", "--local", "remote.origin.url", &origin]);
        let local_config = run(root, &["config", "--local", "--list"]);

        let error = thread::scope(|scope| {
            let cancel = &cancel;
            let server = server.clone();
            let peer = scope.spawn(move || {
                let tcp = super::streams::accept(&listener);
                drop(listener);
                let conn = rustls::ServerConnection::new(server).unwrap();
                let mut socket = rustls::StreamOwned::new(conn, tcp);
                assert_eq!(read_discovery(&mut socket), None);
                if hold {
                    cancel.store(true, Ordering::Relaxed);
                    match socket.sock.read(&mut [0]) {
                        Ok(0) => {}
                        Err(error)
                            if matches!(
                                error.kind(),
                                std::io::ErrorKind::ConnectionAborted
                                    | std::io::ErrorKind::ConnectionReset
                            ) => {}
                        other => panic!("Canceled Git HTTPS connection did not drain: {other:?}"),
                    }
                } else {
                    socket.write_all(UNAUTHORIZED).unwrap();
                    socket.conn.send_close_notify();
                    socket.flush().unwrap();
                }
            });
            let error = operate(Action::Fetch).unwrap_err();
            peer.join().unwrap();
            error
        });
        cancel.store(false, Ordering::Relaxed);
        let expected = if hold {
            "Git action canceled"
        } else {
            "Git fetch failed"
        };
        assert!(error.contains(expected), "{error}");
        assert!(error.contains("The transition journal was kept"), "{error}");
        assert!(!error.contains("fixture-private-challenge"));
        assert_eq!(run(root, &["config", "--local", "--list"]), local_config);
        assert!(run(root, &["for-each-ref"]).is_empty());
        let recovery = operate(Action::Recovery).unwrap();
        assert!(recovery.contains("Interrupted Fetch"), "{recovery}");
        assert!(!recovery.contains("fixture-private-challenge"));
        assert!(
            git_ops::recovery(folder, true, &cancel)
                .unwrap()
                .contains("The repository was left as-is")
        );
    }

    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("https://{}/fixture", listener.local_addr().unwrap());
    run(root, &["config", "--local", "remote.origin.url", &origin]);
    run(root, &["config", "--local", "protocol.version", "0"]);
    run(
        root,
        &[
            "config",
            "--local",
            "credential.helper",
            r#"!f() { if test "$1" = get; then printf '%s\n' 'username=fixture-user' 'password=fixture-only-password'; fi; }; f"#,
        ],
    );
    let empty_remote = tempfile::tempdir().unwrap();
    run(
        empty_remote.path(),
        &["init", "--bare", "-b", "main", "--template="],
    );
    let advertisement = run(
        empty_remote.path(),
        &["upload-pack", "--stateless-rpc", "--advertise-refs", "."],
    );
    assert_eq!(run(empty_remote.path(), &["for-each-ref"]), "");
    let records = advertisement.strip_suffix("0000").unwrap();
    if !records.is_empty() {
        // Newer Git emits a zero-id capabilities packet even for an empty repository.
        assert_eq!(
            usize::from_str_radix(&records[..4], 16).unwrap(),
            records.len()
        );
        let (id, capabilities) = records[4..].split_once(" capabilities^{}\0").unwrap();
        assert_eq!(id, "0".repeat(40));
        assert!(!capabilities.is_empty());
    }
    let local_config = run(root, &["config", "--local", "--list"]);
    thread::scope(|scope| {
        let peer = scope.spawn(move || {
            let tcp = super::streams::accept(&listener);
            let conn = rustls::ServerConnection::new(server.clone()).unwrap();
            let mut socket = rustls::StreamOwned::new(conn, tcp);
            assert_eq!(read_discovery(&mut socket), None);
            socket.write_all(UNAUTHORIZED).unwrap();
            socket.conn.send_close_notify();
            socket.flush().unwrap();
            drop(socket);

            let tcp = super::streams::accept(&listener);
            drop(listener);
            let conn = rustls::ServerConnection::new(server).unwrap();
            let mut socket = rustls::StreamOwned::new(conn, tcp);
            let expected = format!(
                "Basic {}",
                STANDARD.encode("fixture-user:fixture-only-password")
            );
            assert_eq!(read_discovery(&mut socket).as_deref(), Some(expected.as_str()));
            let body = format!("001e# service=git-upload-pack\n0000{advertisement}");
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: application/x-git-upload-pack-advertisement\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            socket.conn.send_close_notify();
            socket.flush().unwrap();
        });
        let result = operate(Action::Fetch);
        peer.join().unwrap();
        assert!(!result.unwrap().contains("fixture-only-password"));
    });
    assert_eq!(run(root, &["config", "--local", "--list"]), local_config);
    assert!(run(root, &["for-each-ref"]).is_empty());
    assert_eq!(
        operate(Action::Recovery).unwrap(),
        "No interrupted Git transition"
    );
}

#[test]
fn interrupted_clone_blocks_commit_until_review_and_preserves_unrelated_staging() {
    let _review_guard = REVIEW_FIXTURES.lock().unwrap();
    let fixture = tempfile::tempdir().unwrap();
    let source = fixture.path().join("source");
    let dest = fixture.path().join("workspace");
    fs::create_dir_all(source.join(".insomnium")).unwrap();
    fs::create_dir(&dest).unwrap();
    fs::write(source.join(".insomnium/legacy.yml"), "legacy: true\n").unwrap();
    run(&source, &["init", "-b", "main", "--template="]);
    run(&source, &["add", "--all"]);
    run(
        &source,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.test",
            "commit",
            "-m",
            "legacy",
        ],
    );
    let folder = dest.to_str().unwrap();
    let cancel = AtomicBool::new(false);
    let apply = |action| git_ops::run(folder, "origin", action, &cancel);
    let reason = apply(Action::Clone(source.display().to_string())).unwrap_err();
    assert!(reason.contains("requires workspace.yaml"), "{reason}");
    let staged = run(&dest, &["diff", "--cached", "--name-status"]);
    assert!(staged.contains("legacy.yml"));
    write_workspace(&dest);
    let commit = || {
        apply(Action::Commit {
            message: "Add workspace".into(),
            paths: vec![],
            amend: false,
            push: false,
        })
    };
    assert!(commit().unwrap_err().contains("interrupted Git transition"));
    assert!(
        git_ops::workspace_status(folder, &cancel)
            .unwrap()
            .recovery_pending
    );
    assert!(
        apply(Action::Recovery)
            .unwrap()
            .contains("Interrupted Clone")
    );
    git_ops::recovery(folder, true, &cancel).unwrap();
    assert!(
        !git_ops::workspace_status(folder, &cancel)
            .unwrap()
            .recovery_pending
    );
    commit().unwrap();
    assert_eq!(staged, run(&dest, &["diff", "--cached", "--name-status"]));
    assert_eq!(
        run(&dest, &["show", "HEAD:.insomnium/legacy.yml"]),
        "legacy: true"
    );
}
