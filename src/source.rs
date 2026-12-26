//! Read-only access to a disk, a volume or an image file.
//!
//! Nothing here can write to the source: handles are opened for reading only and
//! the `Backend` trait has no write method.

use crate::error::{Error, Result, other};
use std::fs::File;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub trait Backend: Send {
    fn size(&self) -> u64;
    fn sector(&self) -> u64 {
        512
    }
    /// Fill the whole buffer or fail. Offset and length are sector aligned
    /// unless they touch the end of the source.
    fn read(&mut self, offset: u64, buffer: &mut [u8]) -> Result<()>;
}

pub fn is_device(path: &str) -> bool {
    path.starts_with(r"\\.\")
}

struct FileBackend {
    file: File,
    size: u64,
}

impl Backend for FileBackend {
    fn size(&self) -> u64 {
        self.size
    }
    fn read(&mut self, offset: u64, buffer: &mut [u8]) -> Result<()> {
        use std::io::{Read, Seek, SeekFrom};
        self.file.seek(SeekFrom::Start(offset))?;
        self.file.read_exact(buffer).map_err(|_| Error::Unreadable(offset))
    }
}

pub struct Source {
    pub path: String,
    pub size: u64,
    pub sector: u64,
    backend: Mutex<Box<dyn Backend>>,
    bad_reads: AtomicU64,
    gone: AtomicBool,
}

impl Source {
    pub fn open(path: &str) -> Result<Self> {
        if is_device(path) {
            return Ok(Self::with_backend(path, crate::windows::open_device(path)?));
        }
        let file = File::open(path)?;
        let size = file.metadata()?.len();
        if size == 0 {
            return other("Dosya boş.");
        }
        Ok(Self::with_backend(path, Box::new(FileBackend { file, size })))
    }

    pub fn with_backend(path: &str, backend: Box<dyn Backend>) -> Self {
        Self {
            path: path.to_string(),
            size: backend.size(),
            sector: backend.sector().max(512),
            backend: Mutex::new(backend),
            bad_reads: AtomicU64::new(0),
            gone: AtomicBool::new(false),
        }
    }

    /// Unreadable sectors that `read` replaced with zeros so far.
    pub fn bad_reads(&self) -> u64 {
        self.bad_reads.load(Ordering::Relaxed)
    }

    pub fn is_gone(&self) -> bool {
        self.gone.load(Ordering::Relaxed)
    }

    /// Read or fail. Handles sector alignment and stops at the end of the source.
    pub fn read_strict(&self, offset: u64, length: usize) -> Result<Vec<u8>> {
        if offset >= self.size || length == 0 {
            return Ok(Vec::new());
        }
        let end = (offset + length as u64).min(self.size);
        let start = offset - offset % self.sector;
        let stop = end.div_ceil(self.sector).saturating_mul(self.sector).min(self.size);
        let mut data = vec![0; (stop - start) as usize];
        let outcome = self.backend.lock().unwrap_or_else(|e| e.into_inner()).read(start, &mut data);
        if let Err(e) = outcome {
            if matches!(e, Error::Gone) {
                self.gone.store(true, Ordering::Relaxed);
            }
            return Err(e);
        }
        data.truncate((end - start) as usize);
        data.drain(..(offset - start) as usize);
        Ok(data)
    }

    /// Read, replacing unreadable sectors with zeros and counting them.
    /// After an unplug this returns zeros; callers check `is_gone`.
    pub fn read(&self, offset: u64, length: usize) -> Vec<u8> {
        if self.is_gone() {
            return vec![0; length.min(self.size.saturating_sub(offset) as usize)];
        }
        match self.read_strict(offset, length) {
            Ok(data) => data,
            Err(_) if self.is_gone() || length as u64 <= self.sector => {
                self.bad_reads.fetch_add(1, Ordering::Relaxed);
                vec![0; (length as u64).min(self.size.saturating_sub(offset)) as usize]
            }
            Err(_) => {
                let half = ((length as u64 / 2) / self.sector * self.sector).max(self.sector) as usize;
                let mut data = self.read(offset, half);
                data.extend(self.read(offset + half as u64, length - half));
                data
            }
        }
    }
}
