use std::path::Path;

use serde::{Deserialize, Serialize};

/// Health-/S.M.A.R.T.-Momentaufnahme eines Laufwerks (derzeit NVMe Health Information Log).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriveHealthSnapshot {
    pub protocol: String,
    pub critical_warning: u8,
    pub temperature_celsius: Option<i32>,
    pub available_spare_pct: Option<u8>,
    pub percentage_used_pct: Option<u8>,
    pub power_on_hours: Option<u64>,
    pub unsafe_shutdowns: Option<u64>,
    pub media_errors: Option<u64>,
}

impl DriveHealthSnapshot {
    /// Kurze einzeilige Zusammenfassung für Logs und UI.
    pub fn summary_line(&self) -> String {
        let mut parts = Vec::new();
        if let Some(t) = self.temperature_celsius {
            parts.push(format!("Temp: {t} °C"));
        }
        if let Some(spare) = self.available_spare_pct {
            parts.push(format!("Spare: {spare}%"));
        }
        if let Some(used) = self.percentage_used_pct {
            parts.push(format!("Wear: {used}%"));
        }
        if let Some(errs) = self.media_errors {
            parts.push(format!("Media-Errors: {errs}"));
        }
        if parts.is_empty() {
            format!("{} (keine Werte verfügbar)", self.protocol)
        } else {
            format!("{} | {}", self.protocol, parts.join(", "))
        }
    }
}

/// Vergleich zwischen Start- und End-Snapshot eines Tests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthDelta {
    pub before: DriveHealthSnapshot,
    pub after: DriveHealthSnapshot,
    pub temp_delta_c: Option<i32>,
    pub new_media_errors: u64,
}

impl HealthDelta {
    pub fn compute(before: DriveHealthSnapshot, after: DriveHealthSnapshot) -> Self {
        let temp_delta_c = match (before.temperature_celsius, after.temperature_celsius) {
            (Some(b), Some(a)) => Some(a - b),
            _ => None,
        };
        let new_media_errors = match (before.media_errors, after.media_errors) {
            (Some(b), Some(a)) => a.saturating_sub(b),
            _ => 0,
        };
        Self {
            before,
            after,
            temp_delta_c,
            new_media_errors,
        }
    }
}

/// Parst eine 512-Byte NVMe SMART / Health Information Log Page (`LID = 0x02`).
pub fn parse_nvme_health_log(buf: &[u8]) -> Option<DriveHealthSnapshot> {
    if buf.len() < 176 {
        return None;
    }

    let critical_warning = buf[0];
    let temp_kelvin = u16::from_le_bytes([buf[1], buf[2]]);
    let temperature_celsius = if temp_kelvin > 0 {
        Some(temp_kelvin as i32 - 273)
    } else {
        None
    };

    let available_spare_pct = Some(buf[3]);
    let percentage_used_pct = Some(buf[5]);

    let power_on_hours = read_u128_le(&buf[128..144]).map(|v| v as u64);
    let unsafe_shutdowns = read_u128_le(&buf[144..160]).map(|v| v as u64);
    let media_errors = read_u128_le(&buf[160..176]).map(|v| v as u64);

    Some(DriveHealthSnapshot {
        protocol: "NVMe".to_string(),
        critical_warning,
        temperature_celsius,
        available_spare_pct,
        percentage_used_pct,
        power_on_hours,
        unsafe_shutdowns,
        media_errors,
    })
}

fn read_u128_le(slice: &[u8]) -> Option<u128> {
    let bytes: [u8; 16] = slice.try_into().ok()?;
    Some(u128::from_le_bytes(bytes))
}

/// Fragt Health-/S.M.A.R.T.-Werte für das Laufwerk von `path` ab.
///
/// Gibt `None` zurück, wenn das Gerät kein NVMe-Health-Log unterstützt (z. B. einfache
/// USB-Sticks, Netzlaufwerke oder fehlende Berechtigungen).
#[cfg(windows)]
pub fn query_drive_health(path: &Path) -> Option<DriveHealthSnapshot> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Ioctl::{
        NVMeDataTypeLogPage, PropertyStandardQuery, StorageAdapterProtocolSpecificProperty,
        StorageDeviceProtocolSpecificProperty, ProtocolTypeNvme, IOCTL_STORAGE_QUERY_PROPERTY,
        STORAGE_PROTOCOL_DATA_DESCRIPTOR, STORAGE_PROTOCOL_SPECIFIC_DATA, STORAGE_PROPERTY_ID,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;

    use crate::platform::windows::{drive_root_string, extract_volume_device_path};

    const NVME_LOG_PAGE_HEALTH_INFO: u32 = 0x02;
    const NVME_LOG_LEN: usize = 512;

    #[repr(C)]
    struct NvmeHealthQueryBuffer {
        property_id: STORAGE_PROPERTY_ID,
        query_type: i32,
        protocol_data: STORAGE_PROTOCOL_SPECIFIC_DATA,
        data: [u8; NVME_LOG_LEN],
    }

    let root = drive_root_string(path);
    let dev_path = extract_volume_device_path(&root)?;
    let wide: Vec<u16> = OsStr::new(&dev_path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    // SAFETY: `desired_access = 0` erfordert keine Admin-Rechte; wenn der Treiber die IOCTL
    // ablehnt, geben wir sauber `None` zurück.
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
        return None;
    }

    let mut result = None;
    for prop_id in [
        StorageAdapterProtocolSpecificProperty,
        StorageDeviceProtocolSpecificProperty,
    ] {
        let mut buf = NvmeHealthQueryBuffer {
            property_id: prop_id,
            query_type: PropertyStandardQuery,
            protocol_data: STORAGE_PROTOCOL_SPECIFIC_DATA {
                ProtocolType: ProtocolTypeNvme,
                DataType: NVMeDataTypeLogPage as u32,
                ProtocolDataRequestValue: NVME_LOG_PAGE_HEALTH_INFO,
                ProtocolDataRequestSubValue: 0,
                ProtocolDataOffset: std::mem::size_of::<STORAGE_PROTOCOL_SPECIFIC_DATA>() as u32,
                ProtocolDataLength: NVME_LOG_LEN as u32,
                FixedProtocolReturnData: 0,
                ProtocolDataRequestSubValue2: 0,
                ProtocolDataRequestSubValue3: 0,
                ProtocolDataRequestSubValue4: 0,
            },
            data: [0u8; NVME_LOG_LEN],
        };

        let buf_size = std::mem::size_of::<NvmeHealthQueryBuffer>() as u32;
        let mut bytes_returned: u32 = 0;
        // SAFETY: `buf` dient als In/Out-Buffer fester Größe für `IOCTL_STORAGE_QUERY_PROPERTY`.
        let ok = unsafe {
            DeviceIoControl(
                handle,
                IOCTL_STORAGE_QUERY_PROPERTY,
                (&buf as *const NvmeHealthQueryBuffer).cast(),
                buf_size,
                (&mut buf as *mut NvmeHealthQueryBuffer).cast(),
                buf_size,
                &mut bytes_returned,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 || (bytes_returned as usize) < std::mem::size_of::<STORAGE_PROTOCOL_DATA_DESCRIPTOR>()
        {
            continue;
        }
        if buf.protocol_data.ProtocolDataLength as usize >= 176 {
            result = parse_nvme_health_log(&buf.data);
            if result.is_some() {
                break;
            }
        }
    }

    // SAFETY: `handle` wurde erfolgreich geöffnet und wird genau einmal geschlossen.
    unsafe {
        CloseHandle(handle);
    }
    result
}

#[cfg(not(windows))]
pub fn query_drive_health(_path: &Path) -> Option<DriveHealthSnapshot> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_nvme_health_log_and_delta() {
        let mut log = [0u8; 512];
        log[0] = 0x00; // critical warning
        let kelvin: u16 = 318; // 45 °C
        log[1..3].copy_from_slice(&kelvin.to_le_bytes());
        log[3] = 100; // available spare %
        log[5] = 4; // percentage used %
        log[128..144].copy_from_slice(&1234_u128.to_le_bytes()); // power on hours
        log[144..160].copy_from_slice(&5_u128.to_le_bytes()); // unsafe shutdowns
        log[160..176].copy_from_slice(&2_u128.to_le_bytes()); // media errors

        let before = parse_nvme_health_log(&log).unwrap();
        assert_eq!(before.temperature_celsius, Some(45));
        assert_eq!(before.available_spare_pct, Some(100));
        assert_eq!(before.percentage_used_pct, Some(4));
        assert_eq!(before.power_on_hours, Some(1234));
        assert_eq!(before.unsafe_shutdowns, Some(5));
        assert_eq!(before.media_errors, Some(2));
        assert!(before.summary_line().contains("45 °C"));

        let mut after = before.clone();
        after.temperature_celsius = Some(58);
        after.media_errors = Some(3);
        let delta = HealthDelta::compute(before, after);
        assert_eq!(delta.temp_delta_c, Some(13));
        assert_eq!(delta.new_media_errors, 1);
    }

    #[test]
    fn test_parse_nvme_health_log_rejects_short_buffer() {
        assert!(parse_nvme_health_log(&[0u8; 64]).is_none());
    }
}
