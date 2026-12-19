use std::collections::{BTreeMap, HashSet};
use std::ffi::CStr;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
    FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::Ioctl::{
    IOCTL_DISK_GET_LENGTH_INFO, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery,
    StorageDeviceProperty, STORAGE_DEVICE_DESCRIPTOR, STORAGE_PROPERTY_QUERY, VOLUME_DISK_EXTENTS,
};
use windows_sys::Win32::System::IO::DeviceIoControl;

/// `CTL_CODE(IOCTL_VOLUME_BASE /* 0x56 */, 0, METHOD_BUFFERED, FILE_ANY_ACCESS)`
const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x0056_0000;

const DRIVE_REMOVABLE_TYPE: u32 = 2;
const DRIVE_FIXED_TYPE: u32 = 3;

#[derive(Debug, Clone)]
pub struct LogicalVolume {
    pub letter: char,
    pub volume_label: String,
}

#[derive(Debug, Clone)]
pub struct PhysicalDiskInfo {
    pub disk_number: u32,
    pub device_path: String,
    pub model: String,
    pub serial: String,
    pub bus_type: String,
    pub size_bytes: u64,
    pub logical_drives: Vec<LogicalVolume>,
}

impl PhysicalDiskInfo {
    pub fn primary_letter(&self) -> Option<char> {
        self.logical_drives.first().map(|v| v.letter)
    }

    pub fn display_tag(&self, custom_label: Option<&str>) -> String {
        if let Some(custom) = custom_label {
            let trimmed = custom.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        if let Some(letter) = self.primary_letter() {
            format!("{letter}:")
        } else {
            format!("PD{}", self.disk_number)
        }
    }

    pub fn logical_letters_display(&self) -> String {
        if self.logical_drives.is_empty() {
            "(без буквы)".to_string()
        } else {
            self.logical_drives
                .iter()
                .map(|v| format!("{}:", v.letter))
                .collect::<Vec<_>>()
                .join(", ")
        }
    }

    pub fn real_volume_label(&self) -> String {
        self.logical_drives
            .first()
            .map(|v| v.volume_label.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_default()
    }
}

pub fn occupied_drive_letters() -> HashSet<char> {
    let mut set = HashSet::new();
    let mask = unsafe { GetLogicalDrives() };
    for i in 0..26u32 {
        if (mask & (1 << i)) != 0 {
            if let Some(ch) = char::from_u32('A' as u32 + i) {
                set.insert(ch);
            }
        }
    }
    set
}

pub fn discover_physical_disks() -> Vec<PhysicalDiskInfo> {
    let mut disks: BTreeMap<u32, PhysicalDiskInfo> = BTreeMap::new();

    // Probe physical drives 0..31 directly via Win32 IOCTLs.
    for idx in 0..32u32 {
        if let Some(info) = probe_physical_drive(idx) {
            disks.insert(idx, info);
        }
    }

    // Enumerate logical volumes and attach them to their physical disk number.
    let mask = unsafe { GetLogicalDrives() };
    for i in 0..26u32 {
        if (mask & (1 << i)) == 0 {
            continue;
        }
        let letter = match char::from_u32('A' as u32 + i) {
            Some(c) => c,
            None => continue,
        };
        let root_w = to_wide(&format!("{letter}:\\"));
        let drive_type = unsafe { GetDriveTypeW(root_w.as_ptr()) };
        if drive_type != DRIVE_FIXED_TYPE && drive_type != DRIVE_REMOVABLE_TYPE {
            continue;
        }

        let volume_label = query_volume_label(letter).unwrap_or_default();
        if let Some(disk_num) = query_volume_disk_number(letter) {
            let entry = disks.entry(disk_num).or_insert_with(|| PhysicalDiskInfo {
                disk_number: disk_num,
                device_path: format!(r"\\.\PHYSICALDRIVE{disk_num}"),
                model: String::new(),
                serial: String::new(),
                bus_type: "Unknown".to_string(),
                size_bytes: 0,
                logical_drives: Vec::new(),
            });
            entry.logical_drives.push(LogicalVolume {
                letter,
                volume_label,
            });
        }
    }

    let mut result: Vec<PhysicalDiskInfo> = disks.into_values().collect();
    for disk in &mut result {
        disk.logical_drives.sort_by_key(|v| v.letter);
        if disk.size_bytes == 0 {
            let total: u64 = disk
                .logical_drives
                .iter()
                .filter_map(|v| query_volume_total_bytes(v.letter))
                .sum();
            if total > 0 {
                disk.size_bytes = total;
            }
        }
    }

    // Sort by primary drive letter (C, D, E, ...), then unlettered disks by disk_number.
    result.sort_by_key(|d| match d.primary_letter() {
        Some(ch) => (0u8, ch as u32, d.disk_number),
        None => (1u8, 0u32, d.disk_number),
    });

    result
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn query_volume_label(letter: char) -> Option<String> {
    let root_w = to_wide(&format!("{letter}:\\"));
    let mut name_buf = [0u16; 260];
    let ok = unsafe {
        GetVolumeInformationW(
            root_w.as_ptr(),
            name_buf.as_mut_ptr(),
            name_buf.len() as u32,
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            0,
        )
    };
    if ok == 0 {
        return None;
    }
    let len = name_buf.iter().position(|&c| c == 0).unwrap_or(name_buf.len());
    Some(String::from_utf16_lossy(&name_buf[..len]).trim().to_string())
}

fn query_volume_total_bytes(letter: char) -> Option<u64> {
    let root_w = to_wide(&format!("{letter}:\\"));
    let mut total_bytes: u64 = 0;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            root_w.as_ptr(),
            null_mut(),
            &mut total_bytes,
            null_mut(),
        )
    };
    if ok == 0 || total_bytes == 0 {
        None
    } else {
        Some(total_bytes)
    }
}

fn query_volume_disk_number(letter: char) -> Option<u32> {
    let path_w = to_wide(&format!(r"\\.\{letter}:"));
    let handle = unsafe {
        CreateFileW(
            path_w.as_ptr(),
            0, // metadata-only access, works without admin on Windows
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null(),
            OPEN_EXISTING,
            0,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return None;
    }

    let mut extents: VOLUME_DISK_EXTENTS = unsafe { zeroed() };
    let mut bytes_returned: u32 = 0;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
            null(),
            0,
            (&mut extents as *mut VOLUME_DISK_EXTENTS).cast(),
            size_of::<VOLUME_DISK_EXTENTS>() as u32,
            &mut bytes_returned,
            null_mut(),
        )
    };
    unsafe { CloseHandle(handle) };

    if ok == 0 || extents.NumberOfDiskExtents == 0 {
        return None;
    }
    Some(extents.Extents[0].DiskNumber)
}

fn probe_physical_drive(disk_number: u32) -> Option<PhysicalDiskInfo> {
    let device_path = format!(r"\\.\PHYSICALDRIVE{disk_number}");
    let path_w = to_wide(&device_path);
    let handle = unsafe {
        CreateFileW(
            path_w.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null(),
            OPEN_EXISTING,
            0,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return None;
    }

    let (model, serial, bus_type) = query_storage_descriptor(handle).unwrap_or_else(|| {
        (
            format!("PhysicalDrive {disk_number}"),
            String::new(),
            "Unknown".to_string(),
        )
    });
    let size_bytes = query_disk_length(handle).unwrap_or(0);

    unsafe { CloseHandle(handle) };

    Some(PhysicalDiskInfo {
        disk_number,
        device_path,
        model,
        serial,
        bus_type,
        size_bytes,
        logical_drives: Vec::new(),
    })
}

fn query_storage_descriptor(handle: windows_sys::Win32::Foundation::HANDLE) -> Option<(String, String, String)> {
    let mut query: STORAGE_PROPERTY_QUERY = unsafe { zeroed() };
    query.PropertyId = StorageDeviceProperty;
    query.QueryType = PropertyStandardQuery;

    let mut buffer = vec![0u8; 4096];
    let mut bytes_returned: u32 = 0;

    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            (&query as *const STORAGE_PROPERTY_QUERY).cast(),
            size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            buffer.as_mut_ptr().cast(),
            buffer.len() as u32,
            &mut bytes_returned,
            null_mut(),
        )
    };
    if ok == 0 || (bytes_returned as usize) < size_of::<STORAGE_DEVICE_DESCRIPTOR>() {
        return None;
    }

    let valid = &buffer[..bytes_returned as usize];
    let desc = unsafe { &*(valid.as_ptr() as *const STORAGE_DEVICE_DESCRIPTOR) };

    let vendor = read_c_string_at(valid, desc.VendorIdOffset);
    let product = read_c_string_at(valid, desc.ProductIdOffset);
    let serial = read_c_string_at(valid, desc.SerialNumberOffset);

    let model = match (vendor.is_empty(), product.is_empty()) {
        (false, false) => {
            if product
                .to_ascii_lowercase()
                .starts_with(&vendor.to_ascii_lowercase())
            {
                product
            } else {
                format!("{vendor} {product}")
            }
        }
        (true, false) => product,
        (false, true) => vendor,
        (true, true) => String::new(),
    };

    let bus_type = bus_type_name(desc.BusType).to_string();
    Some((clean_string(&model), clean_string(&serial), bus_type))
}

fn query_disk_length(handle: windows_sys::Win32::Foundation::HANDLE) -> Option<u64> {
    let mut length: i64 = 0;
    let mut bytes_returned: u32 = 0;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_DISK_GET_LENGTH_INFO,
            null(),
            0,
            (&mut length as *mut i64).cast(),
            size_of::<i64>() as u32,
            &mut bytes_returned,
            null_mut(),
        )
    };
    if ok == 0 || length < 0 {
        return None;
    }
    Some(length as u64)
}

fn read_c_string_at(buf: &[u8], offset: u32) -> String {
    let off = offset as usize;
    if off == 0 || off >= buf.len() {
        return String::new();
    }
    let slice = &buf[off..];
    match CStr::from_bytes_until_nul(slice) {
        Ok(c) => clean_string(&c.to_string_lossy()),
        Err(_) => clean_string(&String::from_utf8_lossy(slice)),
    }
}

fn clean_string(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn bus_type_name(bus_type: i32) -> &'static str {
    match bus_type {
        1 => "SCSI",
        2 => "ATAPI",
        3 => "ATA",
        4 => "1394",
        5 => "SSA",
        6 => "Fibre",
        7 => "USB",
        8 => "RAID",
        9 => "iSCSI",
        10 => "SAS",
        11 => "SATA",
        12 => "SD",
        13 => "MMC",
        14 => "Virtual",
        15 => "FileBackedVirtual",
        16 => "Spaces",
        17 => "NVMe",
        18 => "SCM",
        19 => "UFS",
        _ => "Unknown",
    }
}
