use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use reqwest::{Client, StatusCode};
use serde::Deserialize;
use url::Url;

pub const PAGE_SIZE: usize = 20;
const GITHUB_PAGE: usize = 100;
const MAX_BODY: usize = 4 * 1024 * 1024;

#[derive(Clone)]
pub struct Repository {
    pub url: String,
    pub name: String,
    pub private: bool,
}

pub struct Page {
    pub entries: Vec<Repository>,
    pub number: usize,
    pub next: bool,
}

pub fn list(
    gitlab: bool,
    token: &str,
    page: usize,
    forward: bool,
    query: &str,
    cancel: &AtomicBool,
) -> Result<Page, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("Repository listing cancelled".into());
    }
    if page == 0 || token.is_empty() || token.len() > 8192 || query.len() > 1024 {
        return Err("Repository listing requires a page number and a valid access token".into());
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "Could not configure the repository listing runtime")?;
    runtime.block_on(async {
        let mut interval = tokio::time::interval(Duration::from_millis(50));
        tokio::select! {
            biased;
            _ = async {
                while !cancel.load(Ordering::Relaxed) {
                    interval.tick().await;
                }
            } => Err("Repository listing cancelled".into()),
            result = scan(gitlab, token, page, forward, query) => {
                if cancel.load(Ordering::Relaxed) {
                    return Err("Repository listing cancelled".into());
                }
                result
            },
        }
    })
}

async fn scan(
    gitlab: bool,
    token: &str,
    start: usize,
    forward: bool,
    query: &str,
) -> Result<Page, String> {
    let client = Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(15))
        .user_agent("Insomnium")
        .build()
        .map_err(|_| "Could not configure the repository listing client")?;
    if !gitlab {
        let mut entries = Vec::new();
        for number in 1..=1000 {
            let (batch, more) = fetch(&client, false, token, number).await?;
            entries.extend(batch);
            if !more {
                return Ok(Page {
                    entries,
                    number: 1,
                    next: false,
                });
            }
        }
        return Err("GitHub repository list exceeds the page limit".into());
    }
    let mut number = start;
    for attempt in 0..5 {
        let (mut entries, next) = fetch(&client, true, token, number).await?;
        retain_matching(&mut entries, query);
        if !entries.is_empty() || (forward && !next) || (!forward && number == 1) || attempt == 4 {
            return Ok(Page {
                entries,
                number,
                next,
            });
        }
        number = if forward { number + 1 } else { number - 1 };
    }
    unreachable!()
}

async fn fetch(
    client: &Client,
    gitlab: bool,
    token: &str,
    page: usize,
) -> Result<(Vec<Repository>, bool), String> {
    let (endpoint, host) = if gitlab {
        ("https://gitlab.com/api/v4/projects", "gitlab.com")
    } else {
        ("https://api.github.com/user/repos", "github.com")
    };
    let request = client.get(endpoint).bearer_auth(token).query(&[
        ("per_page", if gitlab { PAGE_SIZE } else { GITHUB_PAGE }),
        ("page", page),
    ]);
    let request = if gitlab {
        request.query(&[("membership", "true"), ("order_by", "id"), ("sort", "asc")])
    } else {
        request.query(&[
            ("affiliation", "owner"),
            ("sort", "full_name"),
            ("direction", "asc"),
        ])
    };
    let mut response = request
        .send()
        .await
        .map_err(|_| "Could not contact the repository provider")?;
    match response.status() {
        StatusCode::OK => {}
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
            return Err("The repository provider denied access".into());
        }
        status => {
            return Err(format!(
                "The repository provider returned HTTP {}",
                status.as_u16()
            ));
        }
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "Could not read the repository list")?
    {
        if chunk.len() > MAX_BODY - body.len() {
            return Err("The repository list exceeds the response size limit".into());
        }
        body.extend_from_slice(&chunk);
    }

    decode(&body, gitlab, host)
}

fn retain_matching(entries: &mut Vec<Repository>, query: &str) {
    let query = query.trim().to_ascii_lowercase();
    entries.retain(|repo| repo.name.to_ascii_lowercase().contains(&query));
}

fn decode(body: &[u8], gitlab: bool, host: &str) -> Result<(Vec<Repository>, bool), String> {
    #[derive(Deserialize)]
    struct ProviderEntry {
        clone_url: Option<String>,
        http_url_to_repo: Option<String>,
        private: Option<bool>,
        fork: Option<bool>,
        visibility: Option<String>,
    }

    let repositories: Vec<ProviderEntry> = serde_json::from_slice(body)
        .map_err(|_| "The repository provider returned invalid data")?;
    let limit = if gitlab { PAGE_SIZE } else { GITHUB_PAGE };
    if repositories.len() > limit {
        return Err("The repository provider returned too many entries".into());
    }
    let more = repositories.len() == limit;
    let entries = repositories
        .into_iter()
        .filter(|repo| gitlab || repo.fork == Some(false))
        .map(|repo| {
            let address = if gitlab {
                repo.http_url_to_repo
            } else {
                repo.clone_url
            };
            let url = address
                .and_then(|address| clone_url(&address, host))
                .ok_or("The repository provider returned an invalid clone URL")?;
            let name = url
                .splitn(4, '/')
                .nth(3)
                .unwrap()
                .strip_suffix(".git")
                .unwrap()
                .to_owned();
            let private = if gitlab {
                repo.visibility.as_deref() == Some("private")
            } else {
                repo.private == Some(true)
            };
            Ok::<_, String>(Repository { url, name, private })
        })
        .collect::<Result<_, _>>()?;
    Ok((entries, more))
}

fn clone_url(address: &str, host: &str) -> Option<String> {
    if address.len() > 8192 || address.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let url = Url::parse(address).ok()?;
    let path = url.path().strip_prefix('/')?.strip_suffix(".git")?;
    if url.as_str() != address
        || url.scheme() != "https"
        || url.host_str() != Some(host)
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !path.contains('/')
        || path.split('/').any(|segment| {
            segment.is_empty()
                || !segment
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        })
    {
        return None;
    }
    Some(url.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_pages_keep_visibility_and_filter_on_namespace_and_name() {
        let github =
            br#"[{"clone_url":"https://github.com/team/alpha.git","private":true,"fork":false},
            {"clone_url":"https://github.com/team/other.git","private":false,"fork":false},
            {"clone_url":"https://github.com/team/alpha-fork.git","fork":true}]"#;
        let gitlab = br#"[{"http_url_to_repo":"https://gitlab.com/team/nested/alpha.git","visibility":"private"},
            {"http_url_to_repo":"https://gitlab.com/team/other.git","visibility":"internal"}]"#;
        for (fixture, host, lab, name) in [
            (github.as_slice(), "github.com", false, "team/alpha"),
            (gitlab.as_slice(), "gitlab.com", true, "team/nested/alpha"),
        ] {
            let (mut page, more) = decode(fixture, lab, host).unwrap();
            assert!(!more);
            assert_eq!(page.len(), 2);
            assert!(!page[1].private);
            retain_matching(&mut page, " ALPHA ");
            assert_eq!(page.len(), 1);
            assert_eq!(page[0].name, name);
            assert!(page[0].private);
        }
        for url in [
            "https://user:secret@github.com/team/alpha.git",
            "https://github.com/team/alpha.git?token=secret",
            "https://gitlab.com/team/alpha.git",
        ] {
            assert!(clone_url(url, "github.com").is_none());
        }
    }
}
