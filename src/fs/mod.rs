//! Finds deleted files, with names and folders, by reading file system records directly.

pub mod exfat;
pub mod fat;
pub mod ntfs;
pub mod volumes;

use crate::media::header_matches;
use crate::source::Source;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chance {
    Likely,
    Partial,
    Overwritten,
    Erased,
    Unrated,
}

impl Chance {
    pub const ALL: [Chance; 5] = [Chance::Likely, Chance::Partial, Chance::Overwritten, Chance::Erased, Chance::Unrated];
    pub fn label(self) -> &'static str {
        match self {
            Chance::Likely => "Kurtarılabilir görünüyor",
            Chance::Partial => "Kısmi",
            Chance::Overwritten => "Üzerine yazılmış",
            Chance::Erased => "İçerik silinmiş",
            Chance::Unrated => "Denetlenmedi",
        }
    }
}

/// A piece of a file. `offset` is a byte position in the source; None is a hole of zeros.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Extent {
    pub offset: Option<u64>,
    pub length: u64,
}

#[derive(Debug, Clone)]
pub enum Content {
    Resident(Vec<u8>),
    Extents(Vec<Extent>),
    /// NTFS compression; the number is the size of a compression unit in bytes.
    Compressed(Vec<Extent>, u64),
}

#[derive(Debug, Clone)]
pub struct DeletedFile {
    pub name: String,
    pub folder: String,
    pub size: u64,
    /// Bytes beyond this were never written and read as zeros.
    pub valid: u64,
    /// Seconds since 1970, 0 when unknown.
    pub modified: i64,
    pub content: Content,
    pub chance: Chance,
    pub reason: String,
}

impl DeletedFile {
    pub fn path(&self) -> String {
        if self.folder.is_empty() { self.name.clone() } else { format!("{}/{}", self.folder, self.name) }
    }

    fn first_offset(&self) -> u64 {
        match &self.content {
            Content::Resident(_) => 0,
            Content::Extents(e) | Content::Compressed(e, _) => e.iter().find_map(|x| x.offset).unwrap_or(0),
        }
    }

    /// Read part of the file. Shorter than asked only at the end of the known content.
    pub fn read(&self, source: &Source, offset: u64, length: usize) -> Vec<u8> {
        let length = (length as u64).min(self.size.saturating_sub(offset)) as usize;
        let mut data = match &self.content {
            Content::Resident(bytes) => {
                let start = (offset as usize).min(bytes.len());
                bytes[start..(start + length).min(bytes.len())].to_vec()
            }
            Content::Extents(extents) => read_extents(source, extents, offset, length),
            Content::Compressed(extents, unit) => ntfs::read_compressed(source, extents, *unit, offset, length),
        };
        if offset + data.len() as u64 > self.valid {
            let from = self.valid.saturating_sub(offset) as usize;
            data[from..].fill(0);
        }
        data
    }
}

pub fn read_extents(source: &Source, extents: &[Extent], mut offset: u64, mut length: usize) -> Vec<u8> {
    let total: u64 = extents.iter().map(|e| e.length).sum();
    let mut out = Vec::with_capacity(total.saturating_sub(offset).min(length as u64).min(64 << 20) as usize);
    for extent in extents {
        if length == 0 {
            break;
        }
        if offset >= extent.length {
            offset -= extent.length;
            continue;
        }
        let part = (extent.length - offset).min(length as u64) as usize;
        match extent.offset {
            Some(start) => {
                let data = source.read(start + offset, part);
                let short = data.len() < part;
                out.extend(data);
                if short {
                    break; // the record points past the end of the disk
                }
            }
            None => out.resize(out.len() + part, 0),
        }
        length -= part;
        offset = 0;
    }
    out
}

#[derive(Default)]
pub struct ScanResult {
    pub files: Vec<DeletedFile>,
    pub volumes: Vec<String>,
    pub notes: Vec<String>,
    pub stopped: bool,
}

pub struct Watch<'a> {
    pub progress: &'a dyn Fn(u64),
    pub stopped: &'a dyn Fn() -> bool,
}

const SAMPLE: usize = 4096;

/// Second pass, in disk order so that a hard disk does not seek back and forth.
/// `taken` tells whether a byte position now belongs to a living file.
fn rate(source: &Source, files: &mut [DeletedFile], cluster: u64, taken: &dyn Fn(u64) -> bool, watch: &Watch) -> bool {
    files.sort_by_key(DeletedFile::first_offset);
    for (number, file) in files.iter_mut().enumerate() {
        if number % 64 == 0 && (source.is_gone() || (watch.stopped)()) {
            return false;
        }
        if file.chance != Chance::Unrated {
            continue;
        }
        let (mut total, mut lost) = (0u64, 0u64);
        if let Content::Extents(extents) | Content::Compressed(extents, _) = &file.content {
            for extent in extents {
                let Some(start) = extent.offset else { continue };
                for at in (start..start + extent.length).step_by(cluster as usize) {
                    total += 1;
                    lost += taken(at) as u64;
                }
            }
        }
        (file.chance, file.reason) = if total > 0 && lost == total {
            (Chance::Overwritten, "Alanının tamamı başka dosyalara verilmiş".into())
        } else if lost > 0 {
            (Chance::Partial, "Alanının bir bölümü başka dosyalara verilmiş".into())
        } else {
            judge_content(source, file)
        };
    }
    true
}

fn judge_content(source: &Source, file: &DeletedFile) -> (Chance, String) {
    let head = file.read(source, 0, SAMPLE);
    if head.is_empty() {
        return (Chance::Partial, "Verinin yeri bilinmiyor".into());
    }
    let empty = |data: &[u8]| data.iter().all(|&b| b == 0);
    let quarter = file.size / 4;
    let spots = [quarter, 2 * quarter, 3 * quarter, file.size.saturating_sub(SAMPLE as u64)];
    if empty(&head) && spots.iter().all(|&at| empty(&file.read(source, at, SAMPLE))) {
        return (Chance::Erased, "Veri alanı boş okunuyor (SSD temizlemiş olabilir)".into());
    }
    if header_matches(&file.name, &head) == Some(false) {
        return (Chance::Overwritten, "İçerik dosya türüyle uyuşmuyor".into());
    }
    (Chance::Likely, String::new())
}

pub fn scan(source: &Source, watch: &Watch) -> crate::error::Result<ScanResult> {
    let mut result = ScanResult::default();
    for volume in volumes::find(source, &mut result.notes) {
        if (watch.stopped)() {
            result.stopped = true;
            break;
        }
        let found = match volume.kind {
            volumes::Kind::Ntfs => ntfs::scan(source, volume.offset, watch),
            volumes::Kind::Fat => fat::scan(source, volume.offset, watch),
            volumes::Kind::ExFat => exfat::scan(source, volume.offset, watch),
        };
        match found {
            Ok((files, complete)) => {
                result.volumes.push(format!("{} ({}. MB)", volume.kind.label(), volume.offset >> 20));
                result.files.extend(files);
                result.stopped |= !complete;
            }
            Err(e) => result.notes.push(format!("{}. MB'deki bölüm okunamadı: {e}", volume.offset >> 20)),
        }
    }
    if source.is_gone() { Err(crate::error::Error::Gone) } else { Ok(result) }
}

pub(crate) fn u16_at(data: &[u8], at: usize) -> u16 {
    data.get(at..at + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
}
pub(crate) fn u32_at(data: &[u8], at: usize) -> u32 {
    data.get(at..at + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}
pub(crate) fn u64_at(data: &[u8], at: usize) -> u64 {
    u32_at(data, at) as u64 | (u32_at(data, at + 4) as u64) << 32
}

/// FAT and exFAT time stamps, taken as they are (they carry no usable time zone).
pub(crate) fn dos_time(date: u16, time: u16) -> i64 {
    if date == 0 {
        return 0;
    }
    let (y, m, d) = (1980 + (date >> 9) as i64, (date >> 5 & 15) as i64, (date & 31) as i64);
    let (y, m) = if m <= 2 { (y - 1, m + 12) } else { (y, m) };
    let days = 365 * y + y / 4 - y / 100 + y / 400 + (153 * (m - 3) + 2) / 5 + d - 719_469;
    days * 86400 + (time >> 11) as i64 * 3600 + (time >> 5 & 63) as i64 * 60 + (time & 31) as i64 * 2
}
