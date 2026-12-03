//! Preferences kept between launches: view, colours, tab, the last folder picked, recent and
//! pinned folders, and whether scans are kept, in a JSON file.

use crate::state::{Tab, ViewMode};
use bytesprawl::settings::RecentScan;
use bytesprawl::theme::ColorMode;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub view: ViewMode,
    pub color: ColorMode,
    pub tab: Tab,
    pub last_folder: Option<PathBuf>,
    pub recent: Vec<RecentScan>,
    pub keep_scans: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            view: ViewMode::Sunburst,
            color: ColorMode::Folder,
            tab: Tab::Contents,
            last_folder: None,
            recent: Vec::new(),
            keep_scans: false,
        }
    }
}

fn file() -> Option<PathBuf> {
    bytesprawl::platform::settings_dir().map(|d| d.join("rune-settings.json"))
}

impl Prefs {
    /// Saved preferences, else defaults.
    pub fn load() -> Prefs {
        if let Some(f) = file()
            && let Ok(text) = std::fs::read_to_string(&f)
        {
            match serde_json::from_str(&text) {
                Ok(p) => return p,
                Err(e) => log::warn!("couldn't read {}: {e}", f.display()),
            }
        }
        Prefs::default()
    }

    /// Writes the file (through a temporary one, so a crash can't leave half of it).
    pub fn store(&self) {
        let Some(f) = file() else { return };
        let write = || -> std::io::Result<()> {
            if let Some(d) = f.parent() {
                std::fs::create_dir_all(d)?;
            }
            let tmp = f.with_extension("json.tmp");
            let text = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
            std::fs::write(&tmp, text)?;
            std::fs::rename(&tmp, &f)
        };
        if let Err(e) = write() {
            log::warn!("couldn't save settings to {}: {e}", f.display());
        }
    }
}
