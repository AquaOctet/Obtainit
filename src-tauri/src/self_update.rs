//! Obtainit updating itself from its own GitHub releases, using the same
//! engine it uses for every other app. It works out how it was installed
//! (AppImage, .deb, .rpm, Mac app, Windows installer or MSI) and fetches the matching
//! prebuilt file from the newest release.

use std::path::PathBuf;
use std::sync::Mutex;

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

use crate::import_export::new_app;
use crate::model::{App, AppSettings, Asset, InstallKind, Installed, SourceKind};
use crate::ops::{progress, state};
use crate::{resolve, sources, store, system};

pub const REPO_URL: &str = "https://github.com/AquaOctet/Obtainit";
const ICON_URL: &str = "https://raw.githubusercontent.com/AquaOctet/Obtainit/main/src-tauri/icons/128x128.png";
const PROGRESS_ID: &str = "obtainit-self";
/// Only files named like this are Obtainit itself.
const ASSET_FILTER: &str = "^Obtainit[_-]";

/// How this copy of Obtainit was installed.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    AppImage,
    Deb,
    Rpm,
    /// A Mac app in a folder we can find again.
    App,
    /// Windows NSIS setup (per-user install).
    Nsis,
    Msi,
    /// Unpacked somewhere by hand: updates can be downloaded, not installed.
    Portable,
    /// A development build.
    Dev,
}

#[derive(Serialize, Clone, Debug)]
pub struct Status {
    pub current: String,
    pub latest: Option<String>,
    pub available: bool,
    pub method: Method,
    pub can_install: bool,
    pub asset: Option<Asset>,
    pub notes: String,
    pub release_url: String,
    pub error: Option<String>,
    pub checked_at: Option<DateTime<Utc>>,
}

static STATUS: Mutex<Option<Status>> = Mutex::new(None);
static NOTIFIED: Mutex<Option<String>> = Mutex::new(None);

pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

fn exe() -> PathBuf {
    installed_path(std::env::current_exe().unwrap_or_default())
}

/// Linux adds " (deleted)" to our path once a package update replaces the
/// file; the new version is at the path without it.
fn installed_path(p: PathBuf) -> PathBuf {
    match p.to_str().and_then(|s| s.strip_suffix(" (deleted)")) {
        Some(s) if cfg!(target_os = "linux") => s.into(),
        _ => p,
    }
}

/// The Mac app we run from. An app opened straight from a download runs from
/// a temporary copy, which can't be updated.
fn bundle(exe: &std::path::Path) -> Option<PathBuf> {
    let app = exe.ancestors().find(|p| p.extension().is_some_and(|x| x == "app"))?;
    (!app.to_string_lossy().contains("/AppTranslocation/") && !app.starts_with("/Volumes")).then(|| app.into())
}

pub fn method() -> Method {
    if cfg!(debug_assertions) {
        return Method::Dev;
    }
    if cfg!(windows) {
        let exe = exe().to_string_lossy().to_lowercase();
        let local = dirs::data_local_dir().map(|p| p.to_string_lossy().to_lowercase()).unwrap_or_default();
        if !local.is_empty() && exe.starts_with(&local) {
            return Method::Nsis;
        }
        if exe.contains("\\program files") {
            return Method::Msi;
        }
        return Method::Portable;
    }
    if cfg!(target_os = "macos") {
        return if bundle(&exe()).is_some() { Method::App } else { Method::Portable };
    }
    // Programs started from another AppImage inherit its variables, so check
    // that we really run from inside this one.
    let mounted = std::env::var_os("APPDIR").is_some_and(|d| !d.is_empty() && exe().starts_with(d));
    if mounted && std::env::var_os("APPIMAGE").is_some() {
        return Method::AppImage;
    }
    let path = exe().to_string_lossy().into_owned();
    if system::has("dpkg") && system::run_stdout("dpkg", &["-S", &path]).is_some() {
        return Method::Deb;
    }
    if system::has("rpm") && system::run_stdout("rpm", &["-qf", &path]).is_some() {
        return Method::Rpm;
    }
    Method::Portable
}

fn kind_for(m: &Method) -> Option<InstallKind> {
    Some(match m {
        Method::AppImage => InstallKind::AppImage,
        Method::Deb => InstallKind::Deb,
        Method::Rpm => InstallKind::Rpm,
        Method::App => InstallKind::Dmg,
        Method::Nsis => InstallKind::Installer,
        Method::Msi => InstallKind::Msi,
        Method::Portable | Method::Dev => return None,
    })
}

/// Pick only Obtainit's own file, of the kind this copy was installed from.
fn app_settings(kind: Option<InstallKind>) -> AppSettings {
    AppSettings {
        install_kind: kind
            .and_then(|k| serde_json::to_value(k).ok())
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_else(|| "auto".into()),
        exe_mode: "installer".into(),
        asset_filter: ASSET_FILTER.into(),
        ..Default::default()
    }
}

/// Is this list entry Obtainit itself?
pub fn is_self(app: &App) -> bool {
    app.source == SourceKind::Github
        && sources::github::repo_of(&app.url)
            .is_ok_and(|r| REPO_URL.trim_start_matches("https://github.com/").eq_ignore_ascii_case(&r))
}

/// Show Obtainit in its own app list, at the version that is running.
pub fn list_self(s: &mut store::Store) {
    let kind = kind_for(&method());
    if list_in(&mut s.apps, &mut s.settings.self_listed, kind) {
        s.save_settings();
    }
    s.save_apps();
}

/// True the first time, when the entry is added.
fn list_in(apps: &mut Vec<App>, listed: &mut bool, kind: Option<InstallKind>) -> bool {
    let first = !std::mem::replace(listed, true);
    if first && !apps.iter().any(is_self) {
        let mut a = new_app(REPO_URL, SourceKind::Github, "Obtainit", app_settings(kind));
        a.author = "AquaOctet".into();
        a.description = "This app. Installs and updates your other apps.".into();
        a.icon_url = Some(ICON_URL.into());
        apps.push(a);
    }
    for a in apps.iter_mut().filter(|a| is_self(a)) {
        a.settings.install_kind = app_settings(kind).install_kind;
        if a.installed.as_ref().is_some_and(|i| i.manual && i.version == current_version()) {
            continue;
        }
        a.installed = Some(Installed {
            version: current_version().into(),
            commit: None,
            kind: kind.unwrap_or(InstallKind::Unknown),
            asset_name: String::new(),
            paths: vec![],
            executable: None,
            package_name: None,
            desktop_entry: None,
            installed_at: Utc::now(),
            sha256: None,
            // Not installed by Obtainit, so it never removes itself.
            manual: true,
            kept: vec![],
        });
    }
    first
}

pub fn cached() -> Option<Status> {
    STATUS.lock().unwrap().clone()
}

/// Look for a newer release of Obtainit.
pub fn check(h: &AppHandle) -> Status {
    let m = method();
    let global = state(h).store.lock().unwrap().settings.clone();
    let kind = kind_for(&m);
    let app = new_app(REPO_URL, SourceKind::Github, "Obtainit", app_settings(kind));
    let mut st = Status {
        current: current_version().into(),
        latest: None,
        available: false,
        method: m.clone(),
        can_install: false,
        asset: None,
        notes: String::new(),
        release_url: format!("{REPO_URL}/releases"),
        error: None,
        checked_at: Some(Utc::now()),
    };
    match resolve::resolve(&app, &global) {
        Ok(latest) => {
            st.available = lifter_core::version::is_newer(&latest.version, current_version());
            st.asset = latest
                .selected
                .as_ref()
                .and_then(|n| latest.assets.iter().find(|a| &a.name == n))
                .cloned();
            st.can_install = st.available && kind.is_some() && st.asset.is_some();
            st.latest = Some(latest.version);
            st.notes = latest.notes;
            st.release_url = latest.release_url;
        }
        Err(e) => {
            log::warn!("self-update: check failed: {e:#}");
            st.error = Some(format!("{e:#}"));
        }
    }
    log::info!(
        "self-update: running {} ({:?}), latest {:?}",
        st.current,
        st.method,
        st.latest
    );
    *STATUS.lock().unwrap() = Some(st.clone());
    let _ = h.emit("self-update", &st);
    st
}

/// Notify once per new version.
pub fn should_notify(st: &Status) -> bool {
    let Some(v) = st.latest.clone().filter(|_| st.available) else { return false };
    let mut n = NOTIFIED.lock().unwrap();
    if n.as_deref() == Some(v.as_str()) {
        return false;
    }
    *n = Some(v);
    true
}

/// Start a detached shell command that outlives this process.
fn detached(script: &str) -> Result<()> {
    log::info!("self-update: handing over to: {script}");
    if cfg!(windows) {
        system::command("powershell")
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-WindowStyle", "Hidden", "-Command", script])
            .spawn()?;
    } else {
        std::process::Command::new("sh").args(["-c", script]).spawn()?;
    }
    Ok(())
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Download the new version, install it, and restart Obtainit.
pub fn apply(h: &AppHandle) -> Result<()> {
    apply_as(h, PROGRESS_ID)
}

/// The same, reporting progress for this app id.
pub fn apply_as(h: &AppHandle, progress_id: &str) -> Result<()> {
    let st = match cached() {
        Some(s) if s.available => s,
        _ => check(h),
    };
    if !st.available {
        bail!("Obtainit is already up to date");
    }
    let asset = st.asset.clone().context("this release has no file for your system")?;
    let expected = asset.sha256.clone().context("this release has no published checksum; update aborted")?;
    if !st.can_install {
        bail!("this copy of Obtainit can't update itself ({:?} install); download the new version from the releases page", st.method);
    }

    let dir = store::downloads_dir().join("obtainit-self");
    std::fs::create_dir_all(&dir)?;
    let file = lifter_core::archive::join_file_name(&dir, &asset.name)?;
    let mut last = 0u64;
    let dl = lifter_core::http::download_to(
        &asset.url,
        &lifter_core::http::RequestOptions::browser(),
        &file,
        &mut |r, t| {
            if r == 0 || r - last >= 256 * 1024 || t == Some(r) {
                last = r;
                progress(h, progress_id, "downloading", r, t, None);
            }
        },
    )?;
    if !expected.eq_ignore_ascii_case(&dl.sha256) {
        let _ = std::fs::remove_file(&file);
        bail!("checksum mismatch for {} — update aborted", asset.name);
    }
    log::info!("self-update: sha256 verified");
    progress(h, progress_id, "installing", 0, None, None);

    // Come back the way we were: hidden in the tray, or with a window.
    let hidden = h
        .get_webview_window("main")
        .and_then(|w| w.is_visible().ok())
        .map(|v| !v)
        .unwrap_or(false);
    let flag = if hidden { " --hidden" } else { "" };
    let path = file.to_string_lossy().into_owned();

    match st.method {
        Method::AppImage => {
            let target = PathBuf::from(std::env::var_os("APPIMAGE").context("APPIMAGE not set")?);
            let tmp = target.with_extension("obtainit-new");
            std::fs::copy(&file, &tmp)?;
            lifter_core::archive::set_executable(&tmp)?;
            lifter_core::archive::replace_file(&tmp, &target)?;
            detached(&format!("sleep 1; exec {}{flag}", sh_quote(&target.to_string_lossy())))?;
        }
        Method::Deb => {
            if system::has("apt-get") {
                system::run_privileged("apt-get", &["install", "-y", "--allow-downgrades", &path])?;
            } else {
                system::run_privileged("dpkg", &["-i", &path])?;
            }
            detached(&format!("sleep 1; exec {}{flag}", sh_quote(&exe().to_string_lossy())))?;
        }
        Method::Rpm => {
            if system::has("dnf") {
                system::run_privileged("dnf", &["install", "-y", &path])?;
            } else if system::has("zypper") {
                system::run_privileged("zypper", &["--non-interactive", "install", "--allow-unsigned-rpm", &path])?;
            } else {
                system::run_privileged("rpm", &["-Uvh", &path])?;
            }
            detached(&format!("sleep 1; exec {}{flag}", sh_quote(&exe().to_string_lossy())))?;
        }
        Method::App => {
            let target = bundle(&exe()).context("can't tell where Obtainit is installed")?;
            crate::install::macos::update_self(&file, &target)?;
            let args = if hidden { " --args --hidden" } else { "" };
            detached(&format!("sleep 1; exec open -n {}{args}", sh_quote(&target.to_string_lossy())))?;
        }
        Method::Nsis | Method::Msi => {
            // The installer needs Obtainit closed: wait for us to exit,
            // install silently, then start the new version.
            let exe = exe().to_string_lossy().into_owned();
            let install = if st.method == Method::Nsis {
                format!("Start-Process -Wait -FilePath {} -ArgumentList '/S'", system::ps_quote(&path))
            } else {
                format!(
                    "Start-Process -Wait -FilePath msiexec -ArgumentList '/i',{},'/passive','/norestart'",
                    system::ps_quote(&path)
                )
            };
            let relaunch = if hidden {
                format!("Start-Process -FilePath {} -ArgumentList '--hidden'", system::ps_quote(&exe))
            } else {
                format!("Start-Process -FilePath {}", system::ps_quote(&exe))
            };
            detached(&format!(
                "Wait-Process -Id {} -ErrorAction SilentlyContinue; Start-Sleep -Seconds 1; {install}; {relaunch}",
                std::process::id()
            ))?;
        }
        Method::Portable | Method::Dev => unreachable!(),
    }
    log::info!("self-update: installed {}, restarting", st.latest.unwrap_or_default());
    h.exit(0);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{RawAsset, Release};

    #[test]
    fn lists_itself_once_at_the_running_version() {
        let (mut apps, mut listed) = (vec![], false);
        assert!(list_in(&mut apps, &mut listed, Some(InstallKind::Rpm)));
        assert!(is_self(&apps[0]) && apps[0].settings.install_kind == "rpm");
        assert!(!crate::ops::auto_updatable(&apps[0]));

        // After an update, the next start shows the new version.
        apps[0].installed.as_mut().unwrap().version = "0.0.1".into();
        assert!(!list_in(&mut apps, &mut listed, Some(InstallKind::Rpm)));
        assert_eq!((apps.len(), apps[0].installed.as_ref().unwrap().version.as_str()), (1, current_version()));

        // Removed stays removed; added by hand isn't doubled.
        apps.clear();
        list_in(&mut apps, &mut listed, None);
        assert!(apps.is_empty());
        apps.push(new_app("https://github.com/aquaoctet/obtainit/", SourceKind::Github, "Mine", Default::default()));
        list_in(&mut apps, &mut false, None);
        assert!(apps.len() == 1 && apps[0].installed.is_some());
        assert!(!is_self(&new_app("https://github.com/x/Obtainit", SourceKind::Github, "x", Default::default())));
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn finds_itself_after_being_replaced() {
        for p in ["/usr/bin/obtainit (deleted)", "/usr/bin/obtainit"] {
            assert_eq!(installed_path(p.into()), PathBuf::from("/usr/bin/obtainit"));
        }
    }

    #[test]
    fn finds_the_mac_app_it_runs_from() {
        let at = |p: &str| bundle(std::path::Path::new(p));
        assert_eq!(at("/Applications/Obtainit.app/Contents/MacOS/obtainit"), Some("/Applications/Obtainit.app".into()));
        assert_eq!(at("/private/var/folders/x/T/AppTranslocation/1/d/Obtainit.app/Contents/MacOS/obtainit"), None);
        assert_eq!(at("/Volumes/Obtainit/Obtainit.app/Contents/MacOS/obtainit"), None);
        assert_eq!(at("/usr/local/bin/obtainit"), None);
    }

    #[test]
    fn each_system_picks_its_own_release_file() {
        let names = ["Obtainit-0.3.0-1.x86_64.rpm", "Obtainit_0.3.0_amd64.AppImage", "Obtainit_0.3.0_amd64.deb", "Obtainit_0.3.0_aarch64.dmg"];
        let release = Release { assets: names.map(|n| RawAsset { name: n.into(), ..Default::default() }).into(), ..Default::default() };
        let (kind, want) = if cfg!(target_os = "macos") { (InstallKind::Dmg, names[3]) } else { (InstallKind::AppImage, names[1]) };
        let ranked = resolve::rank_assets(&release, &app_settings(Some(kind)), &Default::default()).unwrap();
        let fits: Vec<_> = ranked.iter().filter(|a| a.compatible).map(|a| a.name.as_str()).collect();
        assert_eq!(fits, [want]);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn build_tools_are_never_taken_for_obtainit() {
        let asset = |n: &str| RawAsset { name: n.into(), ..Default::default() };
        let release = Release {
            assets: vec![asset("linuxdeploy-07333c6-x86_64.AppImage"), asset("Obtainit_0.2.0_amd64.AppImage")],
            ..Default::default()
        };
        let s = AppSettings { install_kind: "appimage".into(), asset_filter: ASSET_FILTER.into(), ..Default::default() };
        let ranked = resolve::rank_assets(&release, &s, &Default::default()).unwrap();
        assert!(ranked[0].compatible && ranked[0].name.starts_with("Obtainit"), "picked {}", ranked[0].name);
    }
}
