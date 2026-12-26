//! The few Windows calls the program needs.

use crate::error::{Error, Result, other};
use crate::source::Backend;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, GetLastError, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDiskFreeSpaceExW, GetDriveTypeW,
    GetVolumeNameForVolumeMountPointW, GetVolumePathNameW, OPEN_EXISTING, ReadFile,
};
use windows_sys::Win32::System::IO::{DeviceIoControl, OVERLAPPED};
use windows_sys::Win32::UI::Shell::{IsUserAnAdmin, ShellExecuteW};

const IOCTL_DISK_GET_LENGTH_INFO: u32 = 0x0007_405C;
const IOCTL_DISK_GET_DRIVE_GEOMETRY: u32 = 0x0007_0000;
const FSCTL_ALLOW_EXTENDED_DASD_IO: u32 = 0x0009_0083;
const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x0056_0000;
const DRIVE_REMOTE: u32 = 4;
/// Not ready, no such device, device not connected, device removed.
const GONE: [u32; 4] = [21, 433, 1167, 1617];

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn narrow(text: &[u16]) -> String {
    String::from_utf16_lossy(&text[..text.iter().position(|&c| c == 0).unwrap_or(text.len())])
}

struct Handle(HANDLE);
unsafe impl Send for Handle {}

impl Handle {
    fn open(path: &str, access: u32) -> std::result::Result<Self, u32> {
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
        let handle = unsafe { CreateFileW(wide(path).as_ptr(), access, share, null(), OPEN_EXISTING, 0, null_mut()) };
        if handle == INVALID_HANDLE_VALUE { Err(unsafe { GetLastError() }) } else { Ok(Self(handle)) }
    }

    fn control<const N: usize>(&self, code: u32) -> Option<[u8; N]> {
        let (mut out, mut got) = ([0u8; N], 0u32);
        let ok = unsafe {
            DeviceIoControl(self.0, code, null(), 0, out.as_mut_ptr() as *mut c_void, N as u32, &mut got, null_mut())
        };
        (ok != 0).then_some(out)
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

struct Device {
    handle: Handle,
    size: u64,
    sector: u64,
}

pub fn open_device(path: &str) -> Result<Box<dyn Backend>> {
    let handle = match Handle::open(path, GENERIC_READ) {
        Ok(h) => h,
        Err(5) => return other("Diski okumak için uygulamayı yönetici olarak çalıştırın."),
        Err(code) => return other(format!("{path} açılamadı: {}", std::io::Error::from_raw_os_error(code as i32))),
    };
    // Lets us read the last sectors of a volume; harmless failure on whole disks.
    handle.control::<0>(FSCTL_ALLOW_EXTENDED_DASD_IO);
    let Some(length) = handle.control::<8>(IOCTL_DISK_GET_LENGTH_INFO) else {
        return other(format!("{path} boyutu okunamadı."));
    };
    let sector = handle
        .control::<24>(IOCTL_DISK_GET_DRIVE_GEOMETRY)
        .map_or(512, |g| u32::from_le_bytes([g[20], g[21], g[22], g[23]]) as u64);
    Ok(Box::new(Device { handle, size: u64::from_le_bytes(length), sector }))
}

impl Backend for Device {
    fn size(&self) -> u64 {
        self.size
    }
    fn sector(&self) -> u64 {
        self.sector
    }
    fn read(&mut self, offset: u64, buffer: &mut [u8]) -> Result<()> {
        let mut position: OVERLAPPED = unsafe { std::mem::zeroed() };
        position.Anonymous.Anonymous.Offset = offset as u32;
        position.Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
        let mut got = 0u32;
        let ok = unsafe { ReadFile(self.handle.0, buffer.as_mut_ptr(), buffer.len() as u32, &mut got, &mut position) };
        if ok == 0 {
            let code = unsafe { GetLastError() };
            return Err(if GONE.contains(&code) { Error::Gone } else { Error::Unreadable(offset) });
        }
        if (got as usize) < buffer.len() { Err(Error::Unreadable(offset)) } else { Ok(()) }
    }
}

/// Physical disk numbers behind a volume device path such as `\\.\E:`.
pub fn volume_disks(volume: &str) -> Result<Vec<u32>> {
    let handle = Handle::open(volume, 0).map_err(|c| Error::Io(std::io::Error::from_raw_os_error(c as i32)))?;
    let Some(out) = handle.control::<1544>(IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS) else {
        return other(format!("{volume} hangi diskte bulunamadı."));
    };
    let number = |at: usize| u32::from_le_bytes([out[at], out[at + 1], out[at + 2], out[at + 3]]);
    Ok((0..(number(0) as usize).min(64)).map(|i| number(8 + 24 * i)).collect())
}

/// Physical disks that hold an existing folder. Empty for network shares.
pub fn folder_disks(folder: &str) -> Result<Vec<u32>> {
    let (mut mount, mut name) = ([0u16; 1024], [0u16; 1024]);
    if unsafe { GetVolumePathNameW(wide(folder).as_ptr(), mount.as_mut_ptr(), 1024) } == 0 {
        return other("Hedef birim bulunamadı.");
    }
    if unsafe { GetDriveTypeW(mount.as_ptr()) } == DRIVE_REMOTE {
        return Ok(Vec::new());
    }
    if unsafe { GetVolumeNameForVolumeMountPointW(mount.as_ptr(), name.as_mut_ptr(), 1024) } == 0 {
        return other("Hedef birim adı bulunamadı.");
    }
    volume_disks(narrow(&name).trim_end_matches('\\'))
}

pub fn free_space(folder: &str) -> Option<u64> {
    let mut free = 0u64;
    (unsafe { GetDiskFreeSpaceExW(wide(folder).as_ptr(), &mut free, null_mut(), null_mut()) } != 0).then_some(free)
}

pub fn is_admin() -> bool {
    unsafe { IsUserAnAdmin() != 0 }
}

fn shell(verb: &str, target: &str) -> bool {
    let result = unsafe { ShellExecuteW(null_mut(), wide(verb).as_ptr(), wide(target).as_ptr(), null(), null(), 1) };
    result as usize > 32
}

pub fn restart_as_admin() -> bool {
    std::env::current_exe().is_ok_and(|exe| shell("runas", &exe.to_string_lossy()))
}

/// Open a folder or a media file with its default program.
pub fn open(path: &str) -> bool {
    shell("open", path)
}
