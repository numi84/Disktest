use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;

use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FlushFileBuffers, GetDiskFreeSpaceW, GetVolumeInformationW,
    FILE_FLAG_NO_BUFFERING, FILE_FLAG_SEQUENTIAL_SCAN, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows_sys::Win32::System::Ioctl::{
    PropertyStandardQuery, StorageAdapterProperty, StorageDeviceSeekPenaltyProperty,
    DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, STORAGE_ADAPTER_DESCRIPTOR,
    STORAGE_PROPERTY_QUERY,
};
use windows_sys::Win32::System::ProcessStatus::K32EmptyWorkingSet;
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use windows_sys::Win32::System::IO::DeviceIoControl;

use crate::disk_info::{BusType, MediaType, VolumeInfo, FAT32_MAX_FILE_SIZE_BYTES};

/// Öffnet eine Datei unter Windows mit `FILE_FLAG_NO_BUFFERING | FILE_FLAG_SEQUENTIAL_SCAN`.
///
/// Erfordert sektor-ausgerichtete Buffer-Adressen, Lesegrößen und Datei-Offsets.
pub fn open_file_direct_read(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_NO_BUFFERING | FILE_FLAG_SEQUENTIAL_SCAN)
        .open(path)
}

/// Öffnet eine Datei zum direkten Schreiben mit `FILE_FLAG_NO_BUFFERING | FILE_FLAG_SEQUENTIAL_SCAN`.
///
/// Erfordert sektor-ausgerichtete Buffer-Adressen, Schreibgrößen und Datei-Offsets.
pub fn open_file_direct_write(path: &Path, truncate: bool) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(truncate)
        .custom_flags(FILE_FLAG_NO_BUFFERING | FILE_FLAG_SEQUENTIAL_SCAN)
        .open(path)
}

/// Leert den Prozess-Working-Set und flusht Dateibuffer auf das physische Laufwerk.
///
/// Bei aktivem Direct I/O + vorherigem `sync_all()` beim Schreiben ist kein zusätzliches
/// `FlushFileBuffers` und kein pauschales `sleep(200ms)` erforderlich.
pub fn flush_file_cache(path: &Path, direct_io_active: bool) -> bool {
    let mut ok = true;

    // 1. RAM-Cache des eigenen Prozesses freigeben
    // SAFETY: GetCurrentProcess gibt ein Pseudo-Handle auf den aktuellen Prozess zurück.
    unsafe {
        if K32EmptyWorkingSet(GetCurrentProcess()) == 0 {
            ok = false;
        }
    }

    // 2. Nur bei gepuffertem I/O explizit Dateibuffer auf Disk flushen
    if !direct_io_active {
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
    }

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

/// Ermittelt Dateisystem, Bus-Typ und Medientyp eines Laufwerks (ohne Admin-Rechte).
pub fn get_volume_info(path: &Path) -> VolumeInfo {
    let root = drive_root_string(path);
    let filesystem = query_filesystem_name(&root);
    let is_fat32 = filesystem
        .as_deref()
        .is_some_and(|fs| fs.eq_ignore_ascii_case("FAT32"));
    let max_file_size_bytes = if is_fat32 {
        Some(FAT32_MAX_FILE_SIZE_BYTES)
    } else {
        None
    };

    let (bus_type, media_type) = match extract_volume_device_path(&root) {
        Some(dev_path) => query_storage_properties(&dev_path),
        None => (BusType::Unknown, MediaType::Unknown),
    };

    VolumeInfo {
        filesystem,
        bus_type,
        media_type,
        max_file_size_bytes,
    }
}

fn query_filesystem_name(root: &str) -> Option<String> {
    let wide: Vec<u16> = OsStr::new(root)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut fs_name = [0u16; 64];
    let mut serial: u32 = 0;
    let mut max_comp: u32 = 0;
    let mut flags: u32 = 0;

    // SAFETY: `wide` ist null-terminiert und `fs_name` hat Kapazität 64 UTF-16-Einheiten.
    let ok = unsafe {
        GetVolumeInformationW(
            wide.as_ptr(),
            std::ptr::null_mut(),
            0,
            &mut serial,
            &mut max_comp,
            &mut flags,
            fs_name.as_mut_ptr(),
            fs_name.len() as u32,
        )
    };
    if ok == 0 {
        return None;
    }
    let end = fs_name.iter().position(|&c| c == 0).unwrap_or(fs_name.len());
    let name = String::from_utf16_lossy(&fs_name[..end]);
    if name.is_empty() {
        None
    } else {
        Some(name)
    }
}

fn query_storage_properties(dev_path: &str) -> (BusType, MediaType) {
    let wide: Vec<u16> = OsStr::new(dev_path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    // SAFETY: `desired_access = 0` fragt nur Metadaten ab (keine Admin-Rechte erforderlich).
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        return (BusType::Unknown, MediaType::Unknown);
    }

    let bus_type = query_bus_type(handle);
    let media_type = query_media_type(handle, bus_type);

    // SAFETY: `handle` wurde erfolgreich geöffnet und wird genau einmal geschlossen.
    unsafe {
        CloseHandle(handle);
    }
    (bus_type, media_type)
}

fn query_bus_type(handle: windows_sys::Win32::Foundation::HANDLE) -> BusType {
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageAdapterProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut desc: STORAGE_ADAPTER_DESCRIPTOR = unsafe { std::mem::zeroed() };
    let mut bytes_returned: u32 = 0;

    // SAFETY: Input/Output-Pointer zeigen auf gültige, korrekt dimensionierte Stack-Strukturen.
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            (&query as *const STORAGE_PROPERTY_QUERY).cast(),
            std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            (&mut desc as *mut STORAGE_ADAPTER_DESCRIPTOR).cast(),
            std::mem::size_of::<STORAGE_ADAPTER_DESCRIPTOR>() as u32,
            &mut bytes_returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 || (bytes_returned as usize) < std::mem::size_of::<STORAGE_ADAPTER_DESCRIPTOR>() {
        return BusType::Unknown;
    }

    // Werte gemäß Windows STORAGE_BUS_TYPE Enum
    match desc.BusType {
        1 => BusType::Scsi,
        3 => BusType::Ata,
        7 => BusType::Usb,
        10 => BusType::Sas,
        11 => BusType::Sata,
        12 | 13 => BusType::SdMmc,
        14..=16 => BusType::Virtual,
        17 => BusType::Nvme,
        _ => BusType::Unknown,
    }
}

fn query_media_type(handle: windows_sys::Win32::Foundation::HANDLE, bus_type: BusType) -> MediaType {
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceSeekPenaltyProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut desc: DEVICE_SEEK_PENALTY_DESCRIPTOR = unsafe { std::mem::zeroed() };
    let mut bytes_returned: u32 = 0;

    // SAFETY: Input/Output-Pointer zeigen auf gültige, korrekt dimensionierte Stack-Strukturen.
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            (&query as *const STORAGE_PROPERTY_QUERY).cast(),
            std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            (&mut desc as *mut DEVICE_SEEK_PENALTY_DESCRIPTOR).cast(),
            std::mem::size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() as u32,
            &mut bytes_returned,
            std::ptr::null_mut(),
        )
    };
    if ok != 0 && (bytes_returned as usize) >= std::mem::size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>()
    {
        return if desc.IncursSeekPenalty == 0 {
            MediaType::Ssd
        } else {
            MediaType::Hdd
        };
    }

    if bus_type == BusType::Nvme {
        MediaType::Ssd
    } else {
        MediaType::Unknown
    }
}

pub(crate) fn extract_volume_device_path(root: &str) -> Option<String> {
    let bytes = root.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        let letter = (bytes[0] as char).to_ascii_uppercase();
        Some(format!(r"\\.\{letter}:"))
    } else {
        None
    }
}

pub(crate) fn drive_root_string(path: &Path) -> String {
    let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let s = abs.to_string_lossy();
    // Entferne evtl. Windows Verbatim-Präfix `\\?\`
    let trimmed = s.strip_prefix(r"\\?\").unwrap_or(&s);
    if trimmed.len() >= 2 && trimmed.as_bytes()[1] == b':' {
        format!("{}:\\", (trimmed.as_bytes()[0] as char).to_ascii_uppercase())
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
