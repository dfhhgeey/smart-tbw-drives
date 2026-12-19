use std::mem::size_of;
use std::path::PathBuf;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
use windows_sys::Win32::Security::{
    GetSecurityDescriptorLength, GetTokenInformation, TokenElevation, PSECURITY_DESCRIPTOR,
    SECURITY_ATTRIBUTES, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Console::{SetConsoleCP, SetConsoleOutputCP};
use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, OpenEventW, OpenProcessToken, SetEvent, WaitForSingleObject,
    EVENT_MODIFY_STATE, INFINITE,
};
use windows_sys::Win32::UI::Shell::{
    FOLDERID_ComputerFolder, SHChangeNotify, SHCNE_UPDATEDIR, SHCNE_UPDATEITEM, SHCNF_IDLIST,
    SHCNF_PATHW,
};

#[link(name = "shell32")]
extern "system" {
    fn SHGetKnownFolderIDList(
        rfid: *const windows_sys::core::GUID,
        dwflags: u32,
        htoken: HANDLE,
        ppidl: *mut *mut std::ffi::c_void,
    ) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetUserDefaultUILanguage() -> u16;
}

/// Detects the user's Windows UI language: returns `Lang::Ru` for Russian (primary lang ID 0x19),
/// otherwise `Lang::En`.
pub fn detect_system_lang() -> crate::config::Lang {
    let lang_id = unsafe { GetUserDefaultUILanguage() };
    if (lang_id & 0x03FF) == 0x19 {
        crate::config::Lang::Ru
    } else {
        crate::config::Lang::En
    }
}

const SDDL_REVISION_1: u32 = 1;

pub fn enable_utf8_console() {
    unsafe {
        SetConsoleOutputCP(65001);
        SetConsoleCP(65001);
    }
}

pub fn is_elevated() -> bool {
    unsafe {
        let mut token: HANDLE = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut ret_len: u32 = 0;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            (&mut elevation as *mut TOKEN_ELEVATION).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        );
        CloseHandle(token);
        ok != 0 && elevation.TokenIsElevated != 0
    }
}

pub fn is_system_account() -> bool {
    std::env::var("USERNAME")
        .map(|u| {
            let up = u.trim().to_ascii_uppercase();
            up == "SYSTEM" || up.ends_with('$')
        })
        .unwrap_or(false)
}

pub struct StopEvent(HANDLE);

unsafe impl Send for StopEvent {}

impl StopEvent {
    pub fn wait(&self) -> bool {
        unsafe { WaitForSingleObject(self.0, INFINITE) == WAIT_OBJECT_0 }
    }
}

impl Drop for StopEvent {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CloseHandle(self.0) };
        }
    }
}

const STOP_EVENT_GLOBAL: &str = r"Global\SmartTbwDrivesStop";
const STOP_EVENT_LOCAL: &str = r"Local\SmartTbwDrivesStop";

pub fn create_stop_event() -> Option<StopEvent> {
    // Grant EVENT_MODIFY_STATE + SYNCHRONIZE to Everyone so `--stop` / stop_system.bat can signal cleanly.
    let sddl = to_wide("D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x00100002;;;WD)");
    let mut sd: PSECURITY_DESCRIPTOR = null_mut();
    let mut sd_len: u32 = 0;
    let has_sd = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            &mut sd_len,
        ) != 0
            && !sd.is_null()
    };
    let sa = if has_sd {
        Some(SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        })
    } else {
        None
    };
    let sa_ptr = sa.as_ref().map(|s| s as *const _).unwrap_or(null());

    let mut result = None;
    for name in [STOP_EVENT_GLOBAL, STOP_EVENT_LOCAL] {
        let name_w = to_wide(name);
        let h = unsafe { CreateEventW(sa_ptr, 1, 0, name_w.as_ptr()) };
        if !h.is_null() {
            result = Some(StopEvent(h));
            break;
        }
    }

    if has_sd {
        unsafe { LocalFree(sd) };
    }
    result
}

pub fn signal_stop_event() -> bool {
    let mut signaled = false;
    for name in [STOP_EVENT_GLOBAL, STOP_EVENT_LOCAL] {
        let name_w = to_wide(name);
        let h = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name_w.as_ptr()) };
        if !h.is_null() {
            let ok = unsafe { SetEvent(h) } != 0;
            unsafe { CloseHandle(h) };
            if ok {
                signaled = true;
            }
        }
    }
    signaled
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn read_reg_install_dir(subkey: &str) -> Option<PathBuf> {
    let subkey_w = to_wide(subkey);
    let value_w = to_wide("InstallDir");
    let mut buf = [0u16; 512];
    let mut size = (buf.len() * size_of::<u16>()) as u32;

    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            subkey_w.as_ptr(),
            value_w.as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            buf.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status != 0 {
        return None;
    }
    let u16_len = (size as usize) / size_of::<u16>();
    let end = buf[..u16_len]
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(u16_len);
    let s = String::from_utf16_lossy(&buf[..end]).trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(PathBuf::from(s))
    }
}

fn winfsp_dll_name() -> &'static str {
    if cfg!(target_arch = "x86_64") {
        "winfsp-x64.dll"
    } else if cfg!(target_arch = "x86") {
        "winfsp-x86.dll"
    } else if cfg!(target_arch = "aarch64") {
        "winfsp-a64.dll"
    } else {
        "winfsp-x64.dll"
    }
}

pub fn find_winfsp_dll() -> Option<PathBuf> {
    let dll = winfsp_dll_name();

    for key in [r"SOFTWARE\WOW6432Node\WinFsp", r"SOFTWARE\WinFsp"] {
        if let Some(dir) = read_reg_install_dir(key) {
            let candidate = dir.join("bin").join(dll);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    for base in [r"C:\Program Files (x86)\WinFsp", r"C:\Program Files\WinFsp"] {
        let candidate = PathBuf::from(base).join("bin").join(dll);
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    None
}

/// Builds a self-relative Windows Security Descriptor granting:
/// - SYSTEM: Full Access
/// - Administrators: Full Access
/// - Everyone: Read + Execute (read-only)
pub fn build_readonly_sddl_sd() -> Result<Vec<u8>, String> {
    let sddl = to_wide("O:BAG:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FRFX;;;WD)");
    let mut sd: PSECURITY_DESCRIPTOR = null_mut();
    let mut sd_len: u32 = 0;

    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            &mut sd_len,
        )
    };
    if ok == 0 || sd.is_null() {
        return Err("ConvertStringSecurityDescriptorToSecurityDescriptorW failed".to_string());
    }

    let len = unsafe { GetSecurityDescriptorLength(sd) } as usize;
    let slice = unsafe { std::slice::from_raw_parts(sd.cast::<u8>(), len) };
    let owned = slice.to_vec();

    unsafe {
        LocalFree(sd);
    }

    Ok(owned)
}

pub fn notify_drive_updated(letter: char) {
    let path_w = to_wide(&format!("{letter}:\\"));
    unsafe {
        SHChangeNotify(
            SHCNE_UPDATEITEM as i32,
            SHCNF_PATHW,
            path_w.as_ptr().cast(),
            null(),
        );
        SHChangeNotify(
            SHCNE_UPDATEDIR as i32,
            SHCNF_PATHW,
            path_w.as_ptr().cast(),
            null(),
        );
    }
}

pub fn notify_this_pc_updated() {
    unsafe {
        let mut pidl = null_mut();
        if SHGetKnownFolderIDList(&FOLDERID_ComputerFolder, 0, null_mut(), &mut pidl) == 0
            && !pidl.is_null()
        {
            SHChangeNotify(SHCNE_UPDATEDIR as i32, SHCNF_IDLIST, pidl.cast(), null());
            CoTaskMemFree(pidl.cast());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_build_readonly_sddl_sd() {
        let sd = build_readonly_sddl_sd().expect("SDDL SD must build");
        assert!(sd.len() >= 20);
    }
}
