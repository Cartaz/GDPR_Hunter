use std::path::PathBuf;

use suite_platform::{XdgPaths, ensure_dir_0700};

use crate::InfraResult;

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub data_dir: PathBuf,
    pub config_dir: PathBuf,
    pub state_dir: PathBuf,
}

impl AppPaths {
    pub fn default_xdg() -> Self {
        let xdg = XdgPaths::for_app("gdpr-hunter");
        Self {
            data_dir: xdg.data_dir,
            config_dir: xdg.config_dir,
            state_dir: xdg.state_dir,
        }
    }

    pub fn from_roots(data_dir: PathBuf, config_dir: PathBuf) -> Self {
        let state_dir = data_dir.join("state");
        Self {
            data_dir,
            config_dir,
            state_dir,
        }
    }

    pub fn database_path(&self) -> PathBuf {
        self.data_dir.join("gdpr_hunter.sqlite3")
    }

    pub fn artifacts_dir(&self) -> PathBuf {
        self.data_dir.join("artifacts")
    }

    pub fn settings_path(&self) -> PathBuf {
        self.config_dir.join("settings.json")
    }

    /// True if any encrypted archive file/directory already exists on disk.
    pub fn archive_exists(&self) -> bool {
        self.database_path().exists() || self.artifacts_dir().exists()
    }

    pub fn ensure_dirs(&self) -> InfraResult<()> {
        ensure_dir_0700(&self.data_dir)?;
        ensure_dir_0700(&self.config_dir)?;
        Ok(())
    }
}
