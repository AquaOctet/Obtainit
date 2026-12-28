//! macOS installs: `.app` bundles from disk images and archives.
//!
//! Every bundle's code signature is checked before it replaces anything. A
//! first install is marked as downloaded, so macOS runs its own check
//! (Gatekeeper) when the app is first opened, as it does for a browser's
//! downloads.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use lifter_core::archive::{self, ArchiveKind, Entry};

use super::existing::squash;
use super::{base_name, slug, Ctx, Outcome};
use crate::system::{self, run};

/// Is this an installed Mac app?
pub fn is_bundle(p: &Path) -> bool {
    cfg!(target_os = "macos") && has_app_name(p) && p.join("Contents").is_dir()
}

fn has_app_name(p: &Path) -> bool {
    p.extension().is_some_and(|x| x.eq_ignore_ascii_case("app"))
}

pub fn open(app: &Path) -> Result<()> {
    run("open", &[&app.to_string_lossy()]).map(|_| ())
}

/// Install the app inside a `.dmg`.
pub fn dmg(ctx: &Ctx) -> Result<Outcome> {
    install(ctx, |staging| copy_from_image(ctx.file, staging, &[squash(&ctx.app.name), squash(&base_name(ctx.app))]))
}

/// Install the app at `bundle` (see `bundle_in`) inside an archive.
pub fn archive(ctx: &Ctx, kind: ArchiveKind, bundle: &Path) -> Result<Outcome> {
    install(ctx, |staging| {
        let out = staging.join("unpacked");
        archive::extract_all(ctx.file, kind, &out, &[])?;
        // A lone top-level folder, maybe the app itself, was unwrapped.
        let inner: PathBuf = bundle.components().skip(1).collect();
        let from = [out.join(bundle), out.join(inner)]
            .into_iter()
            .find(|p| p.join("Contents").is_dir())
            .context("the app in this archive is incomplete")?;
        let to = staging.join(bundle.file_name().unwrap_or_default());
        std::fs::rename(from, &to)?;
        Ok(to)
    })
}

/// The one app an archive holds, at its top or one folder down.
pub fn bundle_in(entries: &[Entry]) -> Option<PathBuf> {
    let mut found: Vec<PathBuf> = vec![];
    for e in entries {
        let path: PathBuf = Path::new(&e.path).components().filter(|c| !matches!(c, std::path::Component::CurDir)).collect();
        if path.starts_with("__MACOSX") {
            continue;
        }
        let top = path.ancestors().filter(|p| has_app_name(p)).last();
        // A plain file can be called "x.app" too.
        if let Some(app) = top.filter(|p| p.components().count() <= 2 && (e.is_dir || *p != path)) {
            if !found.iter().any(|f| f == app) {
                found.push(app.to_path_buf());
            }
        }
    }
    if found.len() == 1 { found.pop() } else { None }
}

/// Let `stage` put the app into a folder next to its destination, then check
/// it and swap it in.
fn install(ctx: &Ctx, stage: impl FnOnce(&Path) -> Result<PathBuf>) -> Result<Outcome> {
    let dir = PathBuf::from(&ctx.settings.apps_dir);
    let previous = ctx.previous.filter(|p| !p.manual).and_then(|p| p.paths.first()).map(PathBuf::from);
    let dest = in_staging(&dir, &slug(&ctx.app.name), |staging| {
        let staged = stage(staging)?;
        let dest = dir.join(staged.file_name().unwrap_or_default());
        ctx.may_write(&dest)?;
        if let Some(old) = previous.as_deref().filter(|p| is_bundle(p)) {
            if system::runs_from(old) {
                bail!("{} is running; quit it and try again", ctx.app.name);
            }
            check_same_team(old, &staged)?;
        }
        place(&staged, &dest)?;
        Ok(dest)
    })?;
    Ok(Outcome { paths: vec![dest.to_string_lossy().into_owned()], ..Default::default() })
}

/// Replace the running copy of Obtainit with the one in `image`.
pub fn update_self(image: &Path, bundle: &Path) -> Result<()> {
    let dir = bundle.parent().context("Obtainit has no folder")?;
    in_staging(dir, "obtainit-self", |staging| {
        let staged = copy_from_image(image, staging, &["obtainit".into()])?;
        check_same_team(bundle, &staged)?;
        place(&staged, bundle)
    })
}

fn in_staging<T>(dir: &Path, name: &str, f: impl FnOnce(&Path) -> Result<T>) -> Result<T> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let staging = dir.join(format!(".{name}.obtainit-staging"));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir(&staging).with_context(|| format!("can't write to {}", dir.display()))?;
    let res = f(&staging);
    let _ = std::fs::remove_dir_all(&staging);
    res
}

/// Check the signature of `staged` and move it to `dest`.
fn place(staged: &Path, dest: &Path) -> Result<()> {
    verify(staged)?;
    if dest.symlink_metadata().is_err() {
        mark_downloaded(staged)?;
        return std::fs::rename(staged, dest).with_context(|| format!("moving the app to {}", dest.display()));
    }
    let backup = staged.with_extension("previous");
    std::fs::rename(dest, &backup).with_context(|| format!("moving old {} aside", dest.display()))?;
    if let Err(e) = std::fs::rename(staged, dest) {
        let _ = std::fs::rename(&backup, dest);
        return Err(e).context("moving the new version into place");
    }
    Ok(())
}

/// Copy the app out of a disk image.
fn copy_from_image(image: &Path, staging: &Path, names: &[String]) -> Result<PathBuf> {
    let mount = staging.join("image");
    std::fs::create_dir(&mount)?;
    let (img, at) = (image.to_string_lossy(), mount.to_string_lossy());
    run("hdiutil", &["attach", "-readonly", "-nobrowse", "-noautoopen", "-mountpoint", &at, &img])
        .context("couldn't open the disk image (if it asks you to accept a licence, install it by hand)")?;
    let res = (|| {
        let from = pick_app(&mount, names)?;
        let to = staging.join(from.file_name().unwrap_or_default());
        run("ditto", &[&from.to_string_lossy(), &to.to_string_lossy()])?;
        Ok(to)
    })();
    // Spotlight may still be looking at it.
    let detached = (0..5).any(|i| {
        std::thread::sleep(Duration::from_millis(300 * i));
        run("hdiutil", &["detach", &at]).is_ok()
    });
    if !detached {
        run("hdiutil", &["detach", "-force", &at]).context("couldn't close the disk image")?;
    }
    std::fs::remove_dir(&mount)?;
    res
}

/// The app at the top of a disk image. Links don't count: most images have
/// one to the Applications folder.
fn pick_app(dir: &Path, names: &[String]) -> Result<PathBuf> {
    let mut apps: Vec<PathBuf> = std::fs::read_dir(dir)?
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .filter(|p| has_app_name(p))
        .collect();
    if apps.len() > 1 {
        apps.retain(|p| names.contains(&squash(&p.file_stem().unwrap_or_default().to_string_lossy())));
    }
    match apps.len() {
        1 => Ok(apps.remove(0)),
        _ => bail!("found no single app in this disk image; it may hold a .pkg installer, which Obtainit doesn't run"),
    }
}

/// Require an intact signature. Apps with no signature at all pass: macOS
/// itself asks about those when they are first opened.
fn verify(app: &Path) -> Result<()> {
    let out = system::command("codesign").args(["--verify", "--deep", "--strict"]).arg(app).output().context("could not start codesign")?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    if err.contains("not signed at all") && !err.contains("In subcomponent") {
        log::warn!("{} is not signed", app.display());
        return Ok(());
    }
    bail!("the app's code signature is damaged or incomplete, so it was not installed: {}", lifter_core::http::one_line(&err))
}

/// The Apple developer team that signed the app, if it was signed with a
/// certificate from Apple.
fn team(app: &Path) -> Option<String> {
    let apple = system::command("codesign").args(["--verify", "-R=anchor apple generic"]).arg(app).output().ok()?;
    if !apple.status.success() {
        return None;
    }
    let out = system::command("codesign").arg("-dv").arg(app).output().ok()?;
    team_of(&String::from_utf8_lossy(&out.stderr))
}

fn team_of(codesign: &str) -> Option<String> {
    codesign.lines().find_map(|l| l.strip_prefix("TeamIdentifier=")).filter(|t| *t != "not set").map(String::from)
}

/// An update must come from the developer who signed the installed copy.
fn check_same_team(old: &Path, new: &Path) -> Result<()> {
    let Some(before) = team(old) else { return Ok(()) };
    let now = team(new);
    if now.as_ref() != Some(&before) {
        bail!(
            "the installed copy was signed by developer {before}, but the new one by {}; update it by hand if you trust that",
            now.as_deref().unwrap_or("nobody Apple knows")
        );
    }
    Ok(())
}

/// Mark as downloaded. The flags are "downloaded, not opened yet" (0x81) and
/// "run it from where it is" (0x100); without the second, macOS runs the app
/// from a temporary read-only copy.
fn mark_downloaded(app: &Path) -> Result<()> {
    let value = format!("0181;{:x};Obtainit;", chrono::Utc::now().timestamp());
    run("xattr", &["-r", "-w", "com.apple.quarantine", &value, &app.to_string_lossy()]).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(paths: &[&str]) -> Vec<Entry> {
        paths
            .iter()
            .map(|p| Entry { path: p.to_string(), size: 1, is_dir: p.ends_with('/'), executable: false, mode_known: true })
            .collect()
    }

    #[test]
    fn finds_the_app_in_an_archive() {
        let one = |p: &[&str]| bundle_in(&entries(p)).map(|p| p.to_string_lossy().into_owned());
        assert_eq!(one(&["My Tool.app/", "My Tool.app/Contents/Info.plist", "__MACOSX/My Tool.app/._x"]).unwrap(), "My Tool.app");
        assert_eq!(one(&["./tool/Tool.app/Contents/Info.plist", "tool/README"]).unwrap(), "tool/Tool.app");
        // Helpers inside an app don't count as a second one.
        assert_eq!(one(&["A.app/Contents/Frameworks/Helper.app/Contents/x"]).unwrap(), "A.app");
        assert_eq!(one(&["A.app/Contents/x", "B.app/Contents/x"]), None);
        assert_eq!(one(&["bin/tool", "config.app"]), None);
    }

    #[test]
    fn reads_the_signing_team() {
        assert_eq!(team_of("Identifier=x\nTeamIdentifier=AB12CD34EF\nSealed").as_deref(), Some("AB12CD34EF"));
        assert_eq!(team_of("Signature=adhoc\nTeamIdentifier=not set\n"), None);
    }
}

/// These build, sign and install real apps, so they only run on a Mac.
#[cfg(all(test, target_os = "macos"))]
mod mac_tests {
    use super::*;
    use crate::import_export::new_app;
    use crate::model::{App, AppSettings, Asset, InstallKind, Installed, Settings, SourceKind};

    fn sh(cmd: &str, dir: &Path) {
        let out = std::process::Command::new("sh").args(["-ec", cmd]).current_dir(dir).output().unwrap();
        assert!(out.status.success(), "{cmd}: {}", String::from_utf8_lossy(&out.stderr));
    }

    struct Fixture {
        dir: tempfile::TempDir,
        settings: Settings,
        app: App,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let settings = Settings { apps_dir: dir.path().join("Apps").to_string_lossy().into_owned(), ..Default::default() };
            let app = new_app("https://github.com/a/tool", SourceKind::Github, "Tool", AppSettings::default());
            Fixture { dir, settings, app }
        }

        /// A signed "Tool.app" whose data file says `version`; `after` runs
        /// once it is signed.
        fn build(&self, version: &str, after: &str) -> PathBuf {
            let d = self.dir.path().join(version);
            std::fs::create_dir_all(d.join("img/Tool.app/Contents/MacOS")).unwrap();
            std::fs::create_dir_all(d.join("img/Tool.app/Contents/Resources")).unwrap();
            let c = d.join("img/Tool.app/Contents");
            std::fs::write(c.join("Resources/data"), version).unwrap();
            std::fs::write(
                c.join("Info.plist"),
                "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>CFBundleExecutable</key><string>tool</string><key>CFBundleIdentifier</key><string>test.obtainit.tool</string><key>CFBundlePackageType</key><string>APPL</string></dict></plist>",
            )
            .unwrap();
            std::fs::write(d.join("tool.c"), "#include <unistd.h>\nint main(void){sleep(30);return 0;}").unwrap();
            sh("ln -s data img/Tool.app/Contents/Resources/link; cc -o img/Tool.app/Contents/MacOS/tool tool.c; codesign --force --sign - img/Tool.app; ln -s /Applications img/Applications", &d);
            sh(after, &d);
            d
        }

        fn dmg(&self, version: &str, after: &str) -> PathBuf {
            let d = self.build(version, after);
            sh("hdiutil create -quiet -volname Tool -srcfolder img -format UDZO tool.dmg", &d);
            d.join("tool.dmg")
        }

        fn install(&self, file: &Path, previous: Option<&Installed>) -> Result<Installed> {
            let name = file.file_name().unwrap().to_string_lossy().into_owned();
            let kind = crate::resolve::detect_kind(&name, &self.app.settings);
            let asset = Asset { name, url: String::new(), api_url: None, size: 0, sha256: None, updated_at: None, kind, score: 1, compatible: true };
            crate::install::install(&Ctx { app: &self.app, asset: &asset, file, settings: &self.settings, icon: None, previous, unattended: false })
        }
    }

    fn version(i: &Installed) -> String {
        std::fs::read_to_string(Path::new(&i.paths[0]).join("Contents/Resources/data")).unwrap()
    }

    fn marked(i: &Installed) -> bool {
        system::run_stdout("xattr", &["-p", "com.apple.quarantine", &i.paths[0]]).is_some()
    }

    #[test]
    fn installs_updates_and_removes_from_disk_images() {
        let f = Fixture::new();
        let first = f.install(&f.dmg("1", ""), None).unwrap();
        assert!(first.kind == InstallKind::Dmg && first.paths[0].ends_with("/Apps/Tool.app"), "{first:?}");
        assert!(version(&first) == "1" && marked(&first) && crate::install::launchable(&f.app, &first));

        // Not over somebody else's copy.
        let two = f.dmg("2", "");
        assert!(f.install(&two, None).unwrap_err().to_string().contains("already exists"));
        let second = f.install(&two, Some(&first)).unwrap();
        assert!(version(&second) == "2" && !marked(&second));

        // Changed after signing: refused, and the old copy stays.
        let bad = f.dmg("3", "echo evil > img/Tool.app/Contents/Resources/data");
        assert!(f.install(&bad, Some(&second)).unwrap_err().to_string().contains("signature"));
        assert_eq!(version(&second), "2");

        // Not while it runs.
        let mut run = std::process::Command::new(Path::new(&second.paths[0]).join("Contents/MacOS/tool")).spawn().unwrap();
        std::thread::sleep(Duration::from_millis(500));
        let res = f.install(&two, Some(&second));
        run.kill().unwrap();
        run.wait().unwrap();
        assert!(res.unwrap_err().to_string().contains("is running"));

        crate::install::uninstall(&f.app, &second, &f.settings).unwrap();
        let left: Vec<_> = std::fs::read_dir(&f.settings.apps_dir).unwrap().flatten().map(|e| e.path()).collect();
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn installs_from_archives() {
        let f = Fixture::new();
        let d = f.build("1", "ditto -c -k --keepParent img/Tool.app tool-macos.zip");
        let first = f.install(&d.join("tool-macos.zip"), None).unwrap();
        assert!(first.kind == InstallKind::Archive && first.paths[0].ends_with("/Apps/Tool.app") && version(&first) == "1");

        let d = f.build("2", "COPYFILE_DISABLE=1 tar -czf tool-macos.tar.gz -C img Tool.app");
        let second = f.install(&d.join("tool-macos.tar.gz"), Some(&first)).unwrap();
        assert_eq!((version(&second).as_str(), &second.paths), ("2", &first.paths));
    }

    #[test]
    fn replaces_itself_in_place() {
        let f = Fixture::new();
        let one = f.build("1", "");
        let bundle = one.join("img/Tool.app");
        update_self(&f.dmg("2", ""), &bundle).unwrap();
        assert_eq!(std::fs::read_to_string(bundle.join("Contents/Resources/data")).unwrap(), "2");
    }
}
