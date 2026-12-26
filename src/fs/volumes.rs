//! Finds file systems through the partition table, or directly when there is none.

use super::{u16_at, u32_at, u64_at};
use crate::source::Source;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Ntfs,
    Fat,
    ExFat,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Ntfs => "NTFS",
            Kind::Fat => "FAT",
            Kind::ExFat => "exFAT",
        }
    }
}

pub struct Volume {
    pub offset: u64,
    pub kind: Kind,
}

const RESERVED: [u8; 16] = [0x16, 0xE3, 0xC9, 0xE3, 0x5C, 0x0B, 0xB8, 0x4D, 0x81, 0x7D, 0xF9, 0x2D, 0xF0, 0x02, 0x15, 0xAE];

pub fn identify(boot: &[u8]) -> Option<Kind> {
    if boot.len() < 512 || boot[510..512] != [0x55, 0xAA] {
        return None;
    }
    match &boot[3..11] {
        b"NTFS    " => return Some(Kind::Ntfs),
        b"EXFAT   " => return Some(Kind::ExFat),
        _ => {}
    }
    let sector = u16_at(boot, 11);
    let sane = matches!(sector, 512 | 1024 | 2048 | 4096)
        && boot[13].is_power_of_two()
        && u16_at(boot, 14) > 0
        && matches!(boot[16], 1 | 2)
        && boot[21] >= 0xF0
        && (u16_at(boot, 22) > 0 || u32_at(boot, 36) > 0);
    sane.then_some(Kind::Fat)
}

fn partitions(source: &Source) -> Vec<u64> {
    let mbr = source.read(0, 512);
    if mbr.len() < 512 || mbr[510..512] != [0x55, 0xAA] {
        return gpt(source);
    }
    let mut starts = Vec::new();
    for entry in (446..510).step_by(16) {
        let (kind, start) = (mbr[entry + 4], u32_at(&mbr, entry + 8) as u64);
        match kind {
            0 => {}
            0xEE => return gpt(source),
            0x05 | 0x0F | 0x85 => {
                // Logical partitions form a chain of small tables.
                let mut next = start;
                for _ in 0..128 {
                    let table = source.read(next * source.sector, 512);
                    if table.len() < 512 || table[510..512] != [0x55, 0xAA] {
                        break;
                    }
                    if table[450] != 0 {
                        starts.push((next + u32_at(&table, 454) as u64) * source.sector);
                    }
                    if table[466] == 0 {
                        break;
                    }
                    next = start + u32_at(&table, 470) as u64;
                }
            }
            _ => starts.push(start * source.sector),
        }
    }
    starts
}

fn gpt(source: &Source) -> Vec<u64> {
    let last = (source.size / source.sector).saturating_sub(1) * source.sector;
    for at in [source.sector, last] {
        let header = source.read(at, 512);
        if !header.starts_with(b"EFI PART") {
            continue;
        }
        let (table, count, width) = (u64_at(&header, 72), u32_at(&header, 80).min(1024), u32_at(&header, 84) as usize);
        if !(128..=4096).contains(&width) {
            continue;
        }
        let entries = source.read(table.saturating_mul(source.sector), count as usize * width);
        return entries
            .chunks_exact(width)
            .filter(|e| e[..16] != [0; 16] && e[..16] != RESERVED)
            .map(|e| u64_at(e, 32).saturating_mul(source.sector))
            .collect();
    }
    Vec::new()
}

pub fn find(source: &Source, notes: &mut Vec<String>) -> Vec<Volume> {
    if let Some(kind) = identify(&source.read(0, 512)) {
        return vec![Volume { offset: 0, kind }];
    }
    let starts = partitions(source);
    if starts.is_empty() {
        notes.push("Tanınan bir bölüm veya dosya sistemi yok. Derin tarama deneyin.".into());
    }
    let mut volumes = Vec::new();
    for offset in starts {
        let boot = source.read(offset, 512);
        match identify(&boot) {
            Some(kind) => volumes.push(Volume { offset, kind }),
            None => notes.push(format!(
                "{}. MB'deki bölüm: {}",
                offset >> 20,
                if boot.get(3..11) == Some(b"-FVE-FS-") {
                    "BitLocker ile şifreli. Windows'ta kilidini açıp sürücü harfini tarayın."
                } else {
                    "dosya kayıtları okunamıyor, derin tarama deneyin."
                }
            )),
        }
    }
    volumes
}
