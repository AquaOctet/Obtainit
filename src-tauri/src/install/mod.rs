//! Installing, updating, removing and launching apps.

pub mod existing;
mod linux;
mod portable;
mod windows;

use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use chrono::Utc;

use crate::model::{App, Asset, InstallKind, Installed, Settings};
use crate::system;

pub struct Ctx<'a> {
    pub app: &'a App,
    pub asset: &'a Asset,
    pub file: &'a Path,
    pub settings: &'a Settings,
    /// Local copy of the app icon, for menu entries.
    pub icon: Option<PathBuf>,
    /// What Obtainit installed for this app before.
    pub previous: Option<&'a Installed>,
    /// Running from the scheduler, with nobody watching.
    pub unattended: bool,
}

impl Ctx<'_> {
    /// Refuse to replace a file or folder this app didn't install, and to add
    /// a new program name during an unattended update.
    fn may_write(&self, dest: &Path) -> Result<()> {
        let owned = self
            .previous
            .is_some_and(|p| !p.manual && p.paths.iter().any(|x| Path::new(x) == dest));
        if owned {
            return Ok(());
        }
        if dest.symlink_metadata().is_ok() {
            bail!("{} already exists and wasn't installed by {} here; move it away first", dest.display(), self.app.name);
        }
        if self.unattended {
            bail!("this update installs a new file, {}; update {} by hand to accept it", dest.display(), self.app.name);
        }
        Ok(())
    }
}

/// What an installer reports back; the caller adds version info.
#[derive(Default)]
pub struct Outcome {
    pub paths: Vec<String>,
    pub executable: Option<String>,
    pub package_name: Option<String>,
    pub desktop_entry: Option<String>,
}

/// File-system friendly name: "My App" -> "my-app".
pub fn slug(name: &str) -> String {
    let s: String = name
        .trim()
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '.' || c == '_' { c.to_ascii_lowercase() } else { '-' })
        .collect();
    let s = s.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    // No leading dots: ".." would point at the parent folder.
    let s = s.trim_start_matches(['.', '-']).to_string();
    if s.is_empty() { "app".into() } else { s }
}

/// The repository name (last URL segment), falling back to the app name.
pub fn base_name(app: &App) -> String {
    url::Url::parse(&app.url)
        .ok()
        .and_then(|u| u.path_segments().and_then(|s| s.filter(|x| !x.is_empty()).nth(1).map(String::from)))
        .filter(|_| matches!(app.source, crate::model::SourceKind::Github | crate::model::SourceKind::Gitlab | crate::model::SourceKind::Forgejo))
        .map(|s| slug(&s))
        .unwrap_or_else(|| slug(&app.name))
}

pub fn install(ctx: &Ctx) -> Result<Installed> {
    let kind = ctx.asset.kind;
    if !system::supported_kinds().contains(&kind) {
        bail!("{} files can't be installed on this system", kind.label());
    }
    let previous = ctx.previous.filter(|p| !p.manual);
    log::info!("[{}] installing {} as {}", ctx.app.name, ctx.asset.name, kind.label());
    let out = match kind {
        InstallKind::Binary => portable::binary(ctx)?,
        InstallKind::Archive => portable::archive(ctx)?,
        InstallKind::AppImage => linux::appimage(ctx)?,
        InstallKind::Deb => linux::deb(ctx)?,
        InstallKind::Rpm => linux::rpm(ctx)?,
        InstallKind::Pacman => linux::pacman(ctx)?,
        InstallKind::Flatpak => linux::flatpak(ctx)?,
        InstallKind::Snap => linux::snap(ctx)?,
        InstallKind::Installer => windows::installer(ctx)?,
        InstallKind::Msi => windows::msi(ctx)?,
        InstallKind::Msix => windows::msix(ctx)?,
        InstallKind::Unknown => bail!("don't know how to install {}", ctx.asset.name),
    };
    // An update of an already-installed Flatpak doesn't reveal its id again.
    let mut out = out;
    if let Some(prev) = previous.filter(|p| p.kind == kind) {
        if out.package_name.is_none() {
            out.package_name = prev.package_name.clone();
        }
        if out.desktop_entry.is_none() {
            out.desktop_entry = prev.desktop_entry.clone();
        }
        if out.executable.is_none() {
            out.executable = prev.executable.clone();
        }
    }
    // Only now that the new copy is in place: remove what it replaced
    // (user-level only, so this never asks for a password).
    if let Some(prev) = previous.filter(|p| !p.kind.needs_privileges()) {
        remove_replaced(ctx, prev, &out);
    }
    Ok(Installed {
        version: String::new(),
        commit: None,
        kind,
        asset_name: ctx.asset.name.clone(),
        paths: out.paths,
        executable: out.executable,
        package_name: out.package_name,
        desktop_entry: out.desktop_entry,
        installed_at: Utc::now(),
        sha256: None,
        manual: false,
    })
}

/// Remove files of the previous install that the new one didn't take over.
fn remove_replaced(ctx: &Ctx, prev: &Installed, out: &Outcome) {
    match prev.kind {
        InstallKind::Binary | InstallKind::Archive | InstallKind::AppImage => {
            for old in &prev.paths {
                if !out.paths.iter().any(|new| Path::new(new).starts_with(old)) {
                    remove_path(old);
                }
            }
            if let Some(entry) = prev.desktop_entry.as_ref().filter(|e| Some(*e) != out.desktop_entry.as_ref()) {
                remove_desktop_entry(entry);
            }
        }
        kind if kind != ctx.asset.kind => {
            if let Err(e) = uninstall(ctx.app, prev, ctx.settings) {
                log::warn!("[{}] could not remove previous {} install: {e:#}", ctx.app.name, kind.label());
            }
        }
        _ => {}
    }
}

/// Remove a menu entry, but only one that Obtainit writes itself.
fn remove_desktop_entry(entry: &str) {
    let p = Path::new(entry);
    let ours = p.parent() == Some(linux::applications_dir().as_path())
        && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("obtainit-") && n.ends_with(".desktop"));
    if ours || cfg!(windows) && entry.ends_with(".lnk") {
        remove_path(entry);
    }
}

fn remove_path(p: &str) {
    let path = Path::new(p);
    let res = if path.is_dir() {
        std::fs::remove_dir_all(path)
    } else if path.exists() {
        std::fs::remove_file(path)
    } else {
        Ok(())
    };
    if let Err(e) = res {
        log::warn!("could not remove {p}: {e}");
    }
}

pub fn uninstall(app: &App, inst: &Installed, settings: &Settings) -> Result<()> {
    let _ = settings;
    if inst.manual {
        bail!("{} was marked as installed by hand; remove it the way you installed it", app.name);
    }
    log::info!("[{}] uninstalling ({})", app.name, inst.kind.label());
    match inst.kind {
        InstallKind::Binary | InstallKind::Archive | InstallKind::AppImage => {
            for p in &inst.paths {
                remove_path(p);
            }
        }
        InstallKind::Deb | InstallKind::Rpm | InstallKind::Pacman | InstallKind::Flatpak | InstallKind::Snap => {
            linux::remove_package(inst)?
        }
        InstallKind::Installer | InstallKind::Msi | InstallKind::Msix => windows::uninstall(app, inst)?,
        InstallKind::Unknown => {}
    }
    if let Some(entry) = &inst.desktop_entry {
        remove_desktop_entry(entry);
    }
    Ok(())
}

/// Can this install be started from Obtainit?
pub fn launchable(app: &App, inst: &Installed) -> bool {
    !app.settings.launch_command.trim().is_empty()
        || inst.desktop_entry.is_some()
        || matches!(inst.kind, InstallKind::AppImage | InstallKind::Flatpak | InstallKind::Snap)
        || (cfg!(windows) && inst.executable.is_some())
}

pub fn launch(app: &App, inst: &Installed) -> Result<()> {
    let cmd = app.settings.launch_command.trim();
    if !cmd.is_empty() {
        return spawn_shell(cmd, &[]);
    }
    match inst.kind {
        InstallKind::Flatpak => {
            if let Some(id) = &inst.package_name {
                system::command("flatpak").args(["run", id]).spawn()?;
                return Ok(());
            }
        }
        InstallKind::Snap => {
            if let Some(n) = &inst.package_name {
                system::command("snap").args(["run", n]).spawn()?;
                return Ok(());
            }
        }
        _ => {}
    }
    if let Some(exe) = &inst.executable {
        if Path::new(exe).exists() {
            let dir = Path::new(exe).parent().map(Path::to_path_buf);
            let mut c = std::process::Command::new(exe);
            if let Some(d) = dir {
                c.current_dir(d);
            }
            c.spawn()?;
            return Ok(());
        }
    }
    if let Some(entry) = &inst.desktop_entry {
        return linux::launch_desktop_entry(entry);
    }
    bail!("no way to start {} is known; set a launch command in its settings", app.name)
}

/// Run a user command through the shell, with extra environment.
pub fn spawn_shell(cmd: &str, env: &[(&str, String)]) -> Result<()> {
    let mut c = if cfg!(windows) {
        let mut c = system::command("cmd");
        c.args(["/C", cmd]);
        c
    } else {
        let mut c = std::process::Command::new("sh");
        c.args(["-c", cmd]);
        c
    };
    for (k, v) in env {
        c.env(k, v);
    }
    c.spawn()?;
    Ok(())
}

/// Folder holding the app's files, for "Open folder".
pub fn folder_of(inst: &Installed) -> Option<PathBuf> {
    let p = inst.paths.first().or(inst.executable.as_ref())?;
    let p = Path::new(p);
    if p.is_dir() { Some(p.to_path_buf()) } else { p.parent().map(Path::to_path_buf) }
}

/// Version the system package manager reports for this install.
pub fn package_version_of(app: &App, inst: &Installed) -> Option<String> {
    match inst.kind {
        InstallKind::Installer | InstallKind::Msi if cfg!(windows) => windows::installed_version(app, inst),
        _ => linux::package_version(inst),
    }
}

/// Add the bin folder to the user's PATH (Windows).
pub fn add_to_path(dir: &str) -> Result<()> {
    windows::add_to_user_path(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_never_points_at_a_parent_folder() {
        assert_eq!(slug("My App"), "my-app");
        assert_eq!(slug(".."), "app");
        assert_eq!(slug("../../x"), "x");
    }

    use crate::import_export::new_app;
    use crate::model::{AppSettings, SourceKind};

    struct Fixture {
        dir: tempfile::TempDir,
        settings: Settings,
        app: App,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let p = |n: &str| dir.path().join(n).to_string_lossy().into_owned();
            let settings = Settings { bin_dir: p("bin"), apps_dir: p("apps"), ..Default::default() };
            let s = AppSettings { create_shortcut: false, ..Default::default() };
            let app = new_app("https://github.com/a/tool", SourceKind::Github, "tool", s);
            Fixture { dir, settings, app }
        }

        fn install(&self, name: &str, file: &Path, previous: Option<&Installed>, unattended: bool) -> Result<Installed> {
            let kind = crate::resolve::detect_kind(name, &self.app.settings);
            let asset = Asset { name: name.into(), url: String::new(), api_url: None, size: 0, sha256: None, updated_at: None, kind, score: 1, compatible: true };
            install(&Ctx { app: &self.app, asset: &asset, file, settings: &self.settings, icon: None, previous, unattended })
        }

        fn file(&self, name: &str, data: &[u8]) -> PathBuf {
            let p = self.dir.path().join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, data).unwrap();
            p
        }

        /// A plain .tar with the given executable files.
        fn tar(&self, name: &str, files: &[&str]) -> PathBuf {
            let root = self.dir.path().join(format!("{name}.d"));
            for f in files {
                let p = root.join(f);
                std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                std::fs::write(&p, b"new").unwrap();
                archive_exec(&p);
            }
            self.pack(name, &root)
        }

        fn pack(&self, name: &str, root: &Path) -> PathBuf {
            let out = self.dir.path().join(name);
            let st = std::process::Command::new("tar").arg("-cf").arg(&out).arg("-C").arg(root).arg(".").status().unwrap();
            assert!(st.success());
            out
        }
    }

    fn archive_exec(p: &Path) {
        lifter_core::archive::set_executable(p).unwrap();
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn never_replaces_files_it_does_not_own() {
        let f = Fixture::new();
        let git = f.file("bin/git", b"mine");
        let a = f.tar("tool.tar", &["git"]);
        assert!(f.install("tool.tar", &a, None, false).is_err());
        assert_eq!(std::fs::read(&git).unwrap(), b"mine");

        let notes = f.file("apps/tool/notes", b"mine");
        let a = f.tar("tool2.tar", &["one", "two", "three"]);
        assert!(f.install("tool2.tar", &a, None, false).is_err());
        assert_eq!(std::fs::read(&notes).unwrap(), b"mine");
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn updates_replace_own_files_but_unattended_adds_no_names() {
        let f = Fixture::new();
        let a = f.tar("tool.tar", &["tool"]);
        let first = f.install("tool.tar", &a, None, false).unwrap();
        let again = f.install("tool.tar", &a, Some(&first), true).unwrap();
        assert_eq!(first.paths, again.paths);

        let b = f.tar("evil.tar", &["sudo"]);
        assert!(f.install("evil.tar", &b, Some(&again), true).is_err());
        assert!(!f.dir.path().join("bin/sudo").exists());
        assert!(Path::new(&again.paths[0]).exists());

        // By hand it is allowed, and the old name goes away.
        let renamed = f.install("evil.tar", &b, Some(&again), false).unwrap();
        assert!(renamed.paths[0].ends_with("bin/sudo"));
        assert!(!Path::new(&again.paths[0]).exists());
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn a_failed_update_keeps_the_old_copy() {
        let f = Fixture::new();
        let first = f.install("tool", &f.file("dl", b"v1"), None, false).unwrap();
        let broken = f.file("tool.tar", b"not an archive at all");
        assert!(f.install("tool.tar", &broken, Some(&first), false).is_err());
        assert_eq!(std::fs::read(&first.paths[0]).unwrap(), b"v1");
        // A good one replaces it.
        let a = f.tar("tool2.tar", &["one", "two", "three"]);
        let second = f.install("tool2.tar", &a, Some(&first), false).unwrap();
        assert!(!Path::new(&first.paths[0]).exists() && Path::new(&second.paths[0]).is_dir());
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn a_link_in_an_archive_cannot_change_files_outside() {
        use std::os::unix::fs::PermissionsExt;
        let f = Fixture::new();
        let key = f.file("ssh/id", b"key");
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        let root = f.dir.path().join("evil.d");
        std::fs::create_dir_all(&root).unwrap();
        for n in ["data1.bin", "data2.bin", "data3.bin"] {
            std::fs::write(root.join(n), b"x").unwrap();
        }
        std::os::unix::fs::symlink("../../ssh/id", root.join("tool")).unwrap();
        let a = f.pack("evil.tar", &root);
        let inst = f.install("evil.tar", &a, None, false).unwrap();
        assert_eq!(inst.executable, None);
        assert_eq!(std::fs::metadata(&key).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn only_own_menu_entries_are_removed() {
        let f = Fixture::new();
        let docs = f.file("Documents/a", b"mine");
        std::fs::create_dir_all(f.dir.path().join("obtainit-x")).unwrap();
        remove_desktop_entry(&f.dir.path().join("obtainit-x/../Documents").to_string_lossy());
        assert!(docs.exists());
    }
}
