use anyhow::{anyhow, Error, Result};
use lifter_core::http::{self, RequestOptions};
use serde_json::Value;

use super::{parse_time, split_repo, Meta};
use crate::model::{App, Asset, RawAsset, Release, Settings, SourceKind};

const API: &str = "https://api.github.com/";

fn token(s: &Settings) -> String {
    if s.github_cli {
        // Falls back to a saved token; gh_cli logs why.
        if let Ok(t) = super::gh_cli::token() {
            return t;
        }
    }
    if s.github_token.trim().is_empty() {
        std::env::var("GITHUB_TOKEN").unwrap_or_default()
    } else {
        s.github_token.trim().to_string()
    }
}

/// Files of a private repository only download through the API, with the
/// token. `None` = use the normal public link.
pub fn private_download(app: &App, asset: &Asset, s: &Settings) -> Option<(String, RequestOptions)> {
    let url = asset.api_url.clone().filter(|u| u.starts_with(API))?;
    (app.source == SourceKind::Github && !token(s).is_empty())
        .then(|| (url, opts(s).header("Accept", "application/octet-stream")))
}

fn opts(s: &Settings) -> RequestOptions {
    let o = RequestOptions::default()
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28");
    let token = token(s);
    if token.is_empty() {
        o
    } else {
        o.header("Authorization", format!("Bearer {token}"))
    }
}

/// owner/repo from any github.com URL (extra path parts are ignored).
pub fn repo_of(url: &str) -> Result<String> {
    let (_, segs) = split_repo(url, 2)?;
    Ok(format!("{}/{}", segs[0], segs[1].trim_end_matches(".git")))
}

/// GitHub answers 404 for private repositories a token can't see, without a
/// reason. The owner's page often has one, e.g. an organization's token rules.
fn explain(e: Error, repo: &str, s: &Settings) -> Error {
    if !e.to_string().contains("status 404") {
        return e.context(format!("looking up GitHub repository {repo}"));
    }
    if token(s).is_empty() {
        return anyhow!("{repo} wasn't found on GitHub. If it is private, sign in under Settings → Access tokens");
    }
    let owner = repo.split('/').next().unwrap_or_default();
    match refusal(&format!("{API}orgs/{owner}"), s) {
        Some(why) => anyhow!("{repo} wasn't found on GitHub. GitHub says: {why}"),
        None => anyhow!("{repo} wasn't found on GitHub. If it is private, your GitHub login or token doesn't have access to it"),
    }
}

/// GitHub's message if it refuses this request outright.
fn refusal(url: &str, s: &Settings) -> Option<String> {
    let mut req = http::agent(false, http::TEXT_TIMEOUT).get(url);
    for (k, v) in &opts(s).headers {
        req = req.header(k.as_str(), v.as_str());
    }
    let mut resp = req.call().ok()?;
    if resp.status().as_u16() != 403 {
        return None;
    }
    refusal_text(&resp.body_mut().read_to_string().ok()?)
}

fn refusal_text(body: &str) -> Option<String> {
    let v: Value = serde_json::from_str(body).ok()?;
    let m = v["message"].as_str()?.trim();
    (!m.is_empty()).then(|| m.chars().take(400).collect())
}

pub fn metadata(url: &str, s: &Settings) -> Result<Meta> {
    let repo = repo_of(url)?;
    let v = http::get_json(&format!("https://api.github.com/repos/{repo}"), &opts(s))
        .map_err(|e| explain(e, &repo, s))?;
    let full = v["full_name"].as_str().unwrap_or(&repo).to_string();
    Ok(Meta {
        name: v["name"].as_str().unwrap_or_default().to_string(),
        author: v["owner"]["login"].as_str().unwrap_or_default().to_string(),
        description: v["description"].as_str().unwrap_or_default().to_string(),
        icon_url: v["owner"]["avatar_url"].as_str().map(String::from),
        url: format!("https://github.com/{full}"),
    })
}

fn parse_release(r: &Value) -> Release {
    let assets = r["assets"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|x| RawAsset {
                    name: x["name"].as_str().unwrap_or_default().to_string(),
                    url: x["browser_download_url"].as_str().unwrap_or_default().to_string(),
                    api_url: x["url"].as_str().map(String::from),
                    size: x["size"].as_u64().unwrap_or(0),
                    sha256: x["digest"]
                        .as_str()
                        .and_then(|d| d.strip_prefix("sha256:"))
                        .map(String::from),
                    updated_at: parse_time(x["updated_at"].as_str()),
                })
                .collect()
        })
        .unwrap_or_default();
    Release {
        tag: r["tag_name"].as_str().unwrap_or_default().to_string(),
        title: r["name"].as_str().unwrap_or_default().to_string(),
        notes: r["body"].as_str().unwrap_or_default().to_string(),
        url: r["html_url"].as_str().unwrap_or_default().to_string(),
        published_at: parse_time(r["published_at"].as_str().or(r["created_at"].as_str())),
        prerelease: r["prerelease"].as_bool().unwrap_or(false),
        commit: None,
        assets,
    }
}

/// One page of the repository's tags, as GitHub lists them.
pub fn tags_page(url: &str, s: &Settings, page: usize) -> Result<Value> {
    let repo = repo_of(url)?;
    http::get_json(&format!("https://api.github.com/repos/{repo}/tags?per_page=100&page={page}"), &opts(s))
        .map_err(|e| explain(e, &repo, s))
}

pub fn releases(app: &App, s: &Settings) -> Result<Vec<Release>> {
    let repo = repo_of(&app.url)?;
    let o = opts(s);
    let list = http::get_json(
        &format!("https://api.github.com/repos/{repo}/releases?per_page=100"),
        &o,
    )
    .map_err(|e| explain(e, &repo, s))?;
    let mut out: Vec<Release> = list
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|r| !r["draft"].as_bool().unwrap_or(false))
                .map(parse_release)
                .collect()
        })
        .unwrap_or_default();

    // Obtainium's "verify the 'latest' tag": trust GitHub's own idea of the
    // latest release and put it first.
    if app.settings.verify_latest_tag {
        let latest = http::get_json(&format!("https://api.github.com/repos/{repo}/releases/latest"), &o)?;
        let tag = latest["tag_name"].as_str().unwrap_or_default().to_string();
        out.retain(|r| r.tag != tag);
        out.insert(0, parse_release(&latest));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import_export::new_app;

    #[test]
    fn shows_githubs_reason() {
        let body = r#"{"message":"The 'x' organization forbids access","status":"403"}"#;
        assert_eq!(refusal_text(body).unwrap(), "The 'x' organization forbids access");
        assert!(refusal_text("<html>").is_none() && refusal_text(r#"{"message":""}"#).is_none());
        let other = explain(anyhow!("fetching u: status 500: x"), "a/b", &Settings::default());
        assert!(format!("{other:#}").contains("status 500"));
    }

    #[test]
    fn token_goes_only_to_the_github_api() {
        let app = |k| new_app("https://github.com/a/b", k, "b", Default::default());
        let asset = |u: &str| -> Asset {
            serde_json::from_value(serde_json::json!({"name": "b", "url": "https://x/b", "kind": "binary", "api_url": u})).unwrap()
        };
        let s = Settings { github_token: "SECRET".into(), ..Default::default() };
        let good = asset("https://api.github.com/repos/a/b/releases/assets/1");
        let (url, o) = private_download(&app(SourceKind::Github), &good, &s).unwrap();
        assert_eq!(Some(url), good.api_url);
        assert!(o.headers.contains(&("Accept".into(), "application/octet-stream".into())));
        assert!(o.headers.contains(&("Authorization".into(), "Bearer SECRET".into())));

        for bad in ["https://api.github.com.evil.com/x", "http://api.github.com/x", "https://evil.com/x"] {
            assert!(private_download(&app(SourceKind::Github), &asset(bad), &s).is_none(), "{bad}");
        }
        assert!(private_download(&app(SourceKind::Gitlab), &good, &s).is_none());
    }

    /// OBTAINIT_PRIVATE_REPO=https://github.com/owner/repo, readable by `gh`.
    #[test]
    #[ignore = "needs a gh login and a private repository"]
    fn private_repo_with_gh_login() {
        let url = std::env::var("OBTAINIT_PRIVATE_REPO").unwrap();
        let s = Settings { github_cli: true, ..Default::default() };
        let meta = metadata(&url, &s).unwrap();
        let app = new_app(&meta.url, SourceKind::Github, &meta.name, Default::default());
        let latest = crate::resolve::resolve(&app, &s).unwrap();
        let asset = &latest.assets[0];
        let (from, o) = private_download(&app, asset, &s).unwrap();
        let d = tempfile::tempdir().unwrap();
        let dl = http::download_to(&from, &o, &d.path().join("f"), &mut |_, _| {}).unwrap();
        assert_eq!(Some(&dl.sha256), asset.sha256.as_ref());
        println!("{} {} {} bytes, sha256 ok", latest.version, asset.name, dl.bytes);
    }
}
