//! FAT12, FAT16 and FAT32.
//!
//! Deleting a file on FAT destroys the first letter of the short name and the list of
//! clusters. The long name, the start and the size survive.

use super::{Chance, Content, DeletedFile, Extent, Watch, dos_time, rate, u16_at, u32_at};
use crate::error::{Result, other};
use crate::media::header_matches;
use crate::source::Source;
use std::collections::HashSet;

struct Fat {
    data: u64,
    cluster: u64,
    /// Highest cluster number plus one.
    end: u32,
    table: Vec<u8>,
    bits: u8,
}

impl Fat {
    fn next(&self, cluster: u32) -> u32 {
        let c = cluster as usize;
        match self.bits {
            12 => {
                let pair = u16_at(&self.table, c + c / 2) as u32;
                if c.is_multiple_of(2) { pair & 0xFFF } else { pair >> 4 }
            }
            16 => u16_at(&self.table, c * 2) as u32,
            _ => u32_at(&self.table, c * 4) & 0x0FFF_FFFF,
        }
    }
    fn valid(&self, cluster: u32) -> bool {
        (2..self.end).contains(&cluster)
    }
    fn free(&self, cluster: u32) -> bool {
        self.valid(cluster) && self.next(cluster) == 0
    }
    fn offset(&self, cluster: u32) -> u64 {
        self.data + (cluster as u64 - 2) * self.cluster
    }
    fn chain(&self, first: u32, limit: usize) -> Vec<u32> {
        let (mut out, mut at) = (Vec::new(), first);
        while self.valid(at) && out.len() < limit {
            out.push(at);
            at = self.next(at);
        }
        out
    }
    fn extents(&self, clusters: impl Iterator<Item = u32>) -> Vec<Extent> {
        let mut out: Vec<Extent> = Vec::new();
        for c in clusters {
            let start = self.offset(c);
            match out.last_mut() {
                Some(e) if e.offset == Some(start - e.length) => e.length += self.cluster,
                _ => out.push(Extent { offset: Some(start), length: self.cluster }),
            }
        }
        out
    }
}

struct Entry {
    name: String,
    folder: bool,
    deleted: bool,
    /// The entry itself was never marked, only a folder above it was deleted.
    unmarked: bool,
    first: u32,
    size: u64,
    modified: i64,
}

fn checksum(short: &[u8]) -> u8 {
    short.iter().fold(0u8, |sum, &b| sum.rotate_right(1).wrapping_add(b))
}

fn long_name(parts: &[[u8; 32]], short: &[u8; 32], deleted: bool) -> Option<String> {
    let sum = parts.first()?[13];
    if parts.iter().any(|p| p[13] != sum) {
        return None;
    }
    let mut units = Vec::new();
    for part in parts.iter().rev() {
        for range in [1..11, 14..26, 28..32] {
            units.extend(part[range].as_chunks::<2>().0.iter().map(|c| u16_at(c, 0)));
        }
    }
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    let name = String::from_utf16_lossy(&units[..end]);
    let mut base: [u8; 11] = short[..11].try_into().ok()?;
    if deleted {
        // The checksum still covers the lost first letter, so it can be tried back in.
        let first = name.chars().next()?.to_ascii_uppercase();
        if first.is_ascii_alphanumeric() {
            base[0] = first as u8;
            return (checksum(&base) == sum).then_some(name);
        }
        return Some(name);
    }
    (checksum(&base) == sum).then_some(name)
}

fn short_name(raw: &[u8; 32], deleted: bool) -> String {
    let text = |bytes: &[u8], lower: bool| {
        let s: String = bytes.iter().map(|&b| if (0x20..0x7F).contains(&b) { b as char } else { '_' }).collect();
        if lower { s.trim_end().to_ascii_lowercase() } else { s.trim_end().to_string() }
    };
    let mut base = raw[..8].to_vec();
    if deleted {
        base[0] = b'_';
    }
    let (stem, ext) = (text(&base, raw[12] & 8 != 0), text(&raw[8..11], raw[12] & 16 != 0));
    if ext.is_empty() { stem } else { format!("{stem}.{ext}") }
}

fn entries(data: &[u8], wide: bool) -> Vec<Entry> {
    let (mut out, mut parts): (Vec<Entry>, Vec<[u8; 32]>) = (Vec::new(), Vec::new());
    for raw in data.as_chunks::<32>().0 {
        if raw[0] == 0 {
            break;
        }
        let deleted = raw[0] == 0xE5;
        if raw[11] & 0x3F == 0x0F {
            if !deleted && raw[0] & 0x40 != 0 {
                parts.clear();
            }
            parts.push(*raw);
            continue;
        }
        let parts = std::mem::take(&mut parts);
        if raw[11] & 0x08 != 0 || raw[0] == b'.' {
            continue;
        }
        let high = if wide { u16_at(raw, 20) as u32 } else { 0 };
        out.push(Entry {
            name: long_name(&parts, raw, deleted).unwrap_or_else(|| short_name(raw, deleted)),
            folder: raw[11] & 0x10 != 0,
            deleted,
            unmarked: !deleted,
            first: high << 16 | u16_at(raw, 26) as u32,
            size: u32_at(raw, 28) as u64,
            modified: dos_time(u16_at(raw, 24), u16_at(raw, 22)),
        });
    }
    out
}

/// Windows clears the upper half of the start cluster when it deletes on FAT32.
/// Try the possible values and keep the one where the content fits the file type.
fn find_start(source: &Source, fat: &Fat, entry: &Entry, folder_cluster: u32) -> (u32, bool) {
    let fits = |c: u32| header_matches(&entry.name, &source.read(fat.offset(c), 1024));
    if entry.unmarked || fat.bits != 32 || entry.first >> 16 != 0 || fat.end >> 16 == 0 {
        return (entry.first, true);
    }
    if fat.free(entry.first) && fits(entry.first) == Some(true) {
        return (entry.first, true);
    }
    let near = folder_cluster >> 16;
    let mut highs: Vec<u32> = (1..=fat.end >> 16).collect();
    highs.sort_by_key(|h| h.abs_diff(near));
    for high in highs {
        let c = high << 16 | entry.first;
        if fat.free(c) && fits(c) == Some(true) {
            return (c, true);
        }
    }
    // A known type that fits nowhere is lost; for unknown types the position stays a guess.
    (entry.first, fits(entry.first).is_some())
}

fn deleted_file(source: &Source, fat: &Fat, entry: Entry, folder: String, folder_cluster: u32) -> DeletedFile {
    let (first, certain) = find_start(source, fat, &entry, folder_cluster);
    let need = entry.size.div_ceil(fat.cluster) as usize;
    // The cluster list is gone. Files are mostly written in one go, around existing ones.
    let clusters: Vec<u32> = if fat.free(first) {
        (first..fat.end).filter(|&c| fat.free(c)).take(need).collect()
    } else {
        (first..fat.end).filter(|&c| fat.valid(c)).take(need).collect()
    };
    let mut extents = fat.extents(clusters.into_iter());
    super::ntfs::trim(&mut extents, entry.size);
    let mut file = DeletedFile {
        name: entry.name,
        folder,
        size: entry.size,
        valid: entry.size,
        modified: entry.modified,
        content: Content::Extents(extents),
        chance: Chance::Unrated,
        reason: String::new(),
    };
    if !certain {
        (file.chance, file.reason) = (Chance::Partial, "Dosyanın diskteki yeri kesin bilinmiyor".into());
    }
    file
}

/// Every folder starts with an entry "." that holds its own position, which also gives
/// back the half that Windows clears on FAT32.
fn folder_start(source: &Source, fat: &Fat, first: u32) -> Option<u32> {
    let highs = if fat.bits == 32 && first >> 16 == 0 { 0..=fat.end >> 16 } else { 0..=0 };
    highs.map(|high| high << 16 | first).find(|&c| {
        let own = |e: &[u8]| (u16_at(e, 20) as u32) << 16 | u16_at(e, 26) as u32;
        // Usually the very first entry; some devices write a long name in front of it.
        fat.free(c)
            && source.read(fat.offset(c), 96).as_chunks::<32>().0.iter().any(|e| {
                e.starts_with(b".          ") && (if fat.bits == 32 { own(e) } else { own(e) & 0xFFFF }) == c
            })
    })
}

fn deleted_folder(source: &Source, fat: &Fat, first: u32) -> Vec<u8> {
    let mut data = Vec::new();
    for c in (first..fat.end).filter(|&c| fat.free(c)).take(256) {
        let part = source.read(fat.offset(c), fat.cluster as usize);
        let plausible = part.as_chunks::<32>().0.iter().take(4).all(|e| e[0] == 0 || (e[0] >= 0x20 || e[0] < 0x15) && e[11] & 0xC0 == 0);
        if !data.is_empty() && !plausible {
            break;
        }
        let ended = part.as_chunks::<32>().0.iter().any(|e| e[0] == 0);
        data.extend(part);
        if ended {
            break;
        }
    }
    data
}

pub fn scan(source: &Source, start: u64, watch: &Watch) -> Result<(Vec<DeletedFile>, bool)> {
    let boot = source.read(start, 512);
    let sector = u16_at(&boot, 11) as u64;
    let cluster = sector * boot[13] as u64;
    let (reserved, copies, root_entries) = (u16_at(&boot, 14) as u64, boot[16] as u64, u16_at(&boot, 17) as u64);
    let pick = |small: u16, large: u32| if small != 0 { small as u64 } else { large as u64 };
    let sectors = pick(u16_at(&boot, 19), u32_at(&boot, 32));
    let table_sectors = pick(u16_at(&boot, 22), u32_at(&boot, 36));
    let root = start + (reserved + copies * table_sectors) * sector;
    let data = root + (root_entries * 32).div_ceil(sector) * sector;
    let count = (start + sectors * sector).saturating_sub(data) / cluster.max(1);
    if cluster == 0 || count == 0 || count > 0x0FFF_FFF5 {
        return other("FAT başlangıç bilgisi bozuk");
    }
    let bits = if root_entries == 0 { 32 } else if count < 4085 { 12 } else { 16 };
    let table = source.read(start + reserved * sector, (table_sectors * sector).min((count + 2) * 4 + sector) as usize);
    let fat = Fat { data, cluster, end: count as u32 + 2, table, bits };

    let read_chain = |first: u32| {
        super::read_extents(source, &fat.extents(fat.chain(first, 65536).into_iter()), 0, usize::MAX >> 1)
    };
    let root_cluster = u32_at(&boot, 44);
    let root_data = if bits == 32 { read_chain(root_cluster) } else { source.read(root, (root_entries * 32) as usize) };
    let mut stack = vec![(root_data, String::new(), root_cluster, false)];
    let (mut files, mut seen) = (Vec::new(), HashSet::new());
    let mut complete = true;
    while let Some((data, folder, folder_cluster, inside_deleted)) = stack.pop() {
        if source.is_gone() || (watch.stopped)() {
            complete = false;
            break;
        }
        for mut entry in entries(&data, bits == 32) {
            // Windows may delete a folder without ever marking the files inside it.
            entry.deleted |= inside_deleted;
            let path = if folder.is_empty() { entry.name.clone() } else { format!("{folder}/{}", entry.name) };
            if entry.folder {
                // The old entry of a moved folder points at a place that is still in use.
                let first = if entry.deleted { folder_start(source, &fat, entry.first) } else { Some(entry.first) };
                if let Some(first) = first.filter(|&f| folder.matches('/').count() < 64 && seen.insert(f)) {
                    let inside = if entry.deleted { deleted_folder(source, &fat, first) } else { read_chain(first) };
                    stack.push((inside, path, first, entry.deleted));
                }
            } else if entry.deleted && entry.size > 0 {
                files.push(deleted_file(source, &fat, entry, folder.clone(), folder_cluster));
            }
        }
        (watch.progress)(files.len() as u64);
    }
    let taken = |at: u64| !fat.free(((at - fat.data) / fat.cluster) as u32 + 2);
    complete = complete && rate(source, &mut files, cluster, &taken, watch);
    Ok((files, complete))
}

#[cfg(test)]
mod tests {
    use super::entries;

    #[test]
    fn old_short_names_lose_only_their_first_letter() {
        let mut raw = *b"\xe5OTLAR  TXT\x20\0\0\0\0\0\0\0\0\0\0\0\0\0\0\x05\0\x10\0\0\0";
        let found = entries(&raw, true);
        assert_eq!((found[0].name.as_str(), found[0].deleted, found[0].first, found[0].size), ("_OTLAR.TXT", true, 5, 16));
        raw[0] = b'N';
        assert_eq!((entries(&raw, true)[0].name.as_str(), entries(&raw, true)[0].deleted), ("NOTLAR.TXT", false));
    }
}
