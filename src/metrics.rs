use chrono::{DateTime, Local};
use std::sync::Arc;

use crate::config::{Config, DriveOverride, Lang, PercentSource};
use crate::disks::PhysicalDiskInfo;
use crate::smart::SmartData;

/// Explorer displays 1 TiB (1024^4 bytes) as "1,00 ТБ" / "1.00 TB", so 220 TB * TIB renders as exact "220 TB".
pub const TIB: u64 = 1024 * 1024 * 1024 * 1024;
const SECTOR_ALIGN: u64 = 4096;

#[derive(Debug, Clone)]
pub struct DriveSnapshot {
    pub virtual_letter: char,
    pub volume_label: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub report_bytes: Arc<Vec<u8>>,
    pub report_filetime: u64,
    #[allow(dead_code)]
    pub display_pct: Option<u32>,
    pub written_tb: Option<f64>,
    pub rated_tbw_tb: Option<f64>,
    pub remaining_tb: Option<f64>,
    #[allow(dead_code)]
    pub temperature_c: Option<i32>,
}

pub fn current_windows_filetime() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    const WINDOWS_EPOCH_OFFSET_SECS: u64 = 11_644_473_600;
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    (dur.as_secs() + WINDOWS_EPOCH_OFFSET_SECS) * 10_000_000 + (dur.subsec_nanos() as u64 / 100)
}

pub fn truncate_utf16_chars(s: &str, max_units: usize) -> String {
    let mut out = String::new();
    let mut used = 0usize;
    for ch in s.chars() {
        let len = ch.len_utf16();
        if used + len > max_units {
            break;
        }
        out.push(ch);
        used += len;
    }
    out
}

pub fn align_down(val: u64, align: u64) -> u64 {
    if align == 0 {
        val
    } else {
        (val / align) * align
    }
}

pub fn build_drive_snapshot(
    disk: &PhysicalDiskInfo,
    smart: &SmartData,
    ov: Option<&DriveOverride>,
    config: &Config,
    virtual_letter: char,
    now: DateTime<Local>,
    lang: Lang,
) -> DriveSnapshot {
    let tag = disk.display_tag(ov.and_then(|o| o.label_name.as_deref()));
    let scale = config.scale_tb_per_tb.max(0.01);

    let written_tb = smart.bytes_written.map(|b| b as f64 / 1_000_000_000_000.0);
    let read_tb = smart.bytes_read.map(|b| b as f64 / 1_000_000_000_000.0);

    // Determine rated TBW: manual config.json override -> estimate from NVMe/ATA percentage_used -> None.
    let (rated_tbw_tb, rated_source) = match ov
        .and_then(|o| o.rated_tbw_tb)
        .filter(|&v| v.is_finite() && v > 0.0)
    {
        Some(manual) => (Some(manual), Some("config.json")),
        None => match (written_tb, smart.percentage_used) {
            (Some(w), Some(pct_used)) if w >= 0.5 && pct_used >= 1 => {
                let est = (w / (pct_used as f64 / 100.0)).round().max(1.0);
                let src = match lang {
                    Lang::Ru => "оценка по S.M.A.R.T.",
                    Lang::En => "estimated from S.M.A.R.T.",
                };
                (Some(est), Some(src))
            }
            _ => (None, None),
        },
    };

    let (remaining_tb, tbw_remaining_pct) = match (rated_tbw_tb, written_tb) {
        (Some(rated), Some(written)) => {
            let rem = (rated - written).max(0.0);
            let pct = ((rem / rated) * 100.0).clamp(0.0, 100.0);
            (Some(rem), Some(pct))
        }
        (Some(rated), None) => (Some(rated), None),
        (None, _) => (None, None),
    };

    // Choose virtual volume total_bytes / free_bytes so Explorer's blue bar matches TBW (or SMART %).
    let (total_bytes, free_bytes, bar_mode_note) = match (rated_tbw_tb, written_tb) {
        (Some(rated), Some(written)) => {
            let total = align_down((rated * scale * TIB as f64).round() as u64, SECTOR_ALIGN)
                .max(SECTOR_ALIGN);
            let rem = (rated - written).max(0.0);
            let free = align_down((rem * scale * TIB as f64).round() as u64, SECTOR_ALIGN)
                .min(total);
            let note = match lang {
                Lang::Ru => format!("{scale:.2} ТБ на виртуальном диске = 1 ТБ ресурса TBW")
                    .replace(".00 ", " "),
                Lang::En => format!("{scale:.2} TB on virtual drive = 1 TB of TBW endurance")
                    .replace(".00 ", " "),
            };
            (total, free, note)
        }
        (Some(rated), None) => {
            let total = align_down((rated * scale * TIB as f64).round() as u64, SECTOR_ALIGN)
                .max(SECTOR_ALIGN);
            let free = match smart.smart_health_remaining_pct {
                Some(pct) => {
                    align_down((total as f64 * (pct / 100.0)).round() as u64, SECTOR_ALIGN)
                        .min(total)
                }
                None => total,
            };
            let note = match lang {
                Lang::Ru => format!(
                    "TBW задан ({rated:.0} ТБ), но счётчик записи недоступен; шкала по S.M.A.R.T. %"
                ),
                Lang::En => format!(
                    "TBW set ({rated:.0} TB), but write counter is unavailable; scaled by S.M.A.R.T. %"
                ),
            };
            (total, free, note)
        }
        (None, _) => {
            let total = align_down(100u64 * TIB, SECTOR_ALIGN);
            let free = match smart.smart_health_remaining_pct {
                Some(pct) => {
                    align_down((total as f64 * (pct / 100.0)).round() as u64, SECTOR_ALIGN)
                        .min(total)
                }
                None => total,
            };
            let note = match lang {
                Lang::Ru => {
                    "Паспортный TBW не задан; используется условная шкала 100 ТБ = 100%".to_string()
                }
                Lang::En => {
                    "Rated TBW is not set; using nominal 100 TB = 100% scale".to_string()
                }
            };
            (total, free, note)
        }
    };

    let display_pct_f64 = match config.percent_source {
        PercentSource::Tbw => tbw_remaining_pct.or(smart.smart_health_remaining_pct),
        PercentSource::Smart => smart.smart_health_remaining_pct.or(tbw_remaining_pct),
        PercentSource::Auto => tbw_remaining_pct.or(smart.smart_health_remaining_pct),
    };
    let display_pct = display_pct_f64.map(|p| p.round().clamp(0.0, 100.0) as u32);

    let pct_str = match display_pct {
        Some(p) => format!("{p}%"),
        None => "N/A".to_string(),
    };
    let temp_str = match smart.temperature_c {
        Some(t) => format!("{t}°C"),
        None => "--°C".to_string(),
    };

    let raw_label = format!("TBW {tag} ({pct_str}) | {temp_str}");
    let volume_label = truncate_utf16_chars(&raw_label, 32);

    let report_text = format_report(
        disk,
        smart,
        virtual_letter,
        &tag,
        &volume_label,
        written_tb,
        read_tb,
        rated_tbw_tb,
        rated_source,
        remaining_tb,
        tbw_remaining_pct,
        display_pct_f64,
        &bar_mode_note,
        config.refresh_interval_secs,
        now,
        lang,
    );

    DriveSnapshot {
        virtual_letter,
        volume_label,
        total_bytes,
        free_bytes,
        report_bytes: Arc::new(report_text.into_bytes()),
        report_filetime: current_windows_filetime(),
        display_pct,
        written_tb,
        rated_tbw_tb,
        remaining_tb,
        temperature_c: smart.temperature_c,
    }
}

#[allow(clippy::too_many_arguments)]
fn format_report(
    disk: &PhysicalDiskInfo,
    smart: &SmartData,
    virtual_letter: char,
    tag: &str,
    volume_label: &str,
    written_tb: Option<f64>,
    read_tb: Option<f64>,
    rated_tbw_tb: Option<f64>,
    rated_source: Option<&str>,
    remaining_tb: Option<f64>,
    tbw_remaining_pct: Option<f64>,
    display_pct: Option<f64>,
    bar_mode_note: &str,
    refresh_interval_secs: u64,
    now: DateTime<Local>,
    lang: Lang,
) -> String {
    let mut lines: Vec<String> = Vec::new();
    let sep = "================================================================";
    let is_ru = lang == Lang::Ru;

    let tb_u = if is_ru { "ТБ" } else { "TB" };
    let gb_u = if is_ru { "ГБ" } else { "GB" };
    let hr_u = if is_ru { "ч" } else { "h" };
    let day_u = if is_ru { "сут." } else { "days" };
    let sec_u = if is_ru { "сек." } else { "sec" };

    let model = smart
        .model
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| (!disk.model.is_empty()).then_some(disk.model.as_str()))
        .unwrap_or(if is_ru {
            "Неизвестная модель"
        } else {
            "Unknown model"
        });
    let serial = smart
        .serial
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| (!disk.serial.is_empty()).then_some(disk.serial.as_str()))
        .unwrap_or(if is_ru { "Неизвестно" } else { "Unknown" });
    let firmware = smart.firmware.as_deref().unwrap_or("—");
    let cap_bytes = smart.capacity_bytes.filter(|&v| v > 0).unwrap_or(disk.size_bytes);
    let cap_gb = cap_bytes as f64 / 1_000_000_000.0;
    let real_label = disk.real_volume_label();
    let letters_disp = disk.logical_letters_display();

    lines.push(sep.to_string());
    if is_ru {
        lines.push(format!(
            "  СВОДКА S.M.A.R.T. И TBW — {tag} (виртуальный диск {virtual_letter}:)"
        ));
    } else {
        lines.push(format!(
            "  S.M.A.R.T. & TBW SUMMARY — {tag} (virtual drive {virtual_letter}:)"
        ));
    }
    lines.push(sep.to_string());

    if is_ru {
        lines.push(format!("Метка в Проводнике : {volume_label}"));
        if !real_label.is_empty() {
            lines.push(format!("Реальный том       : {letters_disp} ({real_label})"));
        } else {
            lines.push(format!("Реальный том       : {letters_disp}"));
        }
        lines.push(format!("Физический диск    : {}", disk.device_path));
        lines.push(format!("Модель             : {model}"));
        lines.push(format!("Серийный номер     : {serial}"));
        lines.push(format!("Прошивка           : {firmware}"));
        lines.push(format!(
            "Интерфейс/протокол : {}{}",
            disk.bus_type,
            smart
                .protocol
                .as_deref()
                .map(|p| format!(" / {p}"))
                .unwrap_or_default()
        ));
        if cap_bytes > 0 {
            lines.push(format!("Физический объём   : {cap_gb:.1} {gb_u}"));
        }
    } else {
        lines.push(format!("Explorer Label     : {volume_label}"));
        if !real_label.is_empty() {
            lines.push(format!("Physical Volume    : {letters_disp} ({real_label})"));
        } else {
            lines.push(format!("Physical Volume    : {letters_disp}"));
        }
        lines.push(format!("Device Path        : {}", disk.device_path));
        lines.push(format!("Model              : {model}"));
        lines.push(format!("Serial Number      : {serial}"));
        lines.push(format!("Firmware           : {firmware}"));
        lines.push(format!(
            "Bus / Protocol     : {}{}",
            disk.bus_type,
            smart
                .protocol
                .as_deref()
                .map(|p| format!(" / {p}"))
                .unwrap_or_default()
        ));
        if cap_bytes > 0 {
            lines.push(format!("Capacity           : {cap_gb:.1} {gb_u}"));
        }
    }

    lines.push(String::new());
    lines.push(
        if is_ru {
            "--- СОСТОЯНИЕ И ТЕМПЕРАТУРА ---"
        } else {
            "--- HEALTH & TEMPERATURE ---"
        }
        .to_string(),
    );
    let smart_status = match (smart.smart_passed, is_ru) {
        (Some(true), _) => "OK (PASSED)",
        (Some(false), true) => "ВНИМАНИЕ! ОШИБКА (FAILED)",
        (Some(false), false) => "WARNING! FAILED",
        (None, true) => "Нет данных",
        (None, false) => "N/A",
    };
    if is_ru {
        lines.push(format!("Общий статус SMART : {smart_status}"));
        match smart.temperature_c {
            Some(t) => lines.push(format!("Температура        : {t} °C")),
            None => lines.push("Температура        : Нет данных".to_string()),
        }
    } else {
        lines.push(format!("SMART Status       : {smart_status}"));
        match smart.temperature_c {
            Some(t) => lines.push(format!("Temperature        : {t} °C")),
            None => lines.push("Temperature        : N/A".to_string()),
        }
    }

    lines.push(String::new());
    lines.push(
        if is_ru {
            "--- РЕСУРС ПЕРЕЗАПИСИ (TBW) ---"
        } else {
            "--- WRITE ENDURANCE (TBW) ---"
        }
        .to_string(),
    );
    match written_tb {
        Some(w) => {
            let src = smart
                .written_source
                .as_deref()
                .map(|s| format!("  [{s}]"))
                .unwrap_or_default();
            if is_ru {
                lines.push(format!(
                    "Записано всего     : {w:.2} {tb_u} ({:.0} {gb_u}){src}",
                    w * 1000.0
                ));
            } else {
                lines.push(format!(
                    "Total Written      : {w:.2} {tb_u} ({:.0} {gb_u}){src}",
                    w * 1000.0
                ));
            }
        }
        None => lines.push(
            if is_ru {
                "Записано всего     : Нет данных (диск/контроллер не отдаёт TBW)"
            } else {
                "Total Written      : N/A (drive/controller does not report TBW)"
            }
            .to_string(),
        ),
    }
    match rated_tbw_tb {
        Some(r) => {
            let src = rated_source
                .map(|s| format!("  [{s}]"))
                .unwrap_or_default();
            if is_ru {
                lines.push(format!("Паспортный TBW     : {r:.1} {tb_u}{src}"));
            } else {
                lines.push(format!("Rated TBW          : {r:.1} {tb_u}{src}"));
            }
        }
        None => lines.push(
            if is_ru {
                "Паспортный TBW     : Не задан (можно указать в config.json)"
            } else {
                "Rated TBW          : Not set (configure in config.json)"
            }
            .to_string(),
        ),
    }
    match remaining_tb {
        Some(rem) => {
            if is_ru {
                lines.push(format!("Осталось до TBW    : {rem:.2} {tb_u}"));
            } else {
                lines.push(format!("Remaining TBW      : {rem:.2} {tb_u}"));
            }
        }
        None => lines.push(
            if is_ru {
                "Осталось до TBW    : Нет данных"
            } else {
                "Remaining TBW      : N/A"
            }
            .to_string(),
        ),
    }
    if let Some(pct) = tbw_remaining_pct {
        if is_ru {
            lines.push(format!("Остаток по TBW     : {pct:.1}%"));
        } else {
            lines.push(format!("TBW Remaining %    : {pct:.1}%"));
        }
    }
    if let Some(pct) = display_pct {
        if is_ru {
            lines.push(format!("Шкала ресурса      : {}", render_bar(pct, 24)));
        } else {
            lines.push(format!("Endurance Bar      : {}", render_bar(pct, 24)));
        }
    }
    if is_ru {
        lines.push(format!("Масштаб тома       : {bar_mode_note}"));
    } else {
        lines.push(format!("Volume Scale       : {bar_mode_note}"));
    }

    lines.push(String::new());
    lines.push(
        if is_ru {
            "--- ДОПОЛНИТЕЛЬНЫЕ ПОКАЗАТЕЛИ S.M.A.R.T. ---"
        } else {
            "--- ADDITIONAL S.M.A.R.T. METRICS ---"
        }
        .to_string(),
    );
    match smart.smart_health_remaining_pct {
        Some(h) => {
            if is_ru {
                lines.push(format!("Здоровье (SMART)   : {h:.0}% осталось"));
            } else {
                lines.push(format!("Health (SMART)     : {h:.0}% remaining"));
            }
        }
        None => lines.push(
            if is_ru {
                "Здоровье (SMART)   : Нет данных"
            } else {
                "Health (SMART)     : N/A"
            }
            .to_string(),
        ),
    }
    if let Some(u) = smart.percentage_used {
        if is_ru {
            lines.push(format!("Износ (Used)       : {u}%"));
        } else {
            lines.push(format!("Percentage Used    : {u}%"));
        }
    }
    match smart.power_on_hours {
        Some(h) => {
            if is_ru {
                lines.push(format!(
                    "Наработка          : {h} {hr_u} ({:.1} {day_u})",
                    h as f64 / 24.0
                ));
            } else {
                lines.push(format!(
                    "Power-On Hours     : {h} {hr_u} ({:.1} {day_u})",
                    h as f64 / 24.0
                ));
            }
        }
        None => lines.push(
            if is_ru {
                "Наработка          : Нет данных"
            } else {
                "Power-On Hours     : N/A"
            }
            .to_string(),
        ),
    }
    if let Some(c) = smart.power_cycles {
        if is_ru {
            lines.push(format!("Включений          : {c}"));
        } else {
            lines.push(format!("Power Cycles       : {c}"));
        }
    }
    if let Some(r) = read_tb {
        if is_ru {
            lines.push(format!("Прочитано всего    : {r:.2} {tb_u}"));
        } else {
            lines.push(format!("Total Read         : {r:.2} {tb_u}"));
        }
    }
    if let Some(sp) = smart.available_spare_pct {
        if is_ru {
            lines.push(format!("Резервные блоки    : {sp}%"));
        } else {
            lines.push(format!("Available Spare    : {sp}%"));
        }
    }
    if let Some(us) = smart.unsafe_shutdowns {
        if is_ru {
            lines.push(format!("Аварийные откл.    : {us}"));
        } else {
            lines.push(format!("Unsafe Shutdowns   : {us}"));
        }
    }
    if let Some(me) = smart.media_errors {
        if is_ru {
            lines.push(format!("Ошибки носителя    : {me}"));
        } else {
            lines.push(format!("Media Errors       : {me}"));
        }
    }
    if let Some(rs) = smart.reallocated_sectors {
        if is_ru {
            lines.push(format!("Переназнач. сект.  : {rs}"));
        } else {
            lines.push(format!("Reallocated Sect.  : {rs}"));
        }
    }
    if let Some(ps) = smart.pending_sectors {
        if is_ru {
            lines.push(format!("Нестабильн. сект.  : {ps}"));
        } else {
            lines.push(format!("Pending Sectors    : {ps}"));
        }
    }

    if !smart.messages.is_empty() {
        lines.push(String::new());
        lines.push(
            if is_ru {
                "--- СООБЩЕНИЯ SMARTCTL ---"
            } else {
                "--- SMARTCTL MESSAGES ---"
            }
            .to_string(),
        );
        for m in &smart.messages {
            lines.push(format!("• {m}"));
        }
    }

    if rated_tbw_tb.is_none() || !smart.smartctl_ok {
        let access_denied = smart
            .messages
            .iter()
            .any(|m| m.contains("Error=5") || m.to_ascii_lowercase().contains("access is denied"));
        lines.push(String::new());
        lines.push(if is_ru { "--- ПОДСКАЗКА ---" } else { "--- HINT ---" }.to_string());
        if access_denied {
            if is_ru {
                lines.push(
                    "Windows отклонила доступ к этому накопителю (Error=5 / Access Denied)."
                        .to_string(),
                );
                lines.push(
                    "Чтобы читать S.M.A.R.T. внешних USB-дисков и видеть диски в Проводнике,"
                        .to_string(),
                );
                lines.push("запустите run_as_system.bat (режим NT AUTHORITY\\SYSTEM).".to_string());
            } else {
                lines.push(
                    "Windows denied access to this drive (Error=5 / Access Denied).".to_string(),
                );
                lines.push(
                    "To read S.M.A.R.T. from external USB drives while keeping them visible in Explorer,"
                        .to_string(),
                );
                lines.push("run run_as_system.bat (NT AUTHORITY\\SYSTEM mode).".to_string());
            }
        } else if is_ru {
            lines.push(
                "Вы можете вручную задать паспортный TBW (rated_tbw_tb) или тип моста".to_string(),
            );
            lines.push(
                "smartctl (smartctl_type, например \"sat\" для USB-бокса) в файле config.json."
                    .to_string(),
            );
        } else {
            lines.push(
                "You can manually set rated_tbw_tb or the smartctl bridge type".to_string(),
            );
            lines.push(
                "(smartctl_type, e.g. \"sat\" for USB enclosures) in config.json.".to_string(),
            );
        }
    }

    lines.push(String::new());
    lines.push(sep.to_string());
    if is_ru {
        lines.push(format!(
            "Обновлено: {}  |  Интервал: {refresh_interval_secs} {sec_u}",
            now.format("%Y-%m-%d %H:%M:%S")
        ));
    } else {
        lines.push(format!(
            "Updated: {}  |  Interval: {refresh_interval_secs} {sec_u}",
            now.format("%Y-%m-%d %H:%M:%S")
        ));
    }
    lines.push(sep.to_string());

    // UTF-8 BOM + CRLF for flawless Unicode rendering in Windows Notepad.
    format!("\u{FEFF}{}\r\n", lines.join("\r\n"))
}

fn render_bar(pct: f64, width: usize) -> String {
    let clamped = pct.clamp(0.0, 100.0);
    let filled = ((clamped / 100.0) * width as f64).round() as usize;
    let filled = filled.min(width);
    let empty = width - filled;
    format!(
        "[{}{}] {clamped:.1}%",
        "█".repeat(filled),
        "░".repeat(empty)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disks::LogicalVolume;
    use chrono::TimeZone;

    fn mock_disk() -> PhysicalDiskInfo {
        PhysicalDiskInfo {
            disk_number: 1,
            device_path: r"\\.\PHYSICALDRIVE1".to_string(),
            model: "CT1000P3PSSD8".to_string(),
            serial: "SER123".to_string(),
            bus_type: "NVMe".to_string(),
            size_bytes: 1_000_204_886_016,
            logical_drives: vec![LogicalVolume {
                letter: 'C',
                volume_label: "SSD 1024GB".to_string(),
            }],
        }
    }

    #[test]
    fn test_tbw_snapshot_scaling_and_label() {
        let disk = mock_disk();
        let smart = SmartData {
            smartctl_ok: true,
            smart_passed: Some(true),
            model: Some("CT1000P3PSSD8".into()),
            serial: Some("SER123".into()),
            temperature_c: Some(42),
            power_on_hours: Some(1000),
            percentage_used: Some(6),
            smart_health_remaining_pct: Some(94.0),
            bytes_written: Some(36_000_000_000_000), // 36 TB
            written_source: Some("NVMe data_units_written".into()),
            ..Default::default()
        };
        let ov = DriveOverride {
            rated_tbw_tb: Some(600.0),
            ..Default::default()
        };
        let cfg = Config::default();
        let now = Local.with_ymd_and_hms(2026, 12, 19, 12, 0, 0).unwrap();

        let snap = build_drive_snapshot(&disk, &smart, Some(&ov), &cfg, 'X', now, Lang::Ru);
        assert_eq!(snap.volume_label, "TBW C: (94%) | 42°C");
        assert_eq!(snap.total_bytes, 600 * TIB);
        assert_eq!(snap.free_bytes, 564 * TIB);
        assert_eq!(snap.display_pct, Some(94));

        let text = String::from_utf8(snap.report_bytes.to_vec()).unwrap();
        assert!(text.starts_with('\u{FEFF}'));
        assert!(text.contains("\r\n"));
        assert!(text.contains("CT1000P3PSSD8"));
        assert!(text.contains("SER123"));
        assert!(text.contains("36.00 ТБ"));
        assert!(text.contains("564.00 ТБ"));
        assert!(text.contains("42 °C"));
        assert!(text.contains("1000 ч"));
    }

    #[test]
    fn test_english_report_generation() {
        let disk = mock_disk();
        let smart = SmartData {
            smartctl_ok: true,
            smart_passed: Some(true),
            model: Some("CT1000P3PSSD8".into()),
            serial: Some("SER123".into()),
            temperature_c: Some(42),
            power_on_hours: Some(1000),
            percentage_used: Some(6),
            smart_health_remaining_pct: Some(94.0),
            bytes_written: Some(36_000_000_000_000),
            written_source: Some("NVMe data_units_written".into()),
            ..Default::default()
        };
        let ov = DriveOverride {
            rated_tbw_tb: Some(600.0),
            ..Default::default()
        };
        let cfg = Config::default();
        let now = Local.with_ymd_and_hms(2026, 12, 19, 12, 0, 0).unwrap();

        let snap = build_drive_snapshot(&disk, &smart, Some(&ov), &cfg, 'X', now, Lang::En);
        let text = String::from_utf8(snap.report_bytes.to_vec()).unwrap();
        assert!(text.contains("S.M.A.R.T. & TBW SUMMARY"));
        assert!(text.contains("Total Written"));
        assert!(text.contains("Remaining TBW"));
        assert!(text.contains("1 TB on virtual drive = 1 TB of TBW endurance"));
        assert!(text.contains("Power-On Hours"));
        assert!(text.contains("Updated:"));
    }

    #[test]
    fn test_label_truncation_utf16() {
        let long = "TBW VERY_LONG_CUSTOM_DRIVE_LABEL (100%) | 45°C";
        let truncated = truncate_utf16_chars(long, 32);
        assert!(truncated.encode_utf16().count() <= 32);
    }

    #[test]
    fn test_unknown_smart_defaults_to_full_free_bar() {
        let disk = mock_disk();
        let smart = SmartData::default();
        let cfg = Config::default();
        let now = Local.with_ymd_and_hms(2026, 12, 19, 12, 0, 0).unwrap();

        let snap = build_drive_snapshot(&disk, &smart, None, &cfg, 'Z', now, Lang::Ru);
        assert_eq!(snap.volume_label, "TBW C: (N/A) | --°C");
        assert_eq!(snap.total_bytes, 100 * TIB);
        assert_eq!(snap.free_bytes, 100 * TIB);
    }
}
