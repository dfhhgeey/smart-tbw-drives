use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::DriveOverride;
use crate::disks::PhysicalDiskInfo;

#[derive(Debug, Clone, Default)]
pub struct SmartData {
    pub queried_device: Option<String>,
    pub queried_type: Option<String>,
    pub smartctl_ok: bool,
    pub smart_passed: Option<bool>,
    pub model: Option<String>,
    pub serial: Option<String>,
    pub firmware: Option<String>,
    pub protocol: Option<String>,
    pub capacity_bytes: Option<u64>,
    pub temperature_c: Option<i32>,
    pub power_on_hours: Option<u64>,
    pub power_cycles: Option<u64>,
    pub percentage_used: Option<u64>,
    pub smart_health_remaining_pct: Option<f64>,
    pub bytes_written: Option<u128>,
    pub written_source: Option<String>,
    pub bytes_read: Option<u128>,
    pub available_spare_pct: Option<u64>,
    pub unsafe_shutdowns: Option<u64>,
    pub media_errors: Option<u64>,
    pub reallocated_sectors: Option<u64>,
    pub pending_sectors: Option<u64>,
    pub messages: Vec<String>,
}

impl SmartData {
    pub fn has_health_or_attributes(&self) -> bool {
        self.bytes_written.is_some()
            || self.percentage_used.is_some()
            || self.smart_health_remaining_pct.is_some()
            || self.temperature_c.is_some()
            || self.power_on_hours.is_some()
    }
}

pub fn find_smartctl(config_path: Option<&str>) -> Option<PathBuf> {
    if let Some(p) = config_path {
        let trimmed = p.trim();
        if !trimmed.is_empty() {
            let pb = PathBuf::from(trimmed);
            if pb.is_file() {
                return Some(pb);
            }
        }
    }

    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("smartctl.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    let defaults = [
        r"C:\Program Files\smartmontools\bin\smartctl.exe",
        r"C:\Program Files (x86)\smartmontools\bin\smartctl.exe",
    ];
    for path in defaults {
        let pb = PathBuf::from(path);
        if pb.is_file() {
            return Some(pb);
        }
    }

    None
}

pub fn query_drive_smart(
    smartctl: &Path,
    disk: &PhysicalDiskInfo,
    ov: Option<&DriveOverride>,
) -> SmartData {
    let default_dev = format!("/dev/pd{}", disk.disk_number);
    let written_unit_override = ov.and_then(|o| o.written_unit_bytes);

    let mut attempts: Vec<(String, Option<String>)> = Vec::new();

    if let Some(o) = ov {
        let custom_dev = o
            .smartctl_device
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let custom_type = o
            .smartctl_type
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if custom_dev.is_some() || custom_type.is_some() {
            attempts.push((custom_dev.unwrap_or_else(|| default_dev.clone()), custom_type));
        }
    }

    // Standard auto-detect attempt.
    attempts.push((default_dev.clone(), None));

    // Fallback bridge types commonly needed for USB enclosures.
    for bridge in [
        "sat",
        "sat,12",
        "sntjmicron",
        "sntrealtek",
        "sntasmedia",
        "nvme",
    ] {
        attempts.push((default_dev.clone(), Some(bridge.to_string())));
    }

    let mut best: Option<SmartData> = None;

    for (device, dtype) in attempts {
        let mut cmd = Command::new(smartctl);
        cmd.args(["-i", "-A", "-H", "-l", "devstat", "--json"]);
        if let Some(ref t) = dtype {
            cmd.args(["-d", t]);
        }
        cmd.arg(&device);

        let output = match cmd.output() {
            Ok(out) => out,
            Err(e) => {
                let mut err_data = SmartData::default();
                err_data.queried_device = Some(device);
                err_data.queried_type = dtype;
                err_data
                    .messages
                    .push(format!("Не удалось запустить smartctl: {e}"));
                return err_data;
            }
        };

        // Note: smartctl uses a bitmask exit code; bits 2..7 can be set even when JSON is valid.
        let stdout = String::from_utf8_lossy(&output.stdout);
        let trimmed = stdout.trim();
        if trimmed.is_empty() {
            if best.is_none() {
                let mut data = SmartData::default();
                data.queried_device = Some(device);
                data.queried_type = dtype;
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                if !stderr.is_empty() {
                    data.messages.push(stderr);
                } else {
                    data.messages
                        .push(format!("Пустой ответ smartctl (код {:?})", output.status.code()));
                }
                best = Some(data);
            }
            continue;
        }

        let json: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                if best.is_none() {
                    let mut data = SmartData::default();
                    data.queried_device = Some(device);
                    data.queried_type = dtype;
                    data.messages.push(format!("Ошибка разбора JSON от smartctl: {e}"));
                    best = Some(data);
                }
                continue;
            }
        };

        let mut parsed = parse_smartctl_json(&json, written_unit_override);
        parsed.queried_device = Some(device);
        parsed.queried_type = dtype.clone();

        if parsed.has_health_or_attributes() {
            parsed.smartctl_ok = true;
            return parsed;
        }

        let is_better = match &best {
            None => true,
            Some(prev) => {
                (parsed.model.is_some() && prev.model.is_none())
                    || (parsed.smart_passed.is_some() && prev.smart_passed.is_none())
            }
        };
        if is_better {
            best = Some(parsed);
        }

        // For non-USB internal drives, avoid unnecessary extra bridge probes if model/smart was already read
        // and the device explicitly reported it doesn't support SMART.
        if dtype.is_none() && disk.bus_type != "USB" && disk.bus_type != "SCSI" {
            if let Some(ref b) = best {
                if b.model.is_some() && b.smart_passed.is_some() {
                    break;
                }
            }
        }
    }

    best.unwrap_or_default()
}

pub fn parse_smartctl_json(json: &Value, written_unit_override: Option<u64>) -> SmartData {
    let mut out = SmartData::default();

    out.model = get_str(json, &["model_name"]);
    out.serial = get_str(json, &["serial_number"]);
    out.firmware = get_str(json, &["firmware_version"]);
    out.protocol = get_str(json, &["device", "protocol"]);
    out.capacity_bytes = json
        .pointer("/user_capacity/bytes")
        .and_then(Value::as_u64);
    let logical_block_size = json
        .get("logical_block_size")
        .and_then(Value::as_u64)
        .filter(|&v| v > 0)
        .unwrap_or(512) as u128;

    out.smart_passed = json
        .pointer("/smart_status/passed")
        .and_then(Value::as_bool);

    // Collect smartctl messages
    if let Some(msgs) = json.pointer("/smartctl/messages").and_then(Value::as_array) {
        for m in msgs {
            if let Some(s) = m.get("string").and_then(Value::as_str) {
                let s = s.trim();
                if !s.is_empty() {
                    out.messages.push(s.to_string());
                }
            }
        }
    }

    // NVMe SMART/Health Information Log
    if let Some(nvme) = json.get("nvme_smart_health_information_log") {
        out.temperature_c = nvme.get("temperature").and_then(Value::as_i64).map(|v| v as i32);
        out.power_on_hours = nvme.get("power_on_hours").and_then(Value::as_u64);
        out.power_cycles = nvme.get("power_cycles").and_then(Value::as_u64);
        out.available_spare_pct = nvme.get("available_spare").and_then(Value::as_u64);
        out.unsafe_shutdowns = nvme.get("unsafe_shutdowns").and_then(Value::as_u64);
        out.media_errors = nvme.get("media_errors").and_then(Value::as_u64);

        if let Some(pct_used) = nvme.get("percentage_used").and_then(Value::as_u64) {
            out.percentage_used = Some(pct_used);
            out.smart_health_remaining_pct = Some((100.0 - pct_used as f64).clamp(0.0, 100.0));
        }

        if let Some(duw) = nvme.get("data_units_written").and_then(Value::as_u64) {
            // NVMe specification: 1 data unit = 1000 * 512 bytes = 512,000 bytes
            out.bytes_written = Some(duw as u128 * 512_000u128);
            out.written_source = Some("NVMe data_units_written".to_string());
        }

        if let Some(dur) = nvme.get("data_units_read").and_then(Value::as_u64) {
            out.bytes_read = Some(dur as u128 * 512_000u128);
        }
    }

    // Top-level normalized fields (often present for both NVMe and ATA)
    if out.temperature_c.is_none() {
        out.temperature_c = json
            .pointer("/temperature/current")
            .and_then(Value::as_i64)
            .map(|v| v as i32);
    }
    if out.power_on_hours.is_none() {
        out.power_on_hours = json
            .pointer("/power_on_time/hours")
            .and_then(Value::as_u64);
    }
    if out.power_cycles.is_none() {
        out.power_cycles = json.get("power_cycle_count").and_then(Value::as_u64);
    }

    // ATA Device Statistics (modern SATA SSDs)
    if let Some(pages) = json
        .pointer("/ata_device_statistics/pages")
        .and_then(Value::as_array)
    {
        for page in pages {
            if let Some(table) = page.get("table").and_then(Value::as_array) {
                for entry in table {
                    let name = entry
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_ascii_lowercase();
                    let val = entry.get("value").and_then(Value::as_u64);
                    if let Some(v) = val {
                        if out.bytes_written.is_none() && name.contains("logical sectors written") {
                            out.bytes_written = Some(v as u128 * logical_block_size);
                            out.written_source =
                                Some("ATA devstat Logical Sectors Written".to_string());
                        }
                        if out.bytes_read.is_none() && name.contains("logical sectors read") {
                            out.bytes_read = Some(v as u128 * logical_block_size);
                        }
                        if out.percentage_used.is_none()
                            && name.contains("percentage used endurance indicator")
                        {
                            out.percentage_used = Some(v);
                            out.smart_health_remaining_pct =
                                Some((100.0 - v as f64).clamp(0.0, 100.0));
                        }
                    }
                }
            }
        }
    }

    // ATA SMART Attributes Table
    if let Some(attrs) = json
        .pointer("/ata_smart_attributes/table")
        .and_then(Value::as_array)
    {
        for attr in attrs {
            let id = match attr.get("id").and_then(Value::as_u64) {
                Some(v) => v,
                None => continue,
            };
            let name = attr
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_ascii_lowercase();
            let norm_value = attr.get("value").and_then(Value::as_u64);
            let raw_value = attr.pointer("/raw/value").and_then(Value::as_u64);

            match id {
                5 => {
                    if out.reallocated_sectors.is_none() {
                        out.reallocated_sectors = raw_value;
                    }
                }
                9 => {
                    if out.power_on_hours.is_none() {
                        out.power_on_hours = raw_value.map(|r| r & 0xFFFF_FFFF);
                    }
                }
                12 => {
                    if out.power_cycles.is_none() {
                        out.power_cycles = raw_value;
                    }
                }
                190 | 194 => {
                    if out.temperature_c.is_none() {
                        if let Some(raw) = raw_value {
                            let t = if raw > 1000 { (raw & 0xFF) as i32 } else { raw as i32 };
                            if (0..=150).contains(&t) {
                                out.temperature_c = Some(t);
                            }
                        }
                    }
                }
                197 => {
                    if out.pending_sectors.is_none() {
                        out.pending_sectors = raw_value;
                    }
                }
                241 | 246 => {
                    if out.bytes_written.is_none() {
                        if let Some(raw) = raw_value {
                            let mult = written_unit_override
                                .map(|m| m as u128)
                                .unwrap_or_else(|| infer_ata_written_unit(&name, logical_block_size));
                            out.bytes_written = Some(raw as u128 * mult);
                            out.written_source = Some(format!("ATA #{id} ({name})"));
                        }
                    }
                }
                242 => {
                    if out.bytes_read.is_none() {
                        if let Some(raw) = raw_value {
                            let mult = written_unit_override
                                .map(|m| m as u128)
                                .unwrap_or_else(|| infer_ata_written_unit(&name, logical_block_size));
                            out.bytes_read = Some(raw as u128 * mult);
                        }
                    }
                }
                233 => {
                    // Some SSDs expose #233 as Media_Wearout_Indicator (normalized health),
                    // others as Total_NAND_Writes_GiB (raw bytes written).
                    if name.contains("writes") && (name.contains("gib") || name.contains("gb")) {
                        if out.bytes_written.is_none() {
                            if let Some(raw) = raw_value {
                                let mult = written_unit_override
                                    .map(|m| m as u128)
                                    .unwrap_or_else(|| {
                                        infer_ata_written_unit(&name, logical_block_size)
                                    });
                                out.bytes_written = Some(raw as u128 * mult);
                                out.written_source = Some(format!("ATA #233 ({name})"));
                            }
                        }
                    } else if out.smart_health_remaining_pct.is_none() {
                        if let Some(v) = norm_value.filter(|&v| v <= 100) {
                            out.smart_health_remaining_pct = Some(v as f64);
                            out.percentage_used = Some(100 - v);
                        }
                    }
                }
                231 => {
                    if out.smart_health_remaining_pct.is_none()
                        && (name.contains("life") || name.contains("ssd"))
                    {
                        if let Some(v) = norm_value.filter(|&v| v <= 100) {
                            out.smart_health_remaining_pct = Some(v as f64);
                            out.percentage_used = Some(100 - v);
                        }
                    }
                }
                177 => {
                    if out.smart_health_remaining_pct.is_none() && name.contains("wear") {
                        if let Some(v) = norm_value.filter(|&v| v <= 100) {
                            out.smart_health_remaining_pct = Some(v as f64);
                            out.percentage_used = Some(100 - v);
                        }
                    }
                }
                169 => {
                    if out.smart_health_remaining_pct.is_none() {
                        if name.contains("life") {
                            if let Some(v) = norm_value.filter(|&v| v <= 100) {
                                out.smart_health_remaining_pct = Some(v as f64);
                                out.percentage_used = Some(100 - v);
                            }
                        } else if name == "unknown_attribute" && norm_value == Some(100) {
                            // Some budget SATA SSDs (e.g. SM2259XT) expose remaining life % in raw value of #169.
                            if let Some(r) = raw_value.filter(|&v| (1..=100).contains(&v)) {
                                out.smart_health_remaining_pct = Some(r as f64);
                                out.percentage_used = Some(100 - r);
                            }
                        }
                    }
                }
                202 => {
                    if out.smart_health_remaining_pct.is_none() {
                        if name.contains("used") {
                            if let Some(used) = raw_value.filter(|&v| v <= 100) {
                                out.percentage_used = Some(used);
                                out.smart_health_remaining_pct = Some((100 - used) as f64);
                            } else if let Some(v) = norm_value.filter(|&v| v <= 100) {
                                out.percentage_used = Some(100 - v);
                                out.smart_health_remaining_pct = Some(v as f64);
                            }
                        } else if let Some(v) = norm_value.filter(|&v| v <= 100) {
                            out.smart_health_remaining_pct = Some(v as f64);
                            out.percentage_used = Some(100 - v);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    if out.smart_health_remaining_pct.is_some()
        || out.bytes_written.is_some()
        || out.temperature_c.is_some()
        || out.power_on_hours.is_some()
    {
        out.smartctl_ok = true;
    }

    out
}

fn infer_ata_written_unit(lower_name: &str, logical_block_size: u128) -> u128 {
    if lower_name.contains("32mib") {
        33_554_432u128
    } else if lower_name.contains("gib") {
        1_073_741_824u128
    } else if lower_name.contains("gb") {
        1_000_000_000u128
    } else if lower_name.contains("mib") {
        1_048_576u128
    } else if lower_name.contains("mb") {
        1_000_000u128
    } else {
        logical_block_size
    }
}

fn get_str(root: &Value, path: &[&str]) -> Option<String> {
    let mut cur = root;
    for key in path {
        cur = cur.get(*key)?;
    }
    cur.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_parse_nvme_json() {
        let sample = json!({
            "device": { "protocol": "NVMe" },
            "model_name": "CT1000P3PSSD8",
            "serial_number": "244848B73C",
            "firmware_version": "P9CR40D",
            "user_capacity": { "bytes": 1000204886016u64 },
            "smart_status": { "passed": true },
            "temperature": { "current": 42 },
            "power_on_time": { "hours": 1234 },
            "power_cycle_count": 210,
            "nvme_smart_health_information_log": {
                "temperature": 42,
                "available_spare": 100,
                "percentage_used": 6,
                "data_units_read": 40_000_000u64,
                "data_units_written": 70_312_500u64,
                "power_cycles": 210,
                "power_on_hours": 1234,
                "unsafe_shutdowns": 5,
                "media_errors": 0
            }
        });

        let parsed = parse_smartctl_json(&sample, None);
        assert!(parsed.smartctl_ok);
        assert_eq!(parsed.smart_passed, Some(true));
        assert_eq!(parsed.model.as_deref(), Some("CT1000P3PSSD8"));
        assert_eq!(parsed.temperature_c, Some(42));
        assert_eq!(parsed.power_on_hours, Some(1234));
        assert_eq!(parsed.power_cycles, Some(210));
        assert_eq!(parsed.percentage_used, Some(6));
        assert_eq!(parsed.smart_health_remaining_pct, Some(94.0));
        // 70_312_500 * 512_000 = 36_000_000_000_000 bytes = 36.0 TB
        assert_eq!(parsed.bytes_written, Some(36_000_000_000_000u128));
        assert_eq!(parsed.available_spare_pct, Some(100));
        assert_eq!(parsed.unsafe_shutdowns, Some(5));
        assert_eq!(parsed.media_errors, Some(0));
    }

    #[test]
    fn test_parse_ata_gib_and_packed_temp() {
        let sample = json!({
            "device": { "protocol": "ATA" },
            "model_name": "SSD 512GB",
            "logical_block_size": 512,
            "smart_status": { "passed": true },
            "ata_smart_attributes": {
                "table": [
                    { "id": 5, "name": "Reallocated_Sector_Ct", "value": 100, "raw": { "value": 0 } },
                    { "id": 9, "name": "Power_On_Hours", "value": 100, "raw": { "value": 500 } },
                    { "id": 12, "name": "Power_Cycle_Count", "value": 100, "raw": { "value": 99 } },
                    { "id": 194, "name": "Temperature_Celsius", "value": 60, "raw": { "value": 0x002D_0015_0027u64 } },
                    { "id": 231, "name": "SSD_Life_Left", "value": 91, "raw": { "value": 9 } },
                    { "id": 241, "name": "Lifetime_Writes_GiB", "value": 100, "raw": { "value": 15000 } }
                ]
            }
        });

        let parsed = parse_smartctl_json(&sample, None);
        assert_eq!(parsed.temperature_c, Some(0x27)); // 39 C
        assert_eq!(parsed.power_on_hours, Some(500));
        assert_eq!(parsed.power_cycles, Some(99));
        assert_eq!(parsed.smart_health_remaining_pct, Some(91.0));
        assert_eq!(parsed.percentage_used, Some(9));
        assert_eq!(parsed.bytes_written, Some(15_000u128 * 1_073_741_824u128));
    }

    #[test]
    fn test_parse_ata_32mib_and_devstat() {
        let sample = json!({
            "logical_block_size": 512,
            "ata_device_statistics": {
                "pages": [
                    {
                        "name": "General Statistics",
                        "table": [
                            { "name": "Logical Sectors Written", "value": 10_000_000_000u64 }
                        ]
                    },
                    {
                        "name": "Solid State Device Statistics",
                        "table": [
                            { "name": "Percentage Used Endurance Indicator", "value": 12 }
                        ]
                    }
                ]
            }
        });
        let parsed = parse_smartctl_json(&sample, None);
        assert_eq!(parsed.bytes_written, Some(10_000_000_000u128 * 512u128));
        assert_eq!(parsed.percentage_used, Some(12));
        assert_eq!(parsed.smart_health_remaining_pct, Some(88.0));

        let sample_32 = json!({
            "ata_smart_attributes": {
                "table": [
                    { "id": 241, "name": "Host_Writes_32MiB", "value": 100, "raw": { "value": 1024 } }
                ]
            }
        });
        let p2 = parse_smartctl_json(&sample_32, None);
        assert_eq!(p2.bytes_written, Some(1024u128 * 33_554_432u128));
    }

    #[test]
    fn test_parse_hdd_without_tbw() {
        let sample = json!({
            "device": { "protocol": "ATA" },
            "model_name": "ST2000DM008",
            "smart_status": { "passed": true },
            "temperature": { "current": 34 },
            "power_on_time": { "hours": 9000 },
            "ata_smart_attributes": {
                "table": [
                    { "id": 5, "name": "Reallocated_Sector_Ct", "value": 100, "raw": { "value": 0 } },
                    { "id": 197, "name": "Current_Pending_Sector", "value": 100, "raw": { "value": 0 } }
                ]
            }
        });
        let parsed = parse_smartctl_json(&sample, None);
        assert!(parsed.smartctl_ok);
        assert_eq!(parsed.bytes_written, None);
        assert_eq!(parsed.percentage_used, None);
        assert_eq!(parsed.smart_health_remaining_pct, None);
        assert_eq!(parsed.temperature_c, Some(34));
    }

    #[test]
    fn test_parse_sm2259xt_gib_override_and_attr169() {
        let sample = json!({
            "device": { "protocol": "ATA" },
            "model_name": "SSD 512GB",
            "in_smartctl_database": false,
            "smart_status": { "passed": true },
            "temperature": { "current": 40 },
            "power_on_time": { "hours": 6912 },
            "power_cycle_count": 2453,
            "ata_smart_attributes": {
                "table": [
                    { "id": 169, "name": "Unknown_Attribute", "value": 100, "raw": { "value": 96 } },
                    { "id": 241, "name": "Total_LBAs_Written", "value": 100, "raw": { "value": 34246 } },
                    { "id": 242, "name": "Total_LBAs_Read", "value": 100, "raw": { "value": 47908 } }
                ]
            }
        });
        let parsed = parse_smartctl_json(&sample, Some(1_073_741_824));
        assert_eq!(parsed.smart_health_remaining_pct, Some(96.0));
        assert_eq!(parsed.percentage_used, Some(4));
        assert_eq!(parsed.bytes_written, Some(34246u128 * 1_073_741_824u128));
        assert_eq!(parsed.bytes_read, Some(47908u128 * 1_073_741_824u128));
        assert_eq!(parsed.temperature_c, Some(40));
    }
}
