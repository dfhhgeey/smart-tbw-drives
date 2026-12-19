use std::ffi::c_void;
use std::mem::{size_of, transmute, zeroed};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::{Arc, RwLock};

use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_READONLY,
};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

use crate::metrics::DriveSnapshot;

const STATUS_SUCCESS: i32 = 0;
const STATUS_NONCONTINUABLE_EXCEPTION: i32 = 0xC000_0025u32 as i32;
const STATUS_END_OF_FILE: i32 = 0xC000_0011u32 as i32;
const STATUS_OBJECT_NAME_NOT_FOUND: i32 = 0xC000_0034u32 as i32;
const STATUS_MEDIA_WRITE_PROTECTED: i32 = 0xC000_00A2u32 as i32;
const STATUS_BUFFER_TOO_SMALL: i32 = 0xC000_0023u32 as i32;
const STATUS_BUFFER_OVERFLOW: i32 = 0x8000_0005u32 as i32;
const STATUS_INVALID_DEVICE_REQUEST: i32 = 0xC000_0010u32 as i32;

const REPORT_FILE_NAME: &str = "smart_report.txt";
const SECTOR_SIZE: u64 = 4096;

// FSP_FSCTL_VOLUME_PARAMS V0 flags bitfield (uint32 at offset 36)
const VP_CASE_PRESERVED_NAMES: u32 = 1 << 1;
const VP_UNICODE_ON_DISK: u32 = 1 << 2;
const VP_READ_ONLY_VOLUME: u32 = 1 << 9;
const VP_POST_CLEANUP_WHEN_MODIFIED_ONLY: u32 = 1 << 10;
const VP_ALWAYS_USE_DOUBLE_BUFFERING: u32 = 1 << 12;
const VP_UM_FILE_CONTEXT_IS_USER_CONTEXT2: u32 = 1 << 16;

// FSP_FSCTL_VOLUME_PARAMS V1 flags bitfield
const VP1_VOLUME_INFO_TIMEOUT_VALID: u32 = 1 << 0;
const VP1_DIR_INFO_TIMEOUT_VALID: u32 = 1 << 1;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct FspFsctlVolumeParams {
    pub version: u16,
    pub sector_size: u16,
    pub sectors_per_allocation_unit: u16,
    pub max_component_length: u16,
    pub volume_creation_time: u64,
    pub volume_serial_number: u32,
    pub transact_timeout: u32,
    pub irp_timeout: u32,
    pub irp_capacity: u32,
    pub file_info_timeout: u32,
    pub flags: u32,
    pub prefix: [u16; 192],
    pub file_system_name: [u16; 16],
    pub v1_flags: u32,
    pub volume_info_timeout: u32,
    pub dir_info_timeout: u32,
    pub security_timeout: u32,
    pub stream_info_timeout: u32,
    pub ea_timeout: u32,
    pub fsext_control_code: u32,
    pub reserved32: [u32; 1],
    pub reserved64: [u64; 2],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct FspFsctlVolumeInfo {
    pub total_size: u64,
    pub free_size: u64,
    pub volume_label_length: u16,
    pub volume_label: [u16; 32],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct FspFsctlFileInfo {
    pub file_attributes: u32,
    pub reparse_tag: u32,
    pub allocation_size: u64,
    pub file_size: u64,
    pub creation_time: u64,
    pub last_access_time: u64,
    pub last_write_time: u64,
    pub change_time: u64,
    pub index_number: u64,
    pub hard_links: u32,
    pub ea_size: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct FspFsctlDirInfoHeader {
    pub size: u16,
    pub file_info: FspFsctlFileInfo,
    pub padding: [u8; 24],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct FspFsctlDirInfoEntry {
    pub header: FspFsctlDirInfoHeader,
    pub file_name_buf: [u16; 255],
}

impl FspFsctlDirInfoEntry {
    fn new(name: &str, file_info: FspFsctlFileInfo) -> Self {
        let mut entry = Self {
            header: FspFsctlDirInfoHeader {
                size: size_of::<FspFsctlDirInfoHeader>() as u16,
                file_info,
                padding: [0u8; 24],
            },
            file_name_buf: [0u16; 255],
        };
        let utf16: Vec<u16> = name.encode_utf16().collect();
        let len = utf16.len().min(entry.file_name_buf.len());
        entry.file_name_buf[..len].copy_from_slice(&utf16[..len]);
        entry.header.size = (size_of::<FspFsctlDirInfoHeader>() + len * size_of::<u16>()) as u16;
        entry
    }
}

#[repr(C)]
pub struct FspFileSystem {
    pub version: u16,
    pub user_context: *mut c_void,
}

type GetVolumeInfoFn =
    Option<unsafe extern "C" fn(*mut FspFileSystem, *mut FspFsctlVolumeInfo) -> i32>;
type SetVolumeLabelFn =
    Option<unsafe extern "C" fn(*mut FspFileSystem, *mut u16, *mut FspFsctlVolumeInfo) -> i32>;
type GetSecurityByNameFn = Option<
    unsafe extern "C" fn(*mut FspFileSystem, *mut u16, *mut u32, *mut c_void, *mut usize) -> i32,
>;
type CreateFn = Option<
    unsafe extern "C" fn(
        *mut FspFileSystem,
        *mut u16,
        u32,
        u32,
        u32,
        *mut c_void,
        u64,
        *mut *mut c_void,
        *mut FspFsctlFileInfo,
    ) -> i32,
>;
type OpenFn = Option<
    unsafe extern "C" fn(
        *mut FspFileSystem,
        *mut u16,
        u32,
        u32,
        *mut *mut c_void,
        *mut FspFsctlFileInfo,
    ) -> i32,
>;
type OverwriteFn = Option<
    unsafe extern "C" fn(*mut FspFileSystem, *mut c_void, u32, u8, u64, *mut FspFsctlFileInfo) -> i32,
>;
type CleanupFn = Option<unsafe extern "C" fn(*mut FspFileSystem, *mut c_void, *mut u16, u32)>;
type CloseFn = Option<unsafe extern "C" fn(*mut FspFileSystem, *mut c_void)>;
type ReadFn = Option<
    unsafe extern "C" fn(*mut FspFileSystem, *mut c_void, *mut c_void, u64, u32, *mut u32) -> i32,
>;
type WriteFn = Option<
    unsafe extern "C" fn(
        *mut FspFileSystem,
        *mut c_void,
        *mut c_void,
        u64,
        u32,
        u8,
        u8,
        *mut u32,
        *mut FspFsctlFileInfo,
    ) -> i32,
>;
type FlushFn =
    Option<unsafe extern "C" fn(*mut FspFileSystem, *mut c_void, *mut FspFsctlFileInfo) -> i32>;
type GetFileInfoFn =
    Option<unsafe extern "C" fn(*mut FspFileSystem, *mut c_void, *mut FspFsctlFileInfo) -> i32>;
type SetBasicInfoFn = Option<
    unsafe extern "C" fn(
        *mut FspFileSystem,
        *mut c_void,
        u32,
        u64,
        u64,
        u64,
        u64,
        *mut FspFsctlFileInfo,
    ) -> i32,
>;
type SetFileSizeFn = Option<
    unsafe extern "C" fn(*mut FspFileSystem, *mut c_void, u64, u8, *mut FspFsctlFileInfo) -> i32,
>;
type CanDeleteFn = Option<unsafe extern "C" fn(*mut FspFileSystem, *mut c_void, *mut u16) -> i32>;
type RenameFn =
    Option<unsafe extern "C" fn(*mut FspFileSystem, *mut c_void, *mut u16, *mut u16, u8) -> i32>;
type GetSecurityFn =
    Option<unsafe extern "C" fn(*mut FspFileSystem, *mut c_void, *mut c_void, *mut usize) -> i32>;
type SetSecurityFn =
    Option<unsafe extern "C" fn(*mut FspFileSystem, *mut c_void, u32, *mut c_void) -> i32>;
type ReadDirectoryFn = Option<
    unsafe extern "C" fn(
        *mut FspFileSystem,
        *mut c_void,
        *mut u16,
        *mut u16,
        *mut c_void,
        u32,
        *mut u32,
    ) -> i32,
>;
type SetDeleteFn =
    Option<unsafe extern "C" fn(*mut FspFileSystem, *mut c_void, *mut u16, u8) -> i32>;

/// Matches `FSP_FILE_SYSTEM_INTERFACE` (exactly 64 pointer slots) from winfsp.h v2.1.
#[repr(C)]
pub struct FspFileSystemInterface {
    pub get_volume_info: GetVolumeInfoFn,         // 0
    pub set_volume_label: SetVolumeLabelFn,       // 1
    pub get_security_by_name: GetSecurityByNameFn,// 2
    pub create: CreateFn,                         // 3
    pub open: OpenFn,                             // 4
    pub overwrite: OverwriteFn,                   // 5
    pub cleanup: CleanupFn,                       // 6
    pub close: CloseFn,                           // 7
    pub read: ReadFn,                             // 8
    pub write: WriteFn,                           // 9
    pub flush: FlushFn,                           // 10
    pub get_file_info: GetFileInfoFn,             // 11
    pub set_basic_info: SetBasicInfoFn,           // 12
    pub set_file_size: SetFileSizeFn,             // 13
    pub can_delete: CanDeleteFn,                  // 14
    pub rename: RenameFn,                         // 15
    pub get_security: GetSecurityFn,              // 16
    pub set_security: SetSecurityFn,              // 17
    pub read_directory: ReadDirectoryFn,          // 18
    pub resolve_reparse_points: *const c_void,    // 19
    pub get_reparse_point: *const c_void,         // 20
    pub set_reparse_point: *const c_void,         // 21
    pub delete_reparse_point: *const c_void,      // 22
    pub get_stream_info: *const c_void,           // 23
    pub get_dir_info_by_name: *const c_void,      // 24
    pub control: *const c_void,                   // 25
    pub set_delete: SetDeleteFn,                  // 26
    pub create_ex: *const c_void,                 // 27
    pub overwrite_ex: *const c_void,              // 28
    pub get_ea: *const c_void,                    // 29
    pub set_ea: *const c_void,                    // 30
    pub obsolete0: *const c_void,                 // 31
    pub dispatcher_stopped: *const c_void,        // 32
    pub reserved: [*const c_void; 31],            // 33..63
}

type FnCreate = unsafe extern "C" fn(
    *mut u16,
    *const FspFsctlVolumeParams,
    *const FspFileSystemInterface,
    *mut *mut FspFileSystem,
) -> i32;
type FnDelete = unsafe extern "C" fn(*mut FspFileSystem);
type FnSetMountPoint = unsafe extern "C" fn(*mut FspFileSystem, *mut u16) -> i32;
type FnRemoveMountPoint = unsafe extern "C" fn(*mut FspFileSystem);
type FnStartDispatcher = unsafe extern "C" fn(*mut FspFileSystem, u32) -> i32;
type FnStopDispatcher = unsafe extern "C" fn(*mut FspFileSystem);
type FnAddDirInfo = unsafe extern "C" fn(*mut FspFsctlDirInfoEntry, *mut c_void, u32, *mut u32) -> u8;

pub struct WinFspApi {
    _module: HMODULE,
    fs_create: FnCreate,
    fs_delete: FnDelete,
    fs_set_mount_point: FnSetMountPoint,
    fs_remove_mount_point: FnRemoveMountPoint,
    fs_start_dispatcher: FnStartDispatcher,
    fs_stop_dispatcher: FnStopDispatcher,
    fs_add_dir_info: FnAddDirInfo,
}

unsafe impl Send for WinFspApi {}
unsafe impl Sync for WinFspApi {}

impl WinFspApi {
    pub fn load(dll_path: &Path) -> Result<Arc<Self>, String> {
        let wide: Vec<u16> = dll_path
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let module = unsafe { LoadLibraryW(wide.as_ptr()) };
        if module.is_null() {
            return Err(format!(
                "Не удалось загрузить WinFsp DLL ({}). Переустановите WinFsp.",
                dll_path.display()
            ));
        }

        unsafe {
            let api = Self {
                _module: module,
                fs_create: transmute(get_proc(module, b"FspFileSystemCreate\0")?),
                fs_delete: transmute(get_proc(module, b"FspFileSystemDelete\0")?),
                fs_set_mount_point: transmute(get_proc(module, b"FspFileSystemSetMountPoint\0")?),
                fs_remove_mount_point: transmute(get_proc(
                    module,
                    b"FspFileSystemRemoveMountPoint\0",
                )?),
                fs_start_dispatcher: transmute(get_proc(module, b"FspFileSystemStartDispatcher\0")?),
                fs_stop_dispatcher: transmute(get_proc(module, b"FspFileSystemStopDispatcher\0")?),
                fs_add_dir_info: transmute(get_proc(module, b"FspFileSystemAddDirInfo\0")?),
            };
            Ok(Arc::new(api))
        }
    }
}

unsafe fn get_proc(module: HMODULE, name_nul: &[u8]) -> Result<*const c_void, String> {
    match GetProcAddress(module, name_nul.as_ptr()) {
        Some(f) => Ok(f as *const c_void),
        None => {
            let name = String::from_utf8_lossy(&name_nul[..name_nul.len().saturating_sub(1)]);
            Err(format!("В WinFsp DLL отсутствует функция {name}"))
        }
    }
}

struct FsUserData {
    api: Arc<WinFspApi>,
    state: Arc<RwLock<DriveSnapshot>>,
    sd_bytes: Vec<u8>,
    created_filetime: u64,
}

impl FsUserData {
    fn snapshot(&self) -> DriveSnapshot {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn root_file_info(&self) -> FspFsctlFileInfo {
        FspFsctlFileInfo {
            file_attributes: FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_READONLY,
            reparse_tag: 0,
            allocation_size: 0,
            file_size: 0,
            creation_time: self.created_filetime,
            last_access_time: self.created_filetime,
            last_write_time: self.created_filetime,
            change_time: self.created_filetime,
            index_number: 1,
            hard_links: 0,
            ea_size: 0,
        }
    }

    fn report_file_info(&self, size: u64, filetime: u64) -> FspFsctlFileInfo {
        let alloc = size.div_ceil(SECTOR_SIZE) * SECTOR_SIZE;
        FspFsctlFileInfo {
            file_attributes: FILE_ATTRIBUTE_ARCHIVE | FILE_ATTRIBUTE_READONLY,
            reparse_tag: 0,
            allocation_size: alloc,
            file_size: size,
            creation_time: self.created_filetime,
            last_access_time: filetime,
            last_write_time: filetime,
            change_time: filetime,
            index_number: 2,
            hard_links: 0,
            ea_size: 0,
        }
    }

    unsafe fn copy_sd(
        &self,
        sd_ptr: *mut c_void,
        sd_size_ptr: *mut usize,
    ) -> i32 {
        let needed = self.sd_bytes.len();
        if sd_size_ptr.is_null() {
            return STATUS_SUCCESS;
        }
        let provided = *sd_size_ptr;
        *sd_size_ptr = needed;
        if sd_ptr.is_null() {
            return STATUS_SUCCESS;
        }
        if provided < needed {
            return STATUS_BUFFER_OVERFLOW;
        }
        std::ptr::copy_nonoverlapping(self.sd_bytes.as_ptr(), sd_ptr.cast::<u8>(), needed);
        STATUS_SUCCESS
    }
}

enum VirtualHandle {
    RootDir,
    ReportFile { bytes: Arc<Vec<u8>>, filetime: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VirtualPath {
    Root,
    Report,
    NotFound,
}

unsafe fn utf16_ptr_to_string(ptr: *mut u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while *ptr.add(len) != 0 {
        len += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
}

fn classify_path(s: &str) -> VirtualPath {
    let trimmed = s.trim_matches('\\');
    if trimmed.is_empty() {
        VirtualPath::Root
    } else if trimmed.eq_ignore_ascii_case(REPORT_FILE_NAME) {
        VirtualPath::Report
    } else {
        VirtualPath::NotFound
    }
}

unsafe fn user_data<'a>(fs: *mut FspFileSystem) -> &'a FsUserData {
    &*((*fs).user_context as *const FsUserData)
}

unsafe extern "C" fn cb_get_volume_info(
    fs: *mut FspFileSystem,
    volume_info: *mut FspFsctlVolumeInfo,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if fs.is_null() || volume_info.is_null() {
            return STATUS_INVALID_DEVICE_REQUEST;
        }
        let data = user_data(fs);
        let snap = data.snapshot();
        let vi = &mut *volume_info;
        vi.total_size = snap.total_bytes;
        vi.free_size = snap.free_bytes;
        vi.volume_label = [0u16; 32];
        let utf16: Vec<u16> = snap.volume_label.encode_utf16().collect();
        let len = utf16.len().min(vi.volume_label.len());
        vi.volume_label[..len].copy_from_slice(&utf16[..len]);
        vi.volume_label_length = (len * size_of::<u16>()) as u16;
        STATUS_SUCCESS
    }))
    .unwrap_or(STATUS_NONCONTINUABLE_EXCEPTION)
}

unsafe extern "C" fn cb_set_volume_label(
    _fs: *mut FspFileSystem,
    _volume_label: *mut u16,
    _volume_info: *mut FspFsctlVolumeInfo,
) -> i32 {
    STATUS_MEDIA_WRITE_PROTECTED
}

unsafe extern "C" fn cb_get_security_by_name(
    fs: *mut FspFileSystem,
    file_name: *mut u16,
    p_file_attributes: *mut u32,
    security_descriptor: *mut c_void,
    p_security_descriptor_size: *mut usize,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        let data = user_data(fs);
        let path = utf16_ptr_to_string(file_name);
        let attrs = match classify_path(&path) {
            VirtualPath::Root => FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_READONLY,
            VirtualPath::Report => FILE_ATTRIBUTE_ARCHIVE | FILE_ATTRIBUTE_READONLY,
            VirtualPath::NotFound => return STATUS_OBJECT_NAME_NOT_FOUND,
        };
        if !p_file_attributes.is_null() {
            *p_file_attributes = attrs;
        }
        if !p_security_descriptor_size.is_null() {
            let status = data.copy_sd(security_descriptor, p_security_descriptor_size);
            if status == STATUS_BUFFER_OVERFLOW {
                return STATUS_BUFFER_TOO_SMALL;
            }
            return status;
        }
        STATUS_SUCCESS
    }))
    .unwrap_or(STATUS_NONCONTINUABLE_EXCEPTION)
}

unsafe extern "C" fn cb_open(
    fs: *mut FspFileSystem,
    file_name: *mut u16,
    _create_options: u32,
    _granted_access: u32,
    p_file_context: *mut *mut c_void,
    file_info: *mut FspFsctlFileInfo,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        let data = user_data(fs);
        let path = utf16_ptr_to_string(file_name);
        match classify_path(&path) {
            VirtualPath::Root => {
                if !file_info.is_null() {
                    *file_info = data.root_file_info();
                }
                let handle = Box::new(VirtualHandle::RootDir);
                *p_file_context = Box::into_raw(handle).cast();
                STATUS_SUCCESS
            }
            VirtualPath::Report => {
                let snap = data.snapshot();
                let len = snap.report_bytes.len() as u64;
                if !file_info.is_null() {
                    *file_info = data.report_file_info(len, snap.report_filetime);
                }
                let handle = Box::new(VirtualHandle::ReportFile {
                    bytes: snap.report_bytes,
                    filetime: snap.report_filetime,
                });
                *p_file_context = Box::into_raw(handle).cast();
                STATUS_SUCCESS
            }
            VirtualPath::NotFound => STATUS_OBJECT_NAME_NOT_FOUND,
        }
    }))
    .unwrap_or(STATUS_NONCONTINUABLE_EXCEPTION)
}

unsafe extern "C" fn cb_cleanup(
    _fs: *mut FspFileSystem,
    _file_context: *mut c_void,
    _file_name: *mut u16,
    _flags: u32,
) {
}

unsafe extern "C" fn cb_close(_fs: *mut FspFileSystem, file_context: *mut c_void) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if !file_context.is_null() {
            drop(Box::from_raw(file_context.cast::<VirtualHandle>()));
        }
    }));
}

unsafe extern "C" fn cb_read(
    _fs: *mut FspFileSystem,
    file_context: *mut c_void,
    buffer: *mut c_void,
    offset: u64,
    length: u32,
    p_bytes_transferred: *mut u32,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if !p_bytes_transferred.is_null() {
            *p_bytes_transferred = 0;
        }
        if file_context.is_null() || buffer.is_null() {
            return STATUS_INVALID_DEVICE_REQUEST;
        }
        let handle = &*file_context.cast::<VirtualHandle>();
        match handle {
            VirtualHandle::ReportFile { bytes, .. } => {
                let off = offset as usize;
                if off >= bytes.len() {
                    return STATUS_END_OF_FILE;
                }
                let avail = bytes.len() - off;
                let to_copy = (length as usize).min(avail);
                std::ptr::copy_nonoverlapping(
                    bytes.as_ptr().add(off),
                    buffer.cast::<u8>(),
                    to_copy,
                );
                if !p_bytes_transferred.is_null() {
                    *p_bytes_transferred = to_copy as u32;
                }
                STATUS_SUCCESS
            }
            VirtualHandle::RootDir => STATUS_INVALID_DEVICE_REQUEST,
        }
    }))
    .unwrap_or(STATUS_NONCONTINUABLE_EXCEPTION)
}

unsafe extern "C" fn cb_get_file_info(
    fs: *mut FspFileSystem,
    file_context: *mut c_void,
    file_info: *mut FspFsctlFileInfo,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if file_context.is_null() || file_info.is_null() {
            return STATUS_INVALID_DEVICE_REQUEST;
        }
        let data = user_data(fs);
        let handle = &*file_context.cast::<VirtualHandle>();
        match handle {
            VirtualHandle::RootDir => *file_info = data.root_file_info(),
            VirtualHandle::ReportFile { bytes, filetime } => {
                *file_info = data.report_file_info(bytes.len() as u64, *filetime);
            }
        }
        STATUS_SUCCESS
    }))
    .unwrap_or(STATUS_NONCONTINUABLE_EXCEPTION)
}

unsafe extern "C" fn cb_get_security(
    fs: *mut FspFileSystem,
    _file_context: *mut c_void,
    security_descriptor: *mut c_void,
    p_security_descriptor_size: *mut usize,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        let data = user_data(fs);
        data.copy_sd(security_descriptor, p_security_descriptor_size)
    }))
    .unwrap_or(STATUS_NONCONTINUABLE_EXCEPTION)
}

unsafe extern "C" fn cb_read_directory(
    fs: *mut FspFileSystem,
    file_context: *mut c_void,
    _pattern: *mut u16,
    marker: *mut u16,
    buffer: *mut c_void,
    length: u32,
    p_bytes_transferred: *mut u32,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if file_context.is_null() || p_bytes_transferred.is_null() {
            return STATUS_INVALID_DEVICE_REQUEST;
        }
        *p_bytes_transferred = 0;
        let handle = &*file_context.cast::<VirtualHandle>();
        if !matches!(handle, VirtualHandle::RootDir) {
            return STATUS_INVALID_DEVICE_REQUEST;
        }

        let data = user_data(fs);
        let snap = data.snapshot();
        let root_info = data.root_file_info();
        let report_info =
            data.report_file_info(snap.report_bytes.len() as u64, snap.report_filetime);

        let entries = [
            (".", root_info),
            ("..", root_info),
            (REPORT_FILE_NAME, report_info),
        ];

        let start_idx = if marker.is_null() {
            0
        } else {
            let m = utf16_ptr_to_string(marker);
            if m == "." {
                1
            } else if m == ".." {
                2
            } else {
                entries.len()
            }
        };

        let add = data.api.fs_add_dir_info;
        for (name, info) in &entries[start_idx..] {
            let mut entry = FspFsctlDirInfoEntry::new(name, *info);
            if add(&mut entry, buffer, length, p_bytes_transferred) == 0 {
                return STATUS_SUCCESS;
            }
        }
        // EOF marker
        let _ = add(null_mut(), buffer, length, p_bytes_transferred);
        STATUS_SUCCESS
    }))
    .unwrap_or(STATUS_NONCONTINUABLE_EXCEPTION)
}

unsafe extern "C" fn cb_flush(
    fs: *mut FspFileSystem,
    file_context: *mut c_void,
    file_info: *mut FspFsctlFileInfo,
) -> i32 {
    if !file_context.is_null() && !file_info.is_null() {
        return cb_get_file_info(fs, file_context, file_info);
    }
    STATUS_SUCCESS
}

unsafe extern "C" fn cb_create(
    _fs: *mut FspFileSystem,
    _file_name: *mut u16,
    _create_options: u32,
    _granted_access: u32,
    _file_attributes: u32,
    _security_descriptor: *mut c_void,
    _allocation_size: u64,
    _p_file_context: *mut *mut c_void,
    _file_info: *mut FspFsctlFileInfo,
) -> i32 {
    STATUS_MEDIA_WRITE_PROTECTED
}

unsafe extern "C" fn cb_overwrite(
    _fs: *mut FspFileSystem,
    _file_context: *mut c_void,
    _file_attributes: u32,
    _replace_file_attributes: u8,
    _allocation_size: u64,
    _file_info: *mut FspFsctlFileInfo,
) -> i32 {
    STATUS_MEDIA_WRITE_PROTECTED
}

unsafe extern "C" fn cb_write(
    _fs: *mut FspFileSystem,
    _file_context: *mut c_void,
    _buffer: *mut c_void,
    _offset: u64,
    _length: u32,
    _write_to_eof: u8,
    _constrained_io: u8,
    _p_bytes_transferred: *mut u32,
    _file_info: *mut FspFsctlFileInfo,
) -> i32 {
    STATUS_MEDIA_WRITE_PROTECTED
}

unsafe extern "C" fn cb_set_basic_info(
    _fs: *mut FspFileSystem,
    _file_context: *mut c_void,
    _file_attributes: u32,
    _creation_time: u64,
    _last_access_time: u64,
    _last_write_time: u64,
    _change_time: u64,
    _file_info: *mut FspFsctlFileInfo,
) -> i32 {
    STATUS_MEDIA_WRITE_PROTECTED
}

unsafe extern "C" fn cb_set_file_size(
    _fs: *mut FspFileSystem,
    _file_context: *mut c_void,
    _new_size: u64,
    _set_allocation_size: u8,
    _file_info: *mut FspFsctlFileInfo,
) -> i32 {
    STATUS_MEDIA_WRITE_PROTECTED
}

unsafe extern "C" fn cb_can_delete(
    _fs: *mut FspFileSystem,
    _file_context: *mut c_void,
    _file_name: *mut u16,
) -> i32 {
    STATUS_MEDIA_WRITE_PROTECTED
}

unsafe extern "C" fn cb_set_delete(
    _fs: *mut FspFileSystem,
    _file_context: *mut c_void,
    _file_name: *mut u16,
    _delete_file: u8,
) -> i32 {
    STATUS_MEDIA_WRITE_PROTECTED
}

unsafe extern "C" fn cb_rename(
    _fs: *mut FspFileSystem,
    _file_context: *mut c_void,
    _file_name: *mut u16,
    _new_file_name: *mut u16,
    _replace_if_exists: u8,
) -> i32 {
    STATUS_MEDIA_WRITE_PROTECTED
}

unsafe extern "C" fn cb_set_security(
    _fs: *mut FspFileSystem,
    _file_context: *mut c_void,
    _security_information: u32,
    _modification_descriptor: *mut c_void,
) -> i32 {
    STATUS_MEDIA_WRITE_PROTECTED
}

fn build_interface() -> Box<FspFileSystemInterface> {
    Box::new(FspFileSystemInterface {
        get_volume_info: Some(cb_get_volume_info),
        set_volume_label: Some(cb_set_volume_label),
        get_security_by_name: Some(cb_get_security_by_name),
        create: Some(cb_create),
        open: Some(cb_open),
        overwrite: Some(cb_overwrite),
        cleanup: Some(cb_cleanup),
        close: Some(cb_close),
        read: Some(cb_read),
        write: Some(cb_write),
        flush: Some(cb_flush),
        get_file_info: Some(cb_get_file_info),
        set_basic_info: Some(cb_set_basic_info),
        set_file_size: Some(cb_set_file_size),
        can_delete: Some(cb_can_delete),
        rename: Some(cb_rename),
        get_security: Some(cb_get_security),
        set_security: Some(cb_set_security),
        read_directory: Some(cb_read_directory),
        resolve_reparse_points: null(),
        get_reparse_point: null(),
        set_reparse_point: null(),
        delete_reparse_point: null(),
        get_stream_info: null(),
        get_dir_info_by_name: null(),
        control: null(),
        set_delete: Some(cb_set_delete),
        create_ex: null(),
        overwrite_ex: null(),
        get_ea: null(),
        set_ea: null(),
        obsolete0: null(),
        dispatcher_stopped: null(),
        reserved: [null(); 31],
    })
}

pub struct MountedDrive {
    api: Arc<WinFspApi>,
    fs: *mut FspFileSystem,
    interface: *mut FspFileSystemInterface,
    user_data: *mut FsUserData,
    state: Arc<RwLock<DriveSnapshot>>,
    pub virtual_letter: char,
    #[allow(dead_code)]
    pub disk_number: u32,
    unmounted: bool,
}

unsafe impl Send for MountedDrive {}

impl MountedDrive {
    pub fn mount(
        api: Arc<WinFspApi>,
        disk_number: u32,
        initial: DriveSnapshot,
        sd_bytes: Vec<u8>,
    ) -> Result<Self, String> {
        let virtual_letter = initial.virtual_letter;
        let created_filetime = initial.report_filetime;
        let state = Arc::new(RwLock::new(initial));

        let mut params: FspFsctlVolumeParams = unsafe { zeroed() };
        params.version = size_of::<FspFsctlVolumeParams>() as u16;
        params.sector_size = SECTOR_SIZE as u16;
        params.sectors_per_allocation_unit = 1;
        params.max_component_length = 255;
        params.volume_creation_time = created_filetime;
        params.volume_serial_number = 0x5442_5700u32 | (disk_number & 0xFF);
        params.file_info_timeout = 1000;
        params.flags = VP_CASE_PRESERVED_NAMES
            | VP_UNICODE_ON_DISK
            | VP_READ_ONLY_VOLUME
            | VP_POST_CLEANUP_WHEN_MODIFIED_ONLY
            | VP_ALWAYS_USE_DOUBLE_BUFFERING
            | VP_UM_FILE_CONTEXT_IS_USER_CONTEXT2;
        let fs_name: Vec<u16> = "NTFS".encode_utf16().collect();
        params.file_system_name[..fs_name.len()].copy_from_slice(&fs_name);
        params.v1_flags = VP1_VOLUME_INFO_TIMEOUT_VALID | VP1_DIR_INFO_TIMEOUT_VALID;
        params.volume_info_timeout = 1000;
        params.dir_info_timeout = 1000;

        let interface = Box::into_raw(build_interface());
        let mut device_name: Vec<u16> = "WinFsp.Disk\0".encode_utf16().collect();
        let mut fs: *mut FspFileSystem = null_mut();

        let status = unsafe {
            (api.fs_create)(device_name.as_mut_ptr(), &params, interface, &mut fs)
        };
        if status != STATUS_SUCCESS || fs.is_null() {
            unsafe { drop(Box::from_raw(interface)) };
            return Err(format!(
                "Не удалось создать WinFsp том для {virtual_letter}: (NTSTATUS=0x{status:08X})"
            ));
        }

        let user_data = Box::into_raw(Box::new(FsUserData {
            api: Arc::clone(&api),
            state: Arc::clone(&state),
            sd_bytes,
            created_filetime,
        }));
        unsafe {
            (*fs).user_context = user_data.cast();
        }

        let mut mount_point: Vec<u16> = format!("{virtual_letter}:\0").encode_utf16().collect();
        let mount_status = unsafe { (api.fs_set_mount_point)(fs, mount_point.as_mut_ptr()) };
        if mount_status != STATUS_SUCCESS {
            unsafe {
                (api.fs_delete)(fs);
                drop(Box::from_raw(user_data));
                drop(Box::from_raw(interface));
            }
            return Err(format!(
                "Не удалось примонтировать {virtual_letter}: (NTSTATUS=0x{mount_status:08X})"
            ));
        }

        let start_status = unsafe { (api.fs_start_dispatcher)(fs, 0) };
        if start_status != STATUS_SUCCESS {
            unsafe {
                (api.fs_remove_mount_point)(fs);
                (api.fs_delete)(fs);
                drop(Box::from_raw(user_data));
                drop(Box::from_raw(interface));
            }
            return Err(format!(
                "Не удалось запустить диспетчер для {virtual_letter}: (NTSTATUS=0x{start_status:08X})"
            ));
        }

        Ok(Self {
            api,
            fs,
            interface,
            user_data,
            state,
            virtual_letter,
            disk_number,
            unmounted: false,
        })
    }

    pub fn update(&self, snapshot: DriveSnapshot) {
        if let Ok(mut guard) = self.state.write() {
            *guard = snapshot;
        }
    }

    pub fn snapshot(&self) -> DriveSnapshot {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn unmount(mut self) {
        self.teardown();
    }

    fn teardown(&mut self) {
        if self.unmounted {
            return;
        }
        self.unmounted = true;
        unsafe {
            (self.api.fs_remove_mount_point)(self.fs);
            (self.api.fs_stop_dispatcher)(self.fs);
            (self.api.fs_delete)(self.fs);
            drop(Box::from_raw(self.user_data));
            drop(Box::from_raw(self.interface));
        }
    }
}

impl Drop for MountedDrive {
    fn drop(&mut self) {
        self.teardown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::offset_of;

    #[test]
    fn test_winfsp_abi_layout() {
        assert_eq!(size_of::<FspFsctlVolumeParams>(), 504);
        assert_eq!(offset_of!(FspFsctlVolumeParams, v1_flags), 456);
        assert_eq!(offset_of!(FspFsctlVolumeParams, flags), 36);
        assert_eq!(offset_of!(FspFsctlVolumeParams, prefix), 40);
        assert_eq!(offset_of!(FspFsctlVolumeParams, file_system_name), 424);
        assert_eq!(size_of::<FspFsctlVolumeInfo>(), 88);
        assert_eq!(size_of::<FspFsctlFileInfo>(), 72);
        assert_eq!(size_of::<FspFsctlDirInfoHeader>(), 104);
        assert_eq!(size_of::<FspFileSystemInterface>(), 64 * size_of::<usize>());
        assert_eq!(offset_of!(FspFileSystem, user_context), size_of::<usize>());
    }

    #[test]
    fn test_classify_path() {
        assert_eq!(classify_path("\\"), VirtualPath::Root);
        assert_eq!(classify_path(""), VirtualPath::Root);
        assert_eq!(classify_path("\\smart_report.txt"), VirtualPath::Report);
        assert_eq!(classify_path("\\SMART_REPORT.TXT"), VirtualPath::Report);
        assert_eq!(classify_path("\\other.txt"), VirtualPath::NotFound);
    }
}
