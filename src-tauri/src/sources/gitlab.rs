use anyhow::{anyhow, Error, Result};
use lifter_core::http::{self, RequestOptions};
use serde_json::Value;

use super::{parse_time, split_repo, token_applies, Meta};
use crate::model::{App, AppSettings, Asset, InstallKind, RawAsset, Release, Settings, SourceKind};
use crate::resolve::detect_kind;

fn opts(s: &Settings, origin: &str) -> RequestOptions {
    let o = RequestOptions::default();
    if s.gitlab_token.trim().is_empty() || !token_applies(origin, &s.gitlab_host) {
        o
    } else {
        // Not PRIVATE-TOKEN: that header survives cross-host redirects.
        o.header("Authorization", format!("Bearer {}", s.gitlab_token.trim()))
    }
}

/// Package files of a private project need the token. `None` = no token for
/// this address.
pub fn private_download(app: &App, asset: &Asset, s: &Settings) -> Option<(String, RequestOptions)> {
    if app.source != SourceKind::Gitlab || s.gitlab_token.trim().is_empty() {
        return None;
    }
    let url = url::Url::parse(&asset.url).ok()?;
    let origin = url.origin().ascii_serialization();
    (token_applies(&origin, &s.gitlab_host) && url.path().starts_with("/api/v4/projects/"))
        .then(|| (asset.url.clone(), opts(s, &origin)))
}

/// GitLab links have a free-text title, like "Linux (x64)". Use the file's own
/// name when only that says what it is.
fn asset_name(title: &str, url: &str) -> String {
    let known = |n: &str| !matches!(detect_kind(n, &AppSettings::default()), InstallKind::Unknown | InstallKind::Binary);
    let file = lifter_core::scrape::file_name_of(url);
    if !known(title) && known(&file) { file } else { title.to_string() }
}

fn explain(e: Error, path: &str, s: &Settings) -> Error {
    let text = e.to_string();
    if text.contains("status 403") || text.contains("status 401") {
        e.context(format!("GitLab refused the token for {path}. It needs the read_api scope (Settings → Access tokens)"))
    } else if text.contains("status 404") {
        let hint = if s.gitlab_token.trim().is_empty() { "add a token with the read_api scope" } else { "your token doesn't have access to it" };
        anyhow!("{path} wasn't found on GitLab. If it is private, {hint} (Settings → Access tokens)")
    } else {
        e.context(format!("looking up GitLab project {path}"))
    }
}

/// (origin, url-encoded project path). Stops at GitLab's `/-/` separator.
fn project_of(url: &str) -> Result<(String, String, String)> {
    let (origin, segs) = split_repo(url, 2)?;
    let path: Vec<&str> = segs.iter().map(|s| s.as_str()).take_while(|s| *s != "-").collect();
    let path = path.join("/");
    Ok((origin, path.replace('/', "%2F"), path))
}

pub fn metadata(url: &str, s: &Settings) -> Result<Meta> {
    let (origin, enc, path) = project_of(url)?;
    let v = http::get_json(&format!("{origin}/api/v4/projects/{enc}"), &opts(s, &origin))
        .map_err(|e| explain(e, &path, s))?;
    Ok(Meta {
        name: v["name"].as_str().unwrap_or_default().to_string(),
        author: v["namespace"]["name"].as_str().unwrap_or_default().to_string(),
        description: v["description"].as_str().unwrap_or_default().to_string(),
        icon_url: v["avatar_url"]
            .as_str()
            .or(v["namespace"]["avatar_url"].as_str())
            .map(|a| if a.starts_with('/') { format!("{origin}{a}") } else { a.to_string() }),
        url: v["web_url"].as_str().map(String::from).unwrap_or(format!("{origin}/{path}")),
    })
}

pub fn tags_page(url: &str, s: &Settings, page: usize) -> Result<Value> {
    let (origin, enc, path) = project_of(url)?;
    http::get_json(&format!("{origin}/api/v4/projects/{enc}/repository/tags?per_page=100&page={page}"), &opts(s, &origin))
        .map_err(|e| explain(e, &path, s))
}

pub fn releases(app: &App, s: &Settings) -> Result<Vec<Release>> {
    let (origin, enc, path) = project_of(&app.url)?;
    let list = http::get_json(
        &format!("{origin}/api/v4/projects/{enc}/releases?per_page=100"),
        &opts(s, &origin),
    )
    .map_err(|e| explain(e, &path, s))?;
    let out = list
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|r| !r["upcoming_release"].as_bool().unwrap_or(false))
                .map(|r: &Value| {
                    let assets = r["assets"]["links"]
                        .as_array()
                        .map(|l| {
                            l.iter()
                                .map(|x| {
                                    let url = x["direct_asset_url"].as_str().or(x["url"].as_str()).unwrap_or_default();
                                    RawAsset {
                                        name: asset_name(x["name"].as_str().unwrap_or_default(), url),
                                        url: url.to_string(),
                                        ..Default::default()
                                    }
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let tag = r["tag_name"].as_str().unwrap_or_default().to_string();
                    Release {
                        title: r["name"].as_str().unwrap_or_default().to_string(),
                        notes: r["description"].as_str().unwrap_or_default().to_string(),
                        url: r["_links"]["self"]
                            .as_str()
                            .map(String::from)
                            .unwrap_or(format!("{origin}/{path}/-/releases/{tag}")),
                        published_at: parse_time(r["released_at"].as_str().or(r["created_at"].as_str())),
                        prerelease: false,
                        commit: r["commit"]["id"].as_str().map(String::from),
                        tag,
                        assets,
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import_export::new_app;

    #[test]
    fn token_goes_only_to_the_gitlab_api() {
        let app = |k| new_app("https://gitlab.com/a/b", k, "b", Default::default());
        let asset = |u: &str| -> Asset {
            serde_json::from_value(serde_json::json!({"name": "b", "url": u, "kind": "binary"})).unwrap()
        };
        let s = Settings { gitlab_token: "SECRET".into(), ..Default::default() };
        let good = asset("https://gitlab.com/api/v4/projects/1/packages/generic/b/1/b.tar.gz");
        let (_, o) = private_download(&app(SourceKind::Gitlab), &good, &s).unwrap();
        assert!(o.headers.contains(&("Authorization".into(), "Bearer SECRET".into())));
        for bad in ["https://evil.com/api/v4/projects/1", "https://gitlab.com@evil.com/api/v4/projects/1", "http://gitlab.com/api/v4/projects/1", "https://gitlab.com/x", "https://gitlab.com/api/v4/projects/../../../x"] {
            assert!(private_download(&app(SourceKind::Gitlab), &asset(bad), &s).is_none(), "{bad}");
        }
        assert!(private_download(&app(SourceKind::Github), &good, &s).is_none());
        assert!(private_download(&app(SourceKind::Gitlab), &good, &Settings::default()).is_none());
    }

    #[test]
    fn titles_give_way_to_file_names() {
        assert_eq!(asset_name("Linux (x64)", "https://x/p-1.0-linux-x64.tar.gz"), "p-1.0-linux-x64.tar.gz");
        assert_eq!(asset_name("p.AppImage", "https://x/download"), "p.AppImage");
        assert_eq!(asset_name("Docs", "https://x/docs"), "Docs");
    }

    /// OBTAINIT_PRIVATE_GITLAB=https://gitlab.com/group/project and GITLAB_TOKEN.
    #[test]
    #[ignore = "needs a token and a private project"]
    fn private_project_with_token() {
        let url = std::env::var("OBTAINIT_PRIVATE_GITLAB").unwrap();
        let s = Settings { gitlab_token: std::env::var("GITLAB_TOKEN").unwrap(), ..Default::default() };
        let start = std::time::Instant::now();
        let meta = metadata(&url, &s).unwrap_or_else(|e| panic!("after {:?}: {e:#}", start.elapsed()));
        for include_prereleases in [false, true] {
            let set = AppSettings { include_prereleases, ..Default::default() };
            let app = new_app(&meta.url, SourceKind::Gitlab, &meta.name, set);
            match crate::resolve::resolve(&app, &s) {
                Err(e) => println!("prereleases {include_prereleases}: {e:#}"),
                Ok(l) => {
                    println!("prereleases {include_prereleases}: {} picks {:?}", l.version, l.selected);
                    let asset = l.assets.iter().find(|a| Some(&a.name) == l.selected.as_ref()).unwrap();
                    let (from, o) = private_download(&app, asset, &s).unwrap();
                    let d = tempfile::tempdir().unwrap();
                    let dl = http::download_to(&from, &o, &d.path().join("f"), &mut |_, _| {}).unwrap();
                    println!("{} bytes, sha256 {}, {:?} in all", dl.bytes, dl.sha256, start.elapsed());
                }
            }
        }
    }
}
