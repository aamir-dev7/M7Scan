use crate::{git_rebrand::GitMode, scanner::LinkProtection};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, fs, path::Path};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct RebrandPreset {
    pub version: u32,
    pub find: String,
    pub replace: String,
    pub case_sensitive: bool,
    pub preserve_case: bool,
    pub whole_word: bool,
    pub auto_expand_variants: bool,
    pub disabled_variants: BTreeSet<String>,
    pub additional_rules: Vec<(String, String)>,
    pub custom_scope: bool,
    pub protect_http: bool,
    pub protect_https: bool,
    pub protect_other_links: bool,
    pub protect_license_files: bool,
    pub skip_contents: bool,
    pub skip_names: bool,
    pub skip_git: bool,
    pub respect_gitignore: bool,
    pub include_folders: String,
    pub exclude_folders: String,
    pub include_extensions: String,
    pub exclude_extensions: String,
    pub max_file_size_mib: u64,
    pub verify_after_export: bool,
    pub git_mode: GitMode,
}

impl Default for RebrandPreset {
    fn default() -> Self {
        Self {
            version: 1,
            find: String::new(),
            replace: String::new(),
            case_sensitive: false,
            preserve_case: true,
            whole_word: false,
            auto_expand_variants: false,
            disabled_variants: BTreeSet::new(),
            additional_rules: Vec::new(),
            custom_scope: false,
            protect_http: false,
            protect_https: false,
            protect_other_links: false,
            protect_license_files: true,
            skip_contents: false,
            skip_names: false,
            skip_git: true,
            respect_gitignore: false,
            include_folders: String::new(),
            exclude_folders: String::new(),
            include_extensions: String::new(),
            exclude_extensions: String::new(),
            max_file_size_mib: 128,
            verify_after_export: true,
            git_mode: GitMode::LeaveUntouched,
        }
    }
}

impl RebrandPreset {
    pub fn link_protection(&self) -> LinkProtection {
        LinkProtection {
            http: self.protect_http,
            https: self.protect_https,
            other: self.protect_other_links,
        }
    }
}

pub fn save_preset(path: &Path, preset: &RebrandPreset) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(preset)
        .map_err(|error| format!("Could not serialize preset: {error}"))?;
    fs::write(path, bytes).map_err(|error| format!("Could not save preset: {error}"))
}

pub fn load_preset(path: &Path) -> Result<RebrandPreset, String> {
    let bytes = fs::read(path).map_err(|error| format!("Could not read preset: {error}"))?;
    let mut preset: RebrandPreset =
        serde_json::from_slice(&bytes).map_err(|error| format!("Invalid preset file: {error}"))?;
    preset.max_file_size_mib = preset.max_file_size_mib.clamp(1, 512);
    Ok(preset)
}
