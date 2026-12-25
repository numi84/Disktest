use std::fs::File;
use std::io;
use std::path::Path;

/// Öffnet eine Datei im Standard-Lesemodus unter POSIX-Systemen.
pub fn open_file_direct_read(path: &Path) -> io::Result<File> {
    File::open(path)
}

/// Teilt dem Kernel über `posix_fadvise(POSIX_FADV_DONTNEED)` mit, dass der Page-Cache
/// für diese Datei freigegeben werden kann.
pub fn flush_file_cache(path: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::io::AsRawFd;
        if let Ok(file) = File::open(path) {
            let ret = unsafe { libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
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
