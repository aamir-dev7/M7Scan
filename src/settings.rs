use serde::{Deserialize, Serialize};
use std::{env, fs, path::PathBuf};

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

impl Appearance {
    pub fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Light => "Light",
            Self::Dark => "Dark",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct AppSettings {
    pub appearance: Appearance,
    #[serde(rename = "match_case_sensitive")]
    pub case_sensitive: bool,
    pub preserve_case: bool,
    pub whole_word: bool,
    #[serde(rename = "skip_git_internals")]
    pub skip_git: bool,
    // Use a new persisted key so the old prototype's default-on ignore setting cannot silently
    // hide most of a project after an upgrade.
    #[serde(rename = "respect_ignore_rules")]
    pub respect_gitignore: bool,
    pub protect_license_files: bool,
    pub detect_binary_leftovers: bool,
    #[serde(rename = "scan_file_limit_mib")]
    pub max_file_size_mib: u64,
    pub last_recovery_path: Option<PathBuf>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            appearance: Appearance::System,
            case_sensitive: false,
            preserve_case: true,
            whole_word: false,
            skip_git: true,
            respect_gitignore: false,
            protect_license_files: true,
            detect_binary_leftovers: true,
            max_file_size_mib: 128,
            last_recovery_path: None,
        }
    }
}

impl AppSettings {
    pub fn load() -> Self {
        let Some(path) = settings_path() else {
            return Self::default();
        };

        fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        let path =
            settings_path().ok_or_else(|| "Windows local data folder is unavailable".to_owned())?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }

        let bytes = serde_json::to_vec_pretty(self).map_err(|error| error.to_string())?;
        fs::write(path, bytes).map_err(|error| error.to_string())
    }
}

fn settings_path() -> Option<PathBuf> {
    env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|base| base.join("MinatoDev7").join("M7Scan").join("settings.json"))
}
