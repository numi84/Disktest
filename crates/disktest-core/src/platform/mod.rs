use std::alloc::{alloc_zeroed, dealloc, Layout};
use std::fs::{File, OpenOptions};
use std::io;
use std::ops::{Deref, DerefMut};
use std::path::Path;
use std::ptr::NonNull;

#[cfg(not(any(windows, unix)))]
use crate::disk_info::VolumeInfo;

#[cfg(unix)]
mod posix;
#[cfg(windows)]
pub(crate) mod windows;

#[cfg(unix)]
pub use posix::{
    flush_file_cache, get_sector_size, get_volume_info, is_critical_drive_error,
    is_direct_io_available, is_disk_full_error, open_file_direct_read, open_file_direct_write,
};
#[cfg(windows)]
pub use windows::{
    flush_file_cache, get_sector_size, get_volume_info, is_critical_drive_error,
    is_direct_io_available, is_disk_full_error, open_file_direct_read, open_file_direct_write,
};

#[cfg(not(any(windows, unix)))]
pub fn open_file_direct_read(path: &Path) -> io::Result<File> {
    File::open(path)
}

#[cfg(not(any(windows, unix)))]
pub fn open_file_direct_write(path: &Path, truncate: bool) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(truncate)
        .open(path)
}

#[cfg(not(any(windows, unix)))]
pub fn flush_file_cache(_path: &Path, _direct_io_active: bool) -> bool {
    false
}

#[cfg(not(any(windows, unix)))]
pub fn get_sector_size(_path: &Path) -> u32 {
    4096
}

#[cfg(not(any(windows, unix)))]
pub fn get_volume_info(_path: &Path) -> VolumeInfo {
    VolumeInfo::unknown()
}

#[cfg(not(any(windows, unix)))]
pub fn is_direct_io_available() -> bool {
    false
}

#[cfg(not(any(windows, unix)))]
pub fn is_disk_full_error(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::StorageFull
}

#[cfg(not(any(windows, unix)))]
pub fn is_critical_drive_error(_err: &io::Error) -> bool {
    false
}

/// Sektor-ausgerichteter Speicherbuffer für Direct I/O (`FILE_FLAG_NO_BUFFERING` / `O_DIRECT`).
///
/// Garantiert eine Ausrichtung auf mindestens `4096` Bytes (oder eine größere Potenz von 2).
pub struct AlignedBuffer {
    ptr: NonNull<u8>,
    len: usize,
    layout: Layout,
}

// SAFETY: Der Buffer besitzt seine Allokation exklusiv und enthält nur `u8`-Bytes.
unsafe impl Send for AlignedBuffer {}
unsafe impl Sync for AlignedBuffer {}

impl AlignedBuffer {
    /// Erstellt einen neuen, mit Nullen initialisierten, ausgerichteten Buffer.
    pub fn new(len: usize, align: usize) -> io::Result<Self> {
        let effective_align = align.max(4096).next_power_of_two();
        let effective_len = len.max(1);
        let layout = Layout::from_size_align(effective_len, effective_align)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;

        // SAFETY: layout.size() > 0 und alignment ist eine Zweierpotenz.
        let raw = unsafe { alloc_zeroed(layout) };
        let ptr = NonNull::new(raw).ok_or_else(|| {
            io::Error::new(io::ErrorKind::OutOfMemory, "Allokation fehlgeschlagen")
        })?;

        Ok(Self { ptr, len, layout })
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn alignment(&self) -> usize {
        self.layout.align()
    }
}

impl Deref for AlignedBuffer {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        // SAFETY: `ptr` ist gültig für `self.layout.size() >= self.len` Bytes.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

impl DerefMut for AlignedBuffer {
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: `ptr` ist exklusiv im Besitz und gültig für `self.len` Bytes.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}

impl Drop for AlignedBuffer {
    fn drop(&mut self) {
        // SAFETY: `ptr` wurde mit exakt diesem `layout` über `alloc_zeroed` erzeugt.
        unsafe {
            dealloc(self.ptr.as_ptr(), self.layout);
        }
    }
}

/// Prüft ob Datei-Öffnung im Direct-I/O-Modus sicher möglich ist (Sektor-Alignment von
/// `chunk_size`, Dateigröße und `start_offset`) und gibt `(File, used_direct_io)` zurück.
pub fn open_read_direct_or_buffered(
    path: &Path,
    use_direct_io: bool,
    chunk_size: usize,
    start_offset: u64,
) -> io::Result<(File, bool)> {
    if use_direct_io && is_direct_io_available() {
        let sector_size = get_sector_size(path) as u64;
        let file_len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        let aligned = sector_size > 0
            && (chunk_size as u64).is_multiple_of(sector_size)
            && file_len.is_multiple_of(sector_size)
            && start_offset.is_multiple_of(sector_size);
        if aligned {
            if let Ok(file) = open_file_direct_read(path) {
                return Ok((file, true));
            }
        }
    }
    Ok((File::open(path)?, false))
}

/// Öffnet eine Datei zum Schreiben im Direct-I/O-Modus, falls `chunk_size` und `start_offset`
/// sektor-ausgerichtet sind; fällt sonst sauber auf gepuffertes Schreiben zurück.
pub fn open_write_direct_or_buffered(
    path: &Path,
    use_direct_io: bool,
    truncate: bool,
    chunk_size: usize,
    start_offset: u64,
) -> io::Result<(File, bool)> {
    if use_direct_io && is_direct_io_available() {
        let sector_size = get_sector_size(path) as u64;
        let aligned = sector_size > 0
            && (chunk_size as u64).is_multiple_of(sector_size)
            && start_offset.is_multiple_of(sector_size);
        if aligned {
            if let Ok(file) = open_file_direct_write(path, truncate) {
                return Ok((file, true));
            }
        }
    }
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(truncate)
        .open(path)?;
    Ok((file, false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn test_aligned_buffer_alignment() {
        let mut buf = AlignedBuffer::new(8192, 512).unwrap();
        assert_eq!(buf.len(), 8192);
        assert_eq!(buf.as_ptr() as usize % 4096, 0);
        buf[0] = 0xAA;
        buf[8191] = 0x55;
        assert_eq!(buf[0], 0xAA);
        assert_eq!(buf[8191], 0x55);
    }

    #[test]
    fn test_open_read_direct_or_buffered_alignment_fallback() {
        let dir = tempfile::tempdir().unwrap();

        let unaligned_path = dir.path().join("unaligned.dat");
        std::fs::write(&unaligned_path, vec![0xABu8; 1000]).unwrap();
        let (mut f, used_direct) =
            open_read_direct_or_buffered(&unaligned_path, true, 1000, 0).unwrap();
        assert!(!used_direct);
        let mut out = vec![0u8; 1000];
        f.read_exact(&mut out).unwrap();
        assert!(out.iter().all(|&b| b == 0xAB));

        let aligned_path = dir.path().join("aligned.dat");
        std::fs::write(&aligned_path, vec![0xCDu8; 8192]).unwrap();
        let (mut f2, used_direct2) =
            open_read_direct_or_buffered(&aligned_path, true, 4096, 0).unwrap();
        assert_eq!(used_direct2, is_direct_io_available());
        let mut buf = AlignedBuffer::new(4096, 4096).unwrap();
        f2.read_exact(&mut buf).unwrap();
        assert!(buf.iter().all(|&b| b == 0xCD));

        let (_, used_direct3) =
            open_read_direct_or_buffered(&aligned_path, true, 4096, 123).unwrap();
        assert!(!used_direct3);
    }

    #[test]
    fn test_open_write_direct_or_buffered_roundtrip() {
        let dir = tempfile::tempdir().unwrap();

        // Aligned write + read roundtrip
        let aligned_path = dir.path().join("direct_write.dat");
        let mut wbuf = AlignedBuffer::new(4096, 4096).unwrap();
        wbuf.fill(0x5A);
        let (mut wf, used_direct_w) =
            open_write_direct_or_buffered(&aligned_path, true, true, 4096, 0).unwrap();
        assert_eq!(used_direct_w, is_direct_io_available());
        wf.write_all(&wbuf).unwrap();
        wf.sync_all().unwrap();
        drop(wf);

        flush_file_cache(&aligned_path, used_direct_w);

        let (mut rf, used_direct_r) =
            open_read_direct_or_buffered(&aligned_path, true, 4096, 0).unwrap();
        assert_eq!(used_direct_r, is_direct_io_available());
        let mut rbuf = AlignedBuffer::new(4096, 4096).unwrap();
        rf.read_exact(&mut rbuf).unwrap();
        assert_eq!(&*wbuf, &*rbuf);

        // Unaligned write falls back to buffered I/O
        let unaligned_path = dir.path().join("unaligned_write.dat");
        let (mut wf2, used_direct_w2) =
            open_write_direct_or_buffered(&unaligned_path, true, true, 1000, 0).unwrap();
        assert!(!used_direct_w2);
        wf2.write_all(&[0x11; 1000]).unwrap();
    }
}
