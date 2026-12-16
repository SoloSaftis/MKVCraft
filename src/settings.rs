//! The settings the person can change, kept in a small text file between runs.

use crate::bd::ScanOptions;
use crate::rip::RipOptions;
use std::path::PathBuf;

pub const DEFAULT_SELECTION_RULE: &str =
    "-sel:all,+sel:(favlang|nolang),-sel:mvcvideo,=100:all,-10:favlang";
pub const DEFAULT_NAME_TEMPLATE: &str = "{NAME1}{-:CMNT1}{-:DT}{title:+DFLT}{_t:N2}";

#[derive(Clone, Debug, PartialEq)]
pub enum DestinationType {
    /// No folder is suggested.
    None,
    /// Videos folder, plus a folder named after the disc.
    Auto,
    /// The folder below, plus a folder named after the disc.
    SemiAuto,
    /// Exactly the folder below.
    Custom,
}

/// Light or dark window, or whatever the system is set to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ThemeChoice {
    Auto,
    Light,
    Dark,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// Titles shorter than this many seconds are left out of the list.
    pub min_title_seconds: u32,
    /// How often a failed read is tried again (1 to 99).
    pub retry_count: u32,
    /// Read buffer in megabytes; 0 lets the app choose, otherwise 16 to 1024.
    pub read_buffer_mb: u32,
    pub destination_type: DestinationType,
    pub destination_dir: String,
    /// Three-letter code of the language whose tracks are ticked and put first; empty = all.
    pub preferred_language: String,
    pub selection_rule: String,
    pub name_template: String,
    /// Shows the rule and file-name pattern boxes.
    pub expert_mode: bool,
    pub show_log: bool,
    pub auto_titles: bool,
    pub last_open_dir: String,
    pub theme: ThemeChoice,
    /// The drive letter that is ticked when the app starts, so the person's reader is
    /// remembered between runs; empty = pick nothing.
    pub drive_letter: String,
    /// What that drive reported about itself (maker, model, firmware, serial) when it was
    /// remembered, so its details can still be shown or saved after it is unplugged.
    pub drive_maker: String,
    pub drive_model: String,
    pub drive_firmware: String,
    pub drive_serial: String,
    pub drive_bus: String,
    pub drive_firmware_date: String,
    /// A folder holding a `keydb.cfg` database, or one that holds the per-disc AACS key files.
    /// Empty means "find one for me": `load()` looks in the usual spots so a person who has
    /// already put a key database somewhere sensible does not have to type its path in.
    pub keys_path: String,
    pub ai: crate::ai::Config,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            min_title_seconds: 120,
            retry_count: 5,
            read_buffer_mb: 0,
            destination_type: DestinationType::Auto,
            destination_dir: String::new(),
            preferred_language: String::new(),
            selection_rule: DEFAULT_SELECTION_RULE.into(),
            name_template: DEFAULT_NAME_TEMPLATE.into(),
            expert_mode: false,
            show_log: true,
            auto_titles: false,
            last_open_dir: String::new(),
            theme: ThemeChoice::Auto,
            drive_letter: String::new(),
            drive_maker: String::new(),
            drive_model: String::new(),
            drive_firmware: String::new(),
            drive_serial: String::new(),
            drive_bus: String::new(),
            drive_firmware_date: String::new(),
            keys_path: String::new(),
            ai: crate::ai::Config::default(),
        }
    }
}

fn settings_path_for(name: &str) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    let base = crate::macos::application_support()?;
    #[cfg(not(target_os = "macos"))]
    let base = std::env::var_os("APPDATA")
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME"))
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join(name).join("settings.conf"))
}

pub(crate) fn benchmark_path() -> Option<PathBuf> {
    Some(settings_path()?.with_file_name("benchmarks.json"))
}

pub(crate) fn settings_path() -> Option<PathBuf> {
    settings_path_for("MKVCraft")
}

pub fn videos_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    #[cfg(not(target_os = "macos"))]
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(if cfg!(target_os = "macos") {
        "Movies"
    } else {
        "Videos"
    })
}

impl Settings {
    pub fn load() -> Self {
        let mut s = Self::default();
        // Only fall back when this profile has never saved MKVCraft settings.
        // A cleared path must stay empty, including after an upgrade.
        let current = settings_path();
        let path = if current.as_ref().is_some_and(|p| !p.exists()) {
            settings_path_for("DiscToMkv")
        } else {
            current
        };
        if let Some(text) = path.and_then(|p| std::fs::read_to_string(p).ok()) {
            s.apply_text(&text);
        }
        s
    }

    pub fn apply_text(&mut self, text: &str) {
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let (k, v) = (k.trim(), v.trim());
            match k {
                "min_title_seconds" => {
                    self.min_title_seconds = v.parse().unwrap_or(self.min_title_seconds)
                }
                "retry_count" => self.retry_count = v.parse().unwrap_or(self.retry_count),
                "read_buffer_mb" => self.read_buffer_mb = v.parse().unwrap_or(self.read_buffer_mb),
                "destination_type" => {
                    self.destination_type = match v {
                        "0" => DestinationType::None,
                        "2" => DestinationType::SemiAuto,
                        "3" => DestinationType::Custom,
                        _ => DestinationType::Auto,
                    }
                }
                "destination_dir" => self.destination_dir = v.to_string(),
                "preferred_language" => self.preferred_language = crate::lang::normalize(v),
                "selection_rule" => self.selection_rule = v.to_string(),
                "name_template" => self.name_template = v.to_string(),
                "expert_mode" => self.expert_mode = v == "1",
                "auto_titles" => self.auto_titles = v == "1",
                "show_log" => self.show_log = v == "1",
                "last_open_dir" => self.last_open_dir = v.to_string(),
                "drive_letter" => self.drive_letter = v.to_string(),
                "drive_maker" => self.drive_maker = v.to_string(),
                "drive_model" => self.drive_model = v.to_string(),
                "drive_firmware" => self.drive_firmware = v.to_string(),
                "drive_serial" => self.drive_serial = v.to_string(),
                "drive_bus" => self.drive_bus = v.to_string(),
                "drive_firmware_date" => self.drive_firmware_date = v.to_string(),
                "ai_base" => self.ai.base = v.into(),
                "ai_model" => self.ai.model = v.into(),
                "keys_path" => self.keys_path = v.to_string(),
                "theme" => {
                    self.theme = match v {
                        "light" => ThemeChoice::Light,
                        "dark" => ThemeChoice::Dark,
                        _ => ThemeChoice::Auto,
                    }
                }
                _ => {}
            }
        }
        self.clamp();
    }

    /// Brings out-of-range values back to their defaults, the way the settings loader of the
    /// original does.
    pub fn clamp(&mut self) {
        if !(1..=99).contains(&self.retry_count) {
            self.retry_count = 5;
        }
        if self.read_buffer_mb != 0 && !(16..=1024).contains(&self.read_buffer_mb) {
            self.read_buffer_mb = 0;
        }
        if self.selection_rule.trim().is_empty() {
            self.selection_rule = DEFAULT_SELECTION_RULE.into();
        }
        if self.name_template.trim().is_empty() {
            self.name_template = DEFAULT_NAME_TEMPLATE.into();
        }
        #[cfg(target_os = "macos")]
        if !crate::mac_drive::selector(&self.drive_letter) {
            self.drive_letter.clear();
        }
        #[cfg(target_os = "linux")]
        if !crate::linux_drive::optical_name(&self.drive_letter) {
            self.drive_letter.clear();
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let letter: String = self
                .drive_letter
                .trim()
                .chars()
                .filter(|c| c.is_ascii_alphabetic())
                .take(1)
                .collect();
            self.drive_letter = letter.to_ascii_uppercase();
        }
        for f in [
            &mut self.drive_maker,
            &mut self.drive_model,
            &mut self.drive_firmware,
            &mut self.drive_serial,
            &mut self.drive_bus,
            &mut self.drive_firmware_date,
        ] {
            *f = f.trim().chars().filter(|c| !c.is_control()).collect();
        }
        self.keys_path = self.keys_path.trim().to_string();
        if self.ai.validate().is_err() {
            self.ai = crate::ai::Config::default();
        }
    }

    pub fn to_text(&self) -> String {
        let dt = match self.destination_type {
            DestinationType::None => 0,
            DestinationType::Auto => 1,
            DestinationType::SemiAuto => 2,
            DestinationType::Custom => 3,
        };
        let theme = match self.theme {
            ThemeChoice::Auto => "auto",
            ThemeChoice::Light => "light",
            ThemeChoice::Dark => "dark",
        };
        format!(
            "min_title_seconds = {}\nretry_count = {}\nread_buffer_mb = {}\ndestination_type = {}\ndestination_dir = {}\npreferred_language = {}\nselection_rule = {}\nname_template = {}\nexpert_mode = {}\nauto_titles = {}\nshow_log = {}\nlast_open_dir = {}\ntheme = {}\ndrive_letter = {}\ndrive_maker = {}\ndrive_model = {}\ndrive_firmware = {}\ndrive_serial = {}\ndrive_bus = {}\ndrive_firmware_date = {}\nkeys_path = {}\nai_base = {}\nai_model = {}\n",
            self.min_title_seconds, self.retry_count, self.read_buffer_mb, dt, self.destination_dir, self.preferred_language, self.selection_rule, self.name_template, self.expert_mode as u8, self.auto_titles as u8,self.show_log as u8, self.last_open_dir, theme, self.drive_letter, self.drive_maker, self.drive_model, self.drive_firmware, self.drive_serial, self.drive_bus, self.drive_firmware_date, self.keys_path,self.ai.base,self.ai.model
        )
    }

    pub fn save(&self) {
        if let Some(p) = settings_path() {
            if let Some(dir) = p.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(p, self.to_text());
        }
    }

    pub fn scan_options(&self) -> ScanOptions {
        ScanOptions {
            keys_path: self.keys_path.clone(),
            min_title_seconds: self.min_title_seconds,
            preferred_lang: self.preferred_language.clone(),
            selection_rule: self.selection_rule.clone(),
            name_template: self.name_template.clone(),
        }
    }

    pub fn rip_options(&self) -> RipOptions {
        RipOptions {
            retry_count: self.retry_count,
            buffer_bytes: self.read_buffer_mb as usize * 1024 * 1024,
            ..Default::default()
        }
    }

    /// The folder suggested for a disc with this name.
    pub fn output_dir_for(&self, disc_name: &str) -> String {
        let clean: String = disc_name
            .chars()
            .map(|c| {
                if c.is_control() || "<>:\"/\\|?*".contains(c) {
                    '_'
                } else {
                    c
                }
            })
            .collect();
        let clean = clean.trim().trim_end_matches('.').to_string();
        let with_name = |base: PathBuf| {
            if clean.is_empty() {
                base
            } else {
                base.join(&clean)
            }
        };
        match self.destination_type {
            DestinationType::None => String::new(),
            DestinationType::Auto => with_name(videos_dir()).display().to_string(),
            DestinationType::SemiAuto => {
                if self.destination_dir.is_empty() {
                    with_name(videos_dir()).display().to_string()
                } else {
                    with_name(PathBuf::from(&self.destination_dir))
                        .display()
                        .to_string()
                }
            }
            DestinationType::Custom => self.destination_dir.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleared_database_stays_cleared() {
        let mut settings = Settings::default();
        assert!(settings.keys_path.is_empty());
        settings.apply_text("keys_path = C:\\Database\\keydb.cfg");
        assert!(!settings.keys_path.is_empty());
        settings.keys_path.clear();
        let mut reloaded = Settings::default();
        reloaded.apply_text(&settings.to_text());
        assert!(reloaded.keys_path.is_empty());
        assert!(crate::aacs_pipeline::database(&reloaded.keys_path).is_none());
    }

    #[test]
    fn text_round_trip_and_limits() {
        let s = Settings {
            auto_titles: true,
            ai: crate::ai::Config {
                base: "https://example.org/v1".into(),
                model: "chat".into(),
            },
            min_title_seconds: 30,
            preferred_language: "nor".into(),
            destination_type: DestinationType::Custom,
            destination_dir: "D:\\Rips".into(),
            theme: ThemeChoice::Dark,
            drive_letter: if cfg!(target_os = "linux") {
                "/dev/sr0"
            } else if cfg!(target_os = "macos") {
                "mac-0000000000000001"
            } else {
                "E"
            }
            .into(),
            drive_maker: "HL-DT-ST".into(),
            drive_model: "BD-RE BH16NS48".into(),
            drive_firmware: "MK0M1204".into(),
            drive_serial: "AB12345".into(),
            drive_bus: "SATA".into(),
            drive_firmware_date: "2019-03-14 15:30".into(),
            keys_path: "C:\\Keys\\mine".into(),
            ..Default::default()
        };
        let mut back = Settings::default();
        back.apply_text(&s.to_text());
        assert_eq!(back, s);
        back.apply_text("retry_count = 500\nread_buffer_mb = 7\n");
        assert_eq!(back.retry_count, 5);
        assert_eq!(back.read_buffer_mb, 0);
        assert_eq!(back.output_dir_for("X"), "D:\\Rips");
        // The remembered drive is a letter, not a sentence.
        let mut junk = Settings::default();
        junk.apply_text("drive_letter = 12bd\n\ndrive_model = \u{7}Model\nkeys_path =   \n");
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        assert_eq!(junk.drive_letter, "B");
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        assert!(junk.drive_letter.is_empty());
        assert_eq!(junk.drive_model, "Model");
        assert_eq!(junk.keys_path, "");
    }
}
