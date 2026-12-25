use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::time::Duration;

use windows_sys::Win32::Storage::FileSystem::{
    FlushFileBuffers, GetDiskFreeSpaceW, FILE_FLAG_NO_BUFFERING, FILE_FLAG_SEQUENTIAL_SCAN,
};
use windows_sys::Win32::System::ProcessStatus::K32EmptyWorkingSet;
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// Öffnet eine Datei unter Windows mit `FILE_FLAG_NO_BUFFERING | FILE_FLAG_SEQUENTIAL_SCAN`.
///
/// Erfordert sektor-ausgerichtete Buffer-Adressen, Lesegrößen und Datei-Offsets.
pub fn open_file_direct_read(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_NO_BUFFERING | FILE_FLAG_SEQUENTIAL_SCAN)
        .open(path)
}

/// Leert den Prozess-Working-Set und flusht Dateibuffer auf das physische Laufwerk.
pub fn flush_file_cache(path: &Path) -> bool {
    let mut ok = true;

    // 1. RAM-Cache des eigenen Prozesses freigeben
    // SAFETY: GetCurrentProcess gibt ein Pseudo-Handle auf den aktuellen Prozess zurück.
    unsafe {
        if K32EmptyWorkingSet(GetCurrentProcess()) == 0 {
            ok = false;
        }
    }

    // 2. Dateibuffer explizit auf Disk flushen (benötigt Schreibzugriff auf Handle)
    if let Ok(file) = OpenOptions::new().read(true).write(true).open(path) {
        use std::os::windows::io::AsRawHandle;
        let handle = file.as_raw_handle() as _;
        // SAFETY: `file` ist ein gültiges offenes Datei-Handle.
        unsafe {
            if FlushFileBuffers(handle) == 0 {
                ok = false;
            }
        }
    }

    // 3. Kurze Pause für asynchrone Cache-Invalidierung
    std::thread::sleep(Duration::from_millis(200));
    ok
}

/// Ermittelt die physische/logische Sektorgröße des Laufwerks über `GetDiskFreeSpaceW`.
/// Fallback ist 4096 Bytes.
pub fn get_sector_size(path: &Path) -> u32 {
    let root = drive_root_string(path);
    let wide: Vec<u16> = OsStr::new(&root)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let mut sectors_per_cluster: u32 = 0;
    let mut bytes_per_sector: u32 = 0;
    let mut number_of_free_clusters: u32 = 0;
    let mut total_number_of_clusters: u32 = 0;

    // SAFETY: `wide` ist null-terminiert und alle Ausgabeparameter zeigen auf gültigen Stack-Speicher.
    let res = unsafe {
        GetDiskFreeSpaceW(
            wide.as_ptr(),
            &mut sectors_per_cluster,
            &mut bytes_per_sector,
            &mut number_of_free_clusters,
            &mut total_number_of_clusters,
        )
    };

    if res != 0 && bytes_per_sector > 0 {
        bytes_per_sector
    } else {
        4096
    }
}

fn drive_root_string(path: &Path) -> String {
    let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let s = abs.to_string_lossy();
    // Entferne evtl. Windows Verbatim-Präfix `\\?\`
    let trimmed = s.strip_prefix(r"\\?\").unwrap_or(&s);
    if trimmed.len() >= 2 && trimmed.as_bytes()[1] == b':' {
        format!("{}:\\", trimmed.as_bytes()[0] as char)
    } else {
        trimmed.to_string()
    }
}

pub fn is_direct_io_available() -> bool {
    true
}

/// Prüft ob ein `io::Error` "Laufwerk voll" darstellt (`ERROR_DISK_FULL = 112`).
pub fn is_disk_full_error(err: &io::Error) -> bool {
    matches!(err.raw_os_error(), Some(112) | Some(39))
        || err.kind() == io::ErrorKind::StorageFull
}

/// Prüft ob ein kritischer Laufwerksfehler vorliegt (Gerät entfernt / I/O-Fehler).
///
/// - 21: `ERROR_NOT_READY`
/// - 433: `ERROR_NO_SUCH_DEVICE`
/// - 1117: `ERROR_IO_DEVICE`
/// - 1167: `ERROR_DEVICE_NOT_CONNECTED`
pub fn is_critical_drive_error(err: &io::Error) -> bool {
    matches!(err.raw_os_error(), Some(21) | Some(433) | Some(1117) | Some(1167))
}
