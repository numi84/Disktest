use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;

use crate::disk_info::VolumeInfo;

/// Öffnet eine Datei im Standard-Lesemodus unter POSIX-Systemen.
pub fn open_file_direct_read(path: &Path) -> io::Result<File> {
    File::open(path)
}

/// Öffnet eine Datei im Standard-Schreibmodus unter POSIX-Systemen.
pub fn open_file_direct_write(path: &Path, truncate: bool) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(truncate)
        .open(path)
}

/// Teilt dem Kernel über `posix_fadvise(POSIX_FADV_DONTNEED)` mit, dass der Page-Cache
/// für diese Datei freigegeben werden kann.
pub fn flush_file_cache(path: &Path, _direct_io_active: bool) -> bool {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::io::AsRawFd;
        if let Ok(file) = File::open(path) {
            let ret =
                unsafe { libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
            return ret == 0;
        }
        false
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        false
    }
}

pub fn get_sector_size(_path: &Path) -> u32 {
    4096
}

pub fn get_volume_info(path: &Path) -> VolumeInfo {
    #[cfg(target_os = "linux")]
    {
        use std::fs;
        use crate::disk_info::{
            classify_linux_volume, linux_base_block_device, parse_proc_mounts_entry,
        };

        let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let canonical_str = canonical.to_string_lossy();
        let Ok(mounts) = fs::read_to_string("/proc/mounts") else {
            return VolumeInfo::unknown();
        };
        let Some((device, fstype)) = parse_proc_mounts_entry(&mounts, &canonical_str) else {
            return VolumeInfo::unknown();
        };

        let base_dev = linux_base_block_device(&device);
        let (sysfs_link, rotational) = if let Some(ref dev) = base_dev {
            let block_path = format!("/sys/block/{dev}");
            let link = fs::canonicalize(&block_path)
                .ok()
                .map(|p| p.to_string_lossy().to_string())
                .or_else(|| {
                    fs::read_link(&block_path)
                        .ok()
                        .map(|p| p.to_string_lossy().to_string())
                });
            let rot = fs::read_to_string(format!("{block_path}/queue/rotational")).ok();
            (link, rot)
        } else {
            (None, None)
        };

        classify_linux_volume(
            Some(&fstype),
            base_dev.as_deref(),
            sysfs_link.as_deref(),
            rotational.as_deref(),
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        VolumeInfo::unknown()
    }
}

pub fn is_direct_io_available() -> bool {
    false
}

/// Prüft auf `ENOSPC` (28).
pub fn is_disk_full_error(err: &io::Error) -> bool {
    err.raw_os_error() == Some(libc::ENOSPC) || err.kind() == io::ErrorKind::StorageFull
}

/// Prüft auf `EIO`, `ENODEV`, `ENXIO`.
pub fn is_critical_drive_error(err: &io::Error) -> bool {
    matches!(
        err.raw_os_error(),
        Some(code) if code == libc::EIO || code == libc::ENODEV || code == libc::ENXIO
    )
}
