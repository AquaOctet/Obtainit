//! Projects that tag versions without publishing releases, like Blender. The
//! tags give the version; the files come from a download link the user sets,
//! with the version filled in.

use anyhow::{anyhow, bail, Context, Result};
use lifter_core::http::{self, RequestOptions};
use lifter_core::{scrape, version};
use serde_json::Value;

use super::{forgejo, github, gitlab, parse_time};
use crate::model::{App, AppSettings, RawAsset, Release, Settings, SourceKind};
use crate::resolve::{matches_filter, regex_or_err};

const MAX_PAGES: usize = 5;
/// How many versions to look at for one whose file exists.
const MAX_PROBES: usize = 5;

pub fn supported(kind: SourceKind) -> bool {
    matches!(kind, SourceKind::Github | SourceKind::Gitlab | SourceKind::Forgejo)
}

fn page(app: &App, s: &Settings, n: usize) -> Result<Vec<Value>> {
    let list = match app.source {
        SourceKind::Github => github::tags_page(&app.url, s, n)?,
        SourceKind::Gitlab => gitlab::tags_page(&app.url, s, n)?,
        SourceKind::Forgejo => forgejo::tags_page(&app.url, s, n)?,
        _ => bail!("only GitHub, GitLab and Forgejo projects have git tags"),
    };
    Ok(list.as_array().cloned().unwrap_or_default())
}

/// Does the project have tags at all?
pub fn any(app: &App, s: &Settings) -> bool {
    supported(app.source) && page(app, s, 1).is_ok_and(|p| !p.is_empty())
}

/// The version a tag stands for, or `None` for tags like `nightly`.
fn version_in(tag: &str, s: &AppSettings) -> Option<String> {
    let v = version::normalize(&version::extract(tag, &s.version_extraction_regex, &s.match_group)?);
    let plain = v.chars().all(|c| c.is_ascii_alphanumeric() || "._+-".contains(c)) && !v.contains("..");
    (plain && v.starts_with(|c: char| c.is_ascii_digit())).then_some(v)
}

/// Fill `{version}`, `{major}`, `{minor}`, `{patch}` and `{tag}` into a link.
fn fill(template: &str, tag: &str, version: &str) -> Result<String> {
    let template = template.trim();
    let host = template.split_once("://").map(|(_, r)| r.split('/').next().unwrap_or(r));
    if host.is_none_or(|h| h.is_empty() || h.contains('{')) {
        bail!("the link {template:?} must start with a full address, like https://example.org/");
    }
    let mut nums = version.split(|c: char| !c.is_ascii_digit());
    let mut num = || nums.next().filter(|n| !n.is_empty()).unwrap_or("0").to_string();
    let (major, minor, patch) = (num(), num(), num());
    let url = template
        .replace("{version}", version)
        .replace("{major}", &major)
        .replace("{minor}", &minor)
        .replace("{patch}", &patch)
        .replace("{tag}", tag);
    if url.contains(['{', '}']) {
        bail!("unknown placeholder in {template:?}; use {{version}}, {{major}}, {{minor}}, {{patch}} or {{tag}}");
    }
    Ok(url)
}

/// Find the SHA-256 of `file` in a checksum list (`<hash>  <name>` lines, or
/// just the hash).
fn sha256_in(text: &str, file: &str) -> Option<String> {
    let hash = |l: &str| l.split_whitespace().find(|w| w.len() == 64 && w.chars().all(|c| c.is_ascii_hexdigit())).map(str::to_lowercase);
    let named = text
        .lines()
        .filter(|l| l.split_whitespace().any(|w| w.trim_start_matches(['*', '(']).trim_end_matches(')') == file))
        .find_map(hash);
    let mut words = text.split_whitespace();
    named.or_else(|| match (words.next(), words.next()) {
        (Some(only), None) => hash(only),
        _ => None,
    })
}

/// The file behind the download link, or `None` if it isn't there (yet).
fn probe(url: &str, checksums: Option<&str>, o: &RequestOptions) -> Result<Option<RawAsset>> {
    let resp = match http::get(url, o) {
        Ok(r) => r,
        Err(e) if [403, 404, 410].iter().any(|c| format!("{e:#}").contains(&format!("status {c}"))) => return Ok(None),
        Err(e) => return Err(e),
    };
    let header = |n: &str| resp.headers().get(n).and_then(|v| v.to_str().ok()).map(String::from);
    let name = scrape::file_name_of(url);
    let sha256 = match checksums {
        None => None,
        Some(u) => Some(
            sha256_in(&http::get_string(u, o)?, &name).ok_or_else(|| anyhow!("{u} lists no SHA-256 for {name}"))?,
        ),
    };
    Ok(Some(RawAsset {
        size: header("content-length").and_then(|v| v.parse().ok()).unwrap_or(0),
        updated_at: header("last-modified")
            .and_then(|d| chrono::DateTime::parse_from_rfc2822(&d).ok())
            .map(|d| d.to_utc()),
        name,
        url: url.to_string(),
        sha256,
        ..Default::default()
    }))
}

/// Tags as releases, highest version first.
pub fn releases(app: &App, s: &Settings) -> Result<Vec<Release>> {
    let set = &app.settings;
    let mut tags = vec![];
    for n in 1..=MAX_PAGES {
        let p = page(app, s, n)?;
        if p.is_empty() {
            break;
        }
        tags.extend(p);
    }
    let title = regex_or_err(&set.release_title_filter, "release title filter")?;
    let mut list: Vec<(String, Release)> = tags
        .iter()
        .filter_map(|t| {
            let tag = t["name"].as_str()?.to_string();
            let v = version_in(&tag, set)?;
            let r = Release {
                title: tag.clone(),
                url: super::tag_page_url(app, &tag),
                published_at: parse_time(t["commit"]["created_at"].as_str().or(t["commit"]["created"].as_str())),
                prerelease: version::looks_prerelease(&tag),
                commit: t["commit"]["sha"].as_str().or(t["commit"]["id"].as_str()).map(String::from),
                tag,
                ..Default::default()
            };
            let wanted = (set.include_prereleases || !r.prerelease) && matches_filter(&r.title, &title, set.invert_title_filter);
            wanted.then_some((v, r))
        })
        .collect();
    if list.is_empty() {
        bail!("no tag that looks like a version matched this app's filters");
    }
    list.sort_by(|a, b| version::compare(&b.0, &a.0));

    if set.download_url.trim().is_empty() {
        return Ok(list.into_iter().map(|(_, r)| r).collect());
    }
    // Tags often appear before the files do, so look for the newest version
    // that can be downloaded. With a minimum age, older ones are needed too.
    let o = RequestOptions { allow_insecure: set.allow_insecure, ..Default::default() };
    let newest = list[0].1.tag.clone();
    let mut out = vec![];
    for (v, mut r) in list.into_iter().take(MAX_PROBES) {
        let url = fill(&set.download_url, &r.tag, &v)?;
        let sums = match set.checksum_url.trim() {
            "" => None,
            t => Some(fill(t, &r.tag, &v)?),
        };
        let found = probe(&url, sums.as_deref(), &o).with_context(|| format!("looking for the file of {}", r.tag))?;
        if let Some(a) = found {
            r.published_at = a.updated_at.or(r.published_at);
            r.assets = vec![a];
            out.push(r);
            if set.min_update_age_days == 0 {
                break;
            }
        } else if !set.fallback_to_older_releases {
            break;
        }
    }
    if out.is_empty() {
        bail!("the download link has no file for {newest}; check it under Options, Releases");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import_export::new_app;

    const BLENDER: &str = "https://download.blender.org/release/Blender{major}.{minor}/blender-{version}-linux-x64.tar.xz";

    #[test]
    fn links_are_filled_in() {
        let s = AppSettings::default();
        let v = version_in("v5.3.1", &s).unwrap();
        assert_eq!(fill(BLENDER, "v5.3.1", &v).unwrap(), "https://download.blender.org/release/Blender5.3/blender-5.3.1-linux-x64.tar.xz");
        assert_eq!(fill("https://x/{tag}/{patch}", "v5.3", "5.3").unwrap(), "https://x/v5.3/0");
        for bad in ["https://{tag}.evil/x", "x/{version}", "https://x/{os}"] {
            assert!(fill(bad, "v1", "1").is_err(), "{bad}");
        }
        for tag in ["nightly", "v1/../../x", "v1@evil", "v1..2"] {
            assert!(version_in(tag, &s).is_none(), "{tag}");
        }
    }

    #[test]
    fn checksums_are_found_by_file_name() {
        let (a, b) = ("a".repeat(64), "b".repeat(64));
        let list = format!("{a}  tool-1.zip\n{b} *tool-1.tar.xz\n");
        assert_eq!(sha256_in(&list, "tool-1.tar.xz"), Some(b.clone()));
        assert_eq!(sha256_in(&list, "tool-1.tar"), None);
        assert_eq!(sha256_in(&format!("{b}\n"), "any"), Some(b));
    }

    #[test]
    #[ignore = "needs the network"]
    fn blender() {
        let mut set = AppSettings {
            use_tags: true,
            download_url: BLENDER.into(),
            checksum_url: "https://download.blender.org/release/Blender{major}.{minor}/blender-{version}.sha256".into(),
            ..Default::default()
        };
        let check = |set: &AppSettings| {
            let app = new_app("https://github.com/blender/blender", SourceKind::Github, "blender", set.clone());
            crate::resolve::resolve(&app, &Settings::default())
        };
        let l = check(&set).unwrap();
        let a = &l.assets[0];
        println!("{} {:?} {} bytes, {:?}, {:?}", l.version, l.selected, a.size, a.sha256, l.published_at);
        assert!(l.selected.is_some() && a.sha256.is_some() && a.size > 100_000_000);
        set.release_title_filter = r"^v4\.5\.".into();
        println!("4.5 only: {}", check(&set).unwrap().version);
        set.download_url.clear();
        println!("no link: {} {:?}", check(&set).unwrap().version, check(&set).unwrap().selected);
        set.use_tags = false;
        println!("off: {:#}", check(&set).unwrap_err());
    }
}
