//! The GitHub command-line tool's login, read when needed and never saved.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};

/// Long enough for one round of checks, short enough to notice a new login.
const KEEP: Duration = Duration::from_secs(60);

static CACHE: Mutex<Option<(Instant, Result<String, String>)>> = Mutex::new(None);

/// Apps started from the menu often don't have these on their PATH.
fn find() -> Option<PathBuf> {
    which::which("gh").ok().or_else(|| {
        let home = dirs::home_dir().unwrap_or_default();
        [
            PathBuf::from("/home/linuxbrew/.linuxbrew/bin/gh"),
            home.join(".linuxbrew/bin/gh"),
            home.join(".local/bin/gh"),
            PathBuf::from("/opt/homebrew/bin/gh"),
            PathBuf::from("/usr/local/bin/gh"),
        ]
        .into_iter()
        .find(|p| p.is_file())
    })
}

fn read(program: &Path) -> Result<String> {
    // Not system::run: this output must never reach the log.
    let out = crate::system::command(&program.to_string_lossy())
        .args(["auth", "token", "--hostname", "github.com"])
        .output()
        .map_err(|e| anyhow!("could not start {}: {e}", program.display()))?;
    let token = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() || token.is_empty() || token.contains(char::is_whitespace) {
        bail!("GitHub CLI isn't signed in. Run \"gh auth login\" in a terminal");
    }
    Ok(token)
}

pub fn token() -> Result<String> {
    let mut cache = CACHE.lock().unwrap();
    if let Some((_, r)) = cache.as_ref().filter(|(at, _)| at.elapsed() < KEEP) {
        return r.clone().map_err(|e| anyhow!(e));
    }
    let r = find()
        .ok_or_else(|| anyhow!("GitHub CLI (gh) isn't installed"))
        .and_then(|p| read(&p));
    if let Err(e) = &r {
        log::warn!("{e:#}");
    }
    *cache = Some((Instant::now(), r.as_ref().map(Clone::clone).map_err(|e| e.to_string())));
    r
}

/// Read the login again now, for the Settings page.
pub fn recheck() -> Result<()> {
    *CACHE.lock().unwrap() = None;
    token().map(|_| ())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A test starting a program elsewhere can briefly hold our new script open.
    fn read_idle(p: &Path) -> Result<String> {
        loop {
            match read(p) {
                Err(e) if e.to_string().contains("os error 26") => std::thread::sleep(Duration::from_millis(5)),
                r => return r,
            }
        }
    }

    #[test]
    fn reads_the_login_or_says_what_to_do() {
        let d = tempfile::tempdir().unwrap();
        let fake = |name: &str, body: &str| {
            let p = d.path().join(name);
            std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        };
        let ok = fake("ok", r#"[ "$*" = "auth token --hostname github.com" ] && echo gho_abc"#);
        assert_eq!(read_idle(&ok).unwrap(), "gho_abc");
        for bad in [fake("out", "echo secret; exit 1"), fake("empty", "true"), fake("odd", "echo two words")] {
            let e = read_idle(&bad).unwrap_err().to_string();
            assert!(e.contains("gh auth login") && !e.contains("secret"), "{e}");
        }
        assert!(read(&d.path().join("missing")).is_err());
    }
}
