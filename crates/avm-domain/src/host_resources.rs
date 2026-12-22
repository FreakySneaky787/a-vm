// SPDX-License-Identifier: Apache-2.0

//! Host memory and free disk space for the scheduler's ceilings (ADR-0025,
//! Phase 3 slice 5), and on Windows the system directory, where A-VM finds
//! the system programs it runs (`curl.exe`, ADR-0032).
//!
//! The standard library has neither, so this module asks the operating
//! system directly: `GlobalMemoryStatusEx` and `GetDiskFreeSpaceExW` on
//! Windows, `/proc/meminfo` and `statvfs` on Linux. It is the third module
//! allowed to use `unsafe` (ADR-0025 amendment, enforced by
//! `crates/avm-qemu/tests/unsafe_policy.rs`); each call fills a value
//! struct the module owns and reads nothing else.

#![allow(unsafe_code)]

use std::io;
use std::path::Path;

/// Total physical memory of the host in bytes.
pub fn host_memory_bytes() -> io::Result<u64> {
    imp::host_memory_bytes()
}

/// Bytes available to the current user on the volume holding `path`.
pub fn free_disk_bytes(path: &Path) -> io::Result<u64> {
    imp::free_disk_bytes(path)
}

/// The Windows system directory (`C:\Windows\System32`) as the system
/// reports it, independent of `%SystemRoot%` and `PATH`, which whoever
/// starts `avmd` chooses.
#[cfg(windows)]
pub fn system_dir() -> io::Result<std::path::PathBuf> {
    imp::system_dir()
}

#[cfg(windows)]
mod imp {
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    use windows_sys::Win32::System::SystemInformation::{
        GetSystemDirectoryW, GlobalMemoryStatusEx, MEMORYSTATUSEX,
    };

    pub fn system_dir() -> io::Result<std::path::PathBuf> {
        use std::os::windows::ffi::OsStringExt;
        let mut buf = [0u16; 512];
        // SAFETY: `buf` is a valid, writable buffer of the length passed;
        // the call writes at most that many units and returns the length.
        let n = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
        if n == 0 {
            return Err(io::Error::last_os_error());
        }
        if n >= buf.len() {
            return Err(io::Error::other("the system directory's path is too long"));
        }
        Ok(std::ffi::OsString::from_wide(&buf[..n]).into())
    }

    pub fn host_memory_bytes() -> io::Result<u64> {
        // SAFETY: an all-zero MEMORYSTATUSEX is a valid value of this plain
        // data struct; dwLength is set as the API requires, and the call
        // only writes into the struct we pass.
        let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        // SAFETY: `status` is a valid, writable MEMORYSTATUSEX.
        if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(status.ullTotalPhys)
    }

    pub fn free_disk_bytes(path: &Path) -> io::Result<u64> {
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut available = 0u64;
        // SAFETY: `wide` is NUL-terminated and outlives the call; the one
        // output pointer is a valid u64, the others may be null.
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &mut available,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(available)
    }
}

#[cfg(unix)]
mod imp {
    use std::ffi::CString;
    use std::io;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    pub fn host_memory_bytes() -> io::Result<u64> {
        let text = std::fs::read_to_string("/proc/meminfo")?;
        parse_mem_total(&text).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "no MemTotal in /proc/meminfo")
        })
    }

    pub(super) fn parse_mem_total(text: &str) -> Option<u64> {
        let line = text.lines().find(|l| l.starts_with("MemTotal:"))?;
        let kib: u64 = line
            .trim_start_matches("MemTotal:")
            .trim()
            .trim_end_matches("kB")
            .trim()
            .parse()
            .ok()?;
        kib.checked_mul(1024)
    }

    pub fn free_disk_bytes(path: &Path) -> io::Result<u64> {
        let c = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))?;
        // SAFETY: an all-zero statvfs is a valid value of this plain data
        // struct, which the call fills.
        let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
        // SAFETY: `c` is NUL-terminated and outlives the call; `stat` is a
        // valid, writable statvfs.
        if unsafe { libc::statvfs(c.as_ptr(), &mut stat) } != 0 {
            return Err(io::Error::last_os_error());
        }
        #[allow(clippy::unnecessary_cast)] // the field types differ per platform
        Ok((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn the_system_directory_holds_curl() {
        let dir = system_dir().unwrap();
        assert!(dir.is_absolute(), "{}", dir.display());
        assert!(dir.join("curl.exe").is_file(), "{}", dir.display());
    }

    #[test]
    fn reports_plausible_host_values() {
        let ram = host_memory_bytes().unwrap();
        assert!(ram >= 512 << 20, "{ram}");
        let free = free_disk_bytes(&std::env::temp_dir()).unwrap();
        assert!(free > 0);
        assert!(free_disk_bytes(Path::new("/no/such/avm/path")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn reads_mem_total() {
        let text = "MemTotal:       16314512 kB\nMemFree:  1 kB\n";
        assert_eq!(imp::parse_mem_total(text), Some(16_314_512 * 1024));
        assert_eq!(imp::parse_mem_total("MemFree: 1 kB\n"), None);
    }
}
