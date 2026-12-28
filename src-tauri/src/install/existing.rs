//! Finding apps that were installed some other way, through their entries in
//! the desktop's app menu.

use std::path::{Path, PathBuf};

use serde::Serialize;

use super::{base_name, macos};
use crate::model::App;
use crate::system::{has, run_stdout};

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Existing {
    pub name: String,
    /// The `.desktop` file, or the app itself on a Mac.
    pub entry: String,
    /// What it runs.
    pub command: String,
    /// Looks like the app in question.
    pub likely: bool,
    /// Known for apps from the system's package manager.
    pub version: Option<String>,
}

fn menu_dirs() -> Vec<PathBuf> {
    if cfg!(target_os = "macos") {
        return dirs::home_dir().map(|h| h.join("Applications")).into_iter().chain(["/Applications".into()]).collect();
    }
    let mut dirs: Vec<PathBuf> = dirs::data_dir().into_iter().collect();
    dirs.extend(dirs::data_dir().map(|d| d.join("flatpak/exports/share")));
    dirs.extend(["/var/lib/flatpak/exports/share", "/usr/local/share", "/usr/share"].map(PathBuf::from));
    dirs.into_iter().map(|d| d.join("applications")).collect()
}

/// Letters and digits only, so "Pedalboard 3" matches "pedalboard-3".
pub(super) fn squash(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

fn parse(path: &Path) -> Option<Existing> {
    if macos::is_bundle(path) {
        let entry = path.to_string_lossy().into_owned();
        return Some(Existing { name: path.file_stem()?.to_string_lossy().into_owned(), command: entry.clone(), entry, likely: false, version: None });
    }
    let text = std::fs::read_to_string(path).ok()?;
    // Only the first section describes the app; later ones are its actions.
    let main = text.split("\n[").next()?;
    let get = |k: &str| main.lines().find_map(|l| l.strip_prefix(k)?.trim_start().strip_prefix('=')).map(|v| v.trim().to_string());
    let hidden = |k| get(k).is_some_and(|v| v == "true");
    if get("Type")? != "Application" || hidden("NoDisplay") || hidden("Hidden") || get("X-Obtainit-Id").is_some() {
        return None;
    }
    Some(Existing { name: get("Name")?, entry: path.to_string_lossy().into_owned(), command: get("Exec")?, likely: false, version: None })
}

fn package_version(entry: &str) -> Option<String> {
    if macos::is_bundle(Path::new(entry)) {
        let info = Path::new(entry).join("Contents/Info.plist");
        return run_stdout("plutil", &["-extract", "CFBundleShortVersionString", "raw", &info.to_string_lossy()]).filter(|v| !v.is_empty());
    }
    if !entry.starts_with("/usr/share/") {
        return None;
    }
    if has("rpm") {
        return run_stdout("rpm", &["-qf", "--qf", "%{VERSION}", entry]).filter(|v| !v.contains(' '));
    }
    let owner = run_stdout("dpkg", &["-S", entry])?;
    run_stdout("dpkg-query", &["-W", "-f", "${Version}", owner.split(':').next()?])
}

fn find_in(dirs: &[PathBuf], app: &App) -> Vec<Existing> {
    let wanted = [squash(&app.name), squash(&base_name(app))];
    let mut out: Vec<Existing> = vec![];
    for dir in dirs {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = e.path();
            if path.extension().is_none_or(|x| x != "desktop") && !macos::is_bundle(&path) {
                continue;
            }
            // The first folder wins, as it does in the menu itself.
            if out.iter().any(|o| Path::new(&o.entry).file_name() == path.file_name()) {
                continue;
            }
            if let Some(mut found) = parse(&path) {
                let id = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                let names = [squash(&found.name), squash(id.rsplit('.').next().unwrap_or(&id))];
                found.likely = names.iter().any(|n| wanted.iter().any(|w| !w.is_empty() && (n == w || w.len() > 3 && n.contains(w.as_str()))));
                out.push(found);
            }
        }
    }
    out.sort_by_key(|e| (!e.likely, e.name.to_lowercase()));
    out
}

/// Every app in the menu, the likely matches for `app` first.
pub fn find(app: &App) -> Vec<Existing> {
    let mut out = find_in(&menu_dirs(), app);
    for e in out.iter_mut().filter(|e| e.likely) {
        e.version = package_version(&e.entry);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import_export::new_app;
    use crate::model::SourceKind;

    #[test]
    fn finds_an_app_by_its_menu_entry() {
        let d = tempfile::tempdir().unwrap();
        let (user, system) = (d.path().join("user"), d.path().join("system"));
        let write = |dir: &Path, file: &str, text: &str| {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join(file), format!("[Desktop Entry]\nType=Application\n{text}")).unwrap();
        };
        write(&user, "pedals.desktop", "Name=My Pedals 3\nExec=/home/me/run\n\n[Desktop Action x]\nName=Other\nExec=other\n");
        write(&system, "pedals.desktop", "Name=Shadowed\nExec=no\n");
        write(&system, "org.blender.Blender.desktop", "Name=3D editor\nExec=blender %f\n");
        write(&system, "a.desktop", "Name=Aardvark\nExec=a\n");
        write(&system, "hidden.desktop", "Name=My Pedals 3 helper\nExec=h\nNoDisplay=true\n");
        write(&user, "obtainit-x.desktop", "Name=My Pedals 3\nExec=x\nX-Obtainit-Id=1\n");
        let find = |url: &str, name: &str| find_in(&[user.clone(), system.clone()], &new_app(url, SourceKind::Github, name, Default::default()));

        let got = find("https://github.com/a/my-pedals-3", "whatever");
        let names: Vec<_> = got.iter().map(|e| (e.name.as_str(), e.likely)).collect();
        assert_eq!(names, [("My Pedals 3", true), ("3D editor", false), ("Aardvark", false)]);
        assert_eq!(got[0].command, "/home/me/run");
        assert!(find("https://github.com/blender/blender", "blender")[0].entry.ends_with("Blender.desktop"));
    }
}
