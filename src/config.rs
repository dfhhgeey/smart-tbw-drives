use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

use crate::disks::PhysicalDiskInfo;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    Ru,
    En,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PercentSource {
    #[default]
    Auto,
    Tbw,
    Smart,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub language: Option<Lang>,
    pub refresh_interval_secs: u64,
    pub smartctl_path: Option<String>,
    #[serde(alias = "scale_gb_per_tb")]
    pub scale_tb_per_tb: f64,
    pub auto_drive_letters: Vec<String>,
    pub percent_source: PercentSource,
    pub only_configured_drives: bool,
    pub drives: Vec<DriveOverride>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            language: None,
            refresh_interval_secs: 300,
            smartctl_path: None,
            scale_tb_per_tb: 1.0,
            auto_drive_letters: vec![
                "X".to_string(),
                "Y".to_string(),
                "Z".to_string(),
                "W".to_string(),
                "V".to_string(),
                "U".to_string(),
                "T".to_string(),
                "S".to_string(),
            ],
            percent_source: PercentSource::Auto,
            only_configured_drives: false,
            drives: Vec::new(),
        }
    }
}

impl Config {
    pub fn resolved_lang(&self) -> Lang {
        self.language.unwrap_or_else(crate::shell::detect_system_lang)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DriveOverride {
    pub drive_letter: Option<String>,
    pub physical_drive: Option<u32>,
    pub serial: Option<String>,
    pub model_contains: Option<String>,
    pub label_name: Option<String>,
    pub virtual_letter: Option<String>,
    pub rated_tbw_tb: Option<f64>,
    pub smartctl_device: Option<String>,
    pub smartctl_type: Option<String>,
    pub written_unit_bytes: Option<u64>,
    pub enabled: Option<bool>,
}

impl DriveOverride {
    pub fn is_enabled(&self) -> bool {
        self.enabled.unwrap_or(true)
    }

    pub fn normalized_drive_letter(&self) -> Option<char> {
        normalize_letter(self.drive_letter.as_deref()?)
    }

    pub fn normalized_virtual_letter(&self) -> Option<char> {
        normalize_letter(self.virtual_letter.as_deref()?)
    }
}

pub fn normalize_letter(raw: &str) -> Option<char> {
    let trimmed = raw.trim().trim_end_matches('\\').trim_end_matches(':');
    let mut chars = trimmed.chars();
    let ch = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    if ch.is_ascii_alphabetic() {
        Some(ch.to_ascii_uppercase())
    } else {
        None
    }
}

impl Config {
    pub fn load_or_default(path: &Path) -> Result<(Self, bool), String> {
        if !path.exists() {
            return Ok((Self::default(), false));
        }
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("Не удалось прочитать конфиг {}: {e}", path.display()))?;
        let raw = raw.strip_prefix('\u{FEFF}').unwrap_or(&raw);
        let mut cfg: Config = serde_json::from_str(raw)
            .map_err(|e| format!("Ошибка синтаксиса JSON в {}: {e}", path.display()))?;
        if cfg.refresh_interval_secs == 0 {
            cfg.refresh_interval_secs = 300;
        }
        if !cfg.scale_tb_per_tb.is_finite() || cfg.scale_tb_per_tb <= 0.0 {
            cfg.scale_tb_per_tb = 1.0;
        }
        if cfg.auto_drive_letters.is_empty() {
            cfg.auto_drive_letters = Self::default().auto_drive_letters;
        }
        Ok((cfg, true))
    }

    /// Match priority: serial -> drive_letter -> physical_drive -> model_contains
    pub fn match_drive(&self, disk: &PhysicalDiskInfo) -> Option<&DriveOverride> {
        let disk_serial = disk.serial.trim().to_ascii_lowercase();
        let disk_model = disk.model.trim().to_ascii_lowercase();

        if !disk_serial.is_empty() {
            if let Some(ov) = self.drives.iter().find(|d| {
                d.serial
                    .as_deref()
                    .map(|s| !s.trim().is_empty() && s.trim().to_ascii_lowercase() == disk_serial)
                    .unwrap_or(false)
            }) {
                return Some(ov);
            }
        }

        if let Some(ov) = self.drives.iter().find(|d| {
            d.normalized_drive_letter()
                .map(|letter| disk.logical_drives.iter().any(|v| v.letter == letter))
                .unwrap_or(false)
        }) {
            return Some(ov);
        }

        if let Some(ov) = self
            .drives
            .iter()
            .find(|d| d.physical_drive == Some(disk.disk_number))
        {
            return Some(ov);
        }

        if !disk_model.is_empty() {
            if let Some(ov) = self.drives.iter().find(|d| {
                d.model_contains
                    .as_deref()
                    .map(|needle| {
                        let n = needle.trim().to_ascii_lowercase();
                        !n.is_empty() && disk_model.contains(&n)
                    })
                    .unwrap_or(false)
            }) {
                return Some(ov);
            }
        }

        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disks::LogicalVolume;

    fn sample_disk(num: u32, model: &str, serial: &str, letter: char) -> PhysicalDiskInfo {
        PhysicalDiskInfo {
            disk_number: num,
            device_path: format!(r"\\.\PHYSICALDRIVE{num}"),
            model: model.to_string(),
            serial: serial.to_string(),
            bus_type: "NVMe".to_string(),
            size_bytes: 1_000_000_000_000,
            logical_drives: vec![LogicalVolume {
                letter,
                volume_label: "SSD".to_string(),
            }],
        }
    }

    #[test]
    fn test_normalize_letter() {
        assert_eq!(normalize_letter("c"), Some('C'));
        assert_eq!(normalize_letter("C:"), Some('C'));
        assert_eq!(normalize_letter(" x:\\ "), Some('X'));
        assert_eq!(normalize_letter("CD"), None);
        assert_eq!(normalize_letter("1:"), None);
    }

    #[test]
    fn test_match_priority() {
        let cfg = Config {
            drives: vec![
                DriveOverride {
                    model_contains: Some("CT1000".into()),
                    rated_tbw_tb: Some(111.0),
                    ..Default::default()
                },
                DriveOverride {
                    physical_drive: Some(1),
                    rated_tbw_tb: Some(222.0),
                    ..Default::default()
                },
                DriveOverride {
                    drive_letter: Some("C:".into()),
                    rated_tbw_tb: Some(333.0),
                    ..Default::default()
                },
                DriveOverride {
                    serial: Some("ABC123".into()),
                    rated_tbw_tb: Some(444.0),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let d1 = sample_disk(1, "CT1000P3PSSD8", "ABC123", 'C');
        assert_eq!(cfg.match_drive(&d1).unwrap().rated_tbw_tb, Some(444.0));

        let d2 = sample_disk(1, "CT1000P3PSSD8", "OTHER", 'C');
        assert_eq!(cfg.match_drive(&d2).unwrap().rated_tbw_tb, Some(333.0));

        let d3 = sample_disk(1, "CT1000P3PSSD8", "OTHER", 'F');
        assert_eq!(cfg.match_drive(&d3).unwrap().rated_tbw_tb, Some(222.0));

        let d4 = sample_disk(5, "CT1000P3PSSD8", "OTHER", 'F');
        assert_eq!(cfg.match_drive(&d4).unwrap().rated_tbw_tb, Some(111.0));
    }

    #[test]
    fn test_language_deserialization() {
        let c_en: Config = serde_json::from_str(r#"{"language":"en"}"#).unwrap();
        assert_eq!(c_en.language, Some(Lang::En));
        assert_eq!(c_en.resolved_lang(), Lang::En);

        let c_ru: Config = serde_json::from_str(r#"{"language":"ru"}"#).unwrap();
        assert_eq!(c_ru.language, Some(Lang::Ru));
        assert_eq!(c_ru.resolved_lang(), Lang::Ru);

        let c_null: Config = serde_json::from_str(r#"{"language":null}"#).unwrap();
        assert_eq!(c_null.language, None);

        let c_omit: Config = serde_json::from_str(r#"{}"#).unwrap();
        assert_eq!(c_omit.language, None);
    }
}
