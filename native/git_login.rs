use super::{check_cancel, windows_job};
use std::{
    io::{Read, Write},
    process::Stdio,
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

fn credential(
    args: &[&str],
    input: &[u8],
    namespace: Option<&str>,
    interactive: bool,
    cancel: &AtomicBool,
) -> Result<Vec<u8>, String> {
    check_cancel(cancel)?;
    let folder = tempfile::tempdir().map_err(|_| "Could not isolate Git sign-in")?;
    let mut cmd = crate::git::git_at(folder.path());
    cmd.arg("credential-manager")
        .args(args)
        .env("GIT_CEILING_DIRECTORIES", folder.path().parent().unwrap())
        .env(
            "GCM_INTERACTIVE",
            if interactive { "true" } else { "false" },
        )
        .env("GCM_GUI_PROMPT", "true")
        .env("GCM_GITLAB_AUTHMODES", "pat")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_TRACE", "false")
        .env("GCM_TRACE_SECRETS", "false")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(namespace) = namespace {
        cmd.env("GCM_NAMESPACE", namespace);
    }
    credential_output(cmd, input, cancel)?.ok_or_else(|| {
        "Git sign-in failed or cancelled. Check Git Credential Manager or use Git URL.".into()
    })
}

fn credential_output(
    cmd: std::process::Command,
    input: &[u8],
    cancel: &AtomicBool,
) -> Result<Option<Vec<u8>>, String> {
    check_cancel(cancel)?;
    let (mut child, _job) = windows_job::spawn(cmd)?;
    let mut stdin = child.stdin.take().ok_or("Git sign-in input unavailable")?;
    let stdout = child
        .stdout
        .take()
        .ok_or("Git sign-in output unavailable")?;
    let input = input.to_vec();
    let io = std::thread::spawn(move || -> std::io::Result<Vec<u8>> {
        stdin.write_all(&input)?;
        drop(stdin);
        let mut bytes = Vec::new();
        stdout.take(32769).read_to_end(&mut bytes)?;
        Ok(bytes)
    });
    let start = Instant::now();
    loop {
        check_cancel(cancel)?;
        if start.elapsed() > Duration::from_secs(180) {
            return Err("Git sign-in timed out".into());
        }
        if let Some(status) = child
            .try_wait()
            .map_err(|_| "Could not monitor Git sign-in")?
        {
            if !status.success() {
                return Ok(None);
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(_job);
    io.join()
        .ok()
        .and_then(Result::ok)
        .filter(|v| v.len() <= 32768)
        .map(Some)
        .ok_or_else(|| "Could not read Git sign-in result".into())
}

pub fn valid_account(username: &str) -> bool {
    !username.is_empty()
        && username.len() <= 128
        && username
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'@' | b'+' | b'-'))
}

pub fn github_accounts(add: bool, cancel: &AtomicBool) -> Result<Vec<String>, String> {
    if add {
        credential(
            &["github", "login", "--force", "--browser"],
            b"",
            None,
            true,
            cancel,
        )?;
    }
    let bytes = credential(&["github", "list"], b"", None, false, cancel)?;
    let data = std::str::from_utf8(&bytes).map_err(|_| "Invalid GitHub account list")?;
    let mut accounts: Vec<_> = data
        .lines()
        .filter(|user| valid_account(user))
        .map(str::to_owned)
        .collect();
    accounts.sort_by_key(|user| user.to_ascii_lowercase());
    accounts.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    Ok(accounts)
}

pub struct Browse {
    pub gitlab: bool,
    pub user: Option<String>,
    pub fresh: bool,
    pub reuse: bool,
    pub page: usize,
    pub forward: bool,
    pub query: String,
}

pub struct GithubCredential(Vec<u8>);

pub fn github_identity(cancel: &AtomicBool) -> Result<(Vec<String>, bool), String> {
    if let Some(credential) = github_cli(cancel)? {
        let (user, _) = sign_in_fields(&credential.0)?;
        let login = gh_output(
            &["api", "--hostname", "github.com", "user", "--jq", ".login"],
            b"",
            cancel,
        )?
        .ok_or("Could not verify GitHub CLI access")?;
        if !user.eq_ignore_ascii_case(String::from_utf8_lossy(&login).trim()) {
            return Err("GitHub CLI account changed. Retry GitHub.".into());
        }
        return Ok((vec![user.to_owned()], true));
    }
    Ok((github_accounts(false, cancel)?, false))
}

pub fn github_cli(cancel: &AtomicBool) -> Result<Option<GithubCredential>, String> {
    let bytes = gh_output(
        &["auth", "git-credential", "get"],
        b"protocol=https\nhost=github.com\n\n",
        cancel,
    )?;
    Ok(bytes.filter(|v| !v.is_empty()).map(GithubCredential))
}

fn gh_output(args: &[&str], input: &[u8], cancel: &AtomicBool) -> Result<Option<Vec<u8>>, String> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let Some(gh) = std::env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("gh.exe"))
        .find(|file| file.is_file())
    else {
        return Ok(None);
    };
    let folder = tempfile::tempdir().map_err(|_| "Could not isolate GitHub CLI")?;
    let mut cmd = crate::background::command(gh);
    cmd.current_dir(folder.path())
        .args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    credential_output(cmd, input, cancel)
}

fn sign_in_fields(bytes: &[u8]) -> Result<(&str, &str), String> {
    let data = std::str::from_utf8(bytes).map_err(|_| "Invalid Git sign-in response")?;
    let field = |prefix: &str| {
        data.lines()
            .find_map(|l| l.strip_prefix(prefix))
            .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
            .ok_or("Missing Git sign-in details")
    };
    let user = field("username=")?;
    if !valid_account(user) {
        return Err("Invalid Git account name".into());
    }
    Ok((user, field("password=")?))
}

pub fn repositories(
    browse: Browse,
    cli: Option<GithubCredential>,
    cancel: &AtomicBool,
) -> Result<(String, crate::git_repos::Page), String> {
    let Browse {
        gitlab,
        user,
        fresh,
        reuse,
        page,
        forward,
        query,
    } = browse;
    let host = if gitlab { "gitlab.com" } else { "github.com" };
    let target = format!("protocol=https\nhost={host}\n");
    let request = if let Some(user) = &user {
        if !valid_account(user) {
            return Err("Enter a valid account username".into());
        }
        format!("{target}username={user}\n\n")
    } else {
        format!("{target}\n")
    };
    // GCM's GitLab provider has no account command. An empty PAT namespace forces its sign-in prompt.
    let namespace = fresh.then(|| format!("insomnium-{}", uuid::Uuid::new_v4()));
    let from_cli = cli.is_some();
    let bytes = if let Some(GithubCredential(bytes)) = cli {
        if gitlab {
            return Err("GitHub CLI cannot be used for GitLab".into());
        }
        bytes
    } else {
        credential(
            &["get"],
            request.as_bytes(),
            namespace.as_deref(),
            !reuse && (gitlab || user.is_none()),
            cancel,
        )?
    };
    let (username, token) = sign_in_fields(&bytes)?;
    if user.is_some_and(|user| !user.eq_ignore_ascii_case(username)) {
        return Err("Git account changed. Select your account again.".into());
    }

    let repositories = crate::git_repos::list(gitlab, token, page, forward, &query, cancel)?;
    if !reuse && !from_cli {
        credential(
            &["store"],
            format!("{target}username={username}\npassword={token}\n\n").as_bytes(),
            None,
            false,
            cancel,
        )?;
    }
    Ok((username.to_owned(), repositories))
}
