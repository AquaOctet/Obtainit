//! JSON persistence for apps and settings.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::model::{App, Settings};

pub fn config_dir() -> PathBuf {
    dirs::config_dir().unwrap_or_else(std::env::temp_dir).join("obtainit")
}

pub fn data_dir() -> PathBuf {
    dirs::data_dir().unwrap_or_else(std::env::temp_dir).join("obtainit")
}

pub fn downloads_dir() -> PathBuf {
    dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("obtainit").join("downloads")
}

pub fn icons_dir() -> PathBuf {
    data_dir().join("icons")
}

pub struct Store {
    pub apps: Vec<App>,
    pub settings: Settings,
    dir: PathBuf,
}

/// Limit a file or folder to its owner; settings hold access tokens.
#[cfg(unix)]
fn restrict(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn restrict(_: &Path, _: u32) -> std::io::Result<()> {
    Ok(())
}

fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    let tmp = path.with_extension("json.tmp");
    let ctx = || format!("writing {}", tmp.display());
    std::fs::write(&tmp, b"").with_context(ctx)?;
    restrict(&tmp, 0o600).with_context(ctx)?;
    std::fs::write(&tmp, data).with_context(ctx)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn load_json<T: serde::de::DeserializeOwned + Default>(path: &Path) -> T {
    match std::fs::read_to_string(path) {
        Ok(t) => serde_json::from_str(&t).unwrap_or_else(|e| {
            log::error!("{} is unreadable ({e}); keeping a backup and starting fresh", path.display());
            let _ = std::fs::copy(path, path.with_extension("json.bad"));
            T::default()
        }),
        Err(_) => T::default(),
    }
}

impl Store {
    pub fn load() -> Self {
        let dir = config_dir();
        let _ = std::fs::create_dir_all(&dir);
        let _ = restrict(&dir, 0o700);
        let _ = restrict(&dir.join("settings.json"), 0o600);
        Store {
            apps: load_json(&dir.join("apps.json")),
            settings: load_json(&dir.join("settings.json")),
            dir,
        }
    }

    pub fn save_apps(&self) {
        let res = serde_json::to_vec_pretty(&self.apps)
            .map_err(anyhow::Error::from)
            .and_then(|d| write_atomic(&self.dir.join("apps.json"), &d));
        if let Err(e) = res {
            log::error!("saving apps: {e:#}");
        }
    }

    pub fn save_settings(&self) {
        let res = serde_json::to_vec_pretty(&self.settings)
            .map_err(anyhow::Error::from)
            .and_then(|d| write_atomic(&self.dir.join("settings.json"), &d));
        if let Err(e) = res {
            log::error!("saving settings: {e:#}");
        }
    }

    pub fn get(&self, id: &str) -> Option<&App> {
        self.apps.iter().find(|a| a.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut App> {
        self.apps.iter_mut().find(|a| a.id == id)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn saved_files_are_private() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("settings.json");
        write_atomic(&p, b"{}").unwrap();
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
    }
}
