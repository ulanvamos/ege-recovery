//! NTFS: reads the master file table directly and collects records of deleted files.

use super::{Chance, Content, DeletedFile, Extent, Watch, rate, u16_at, u32_at, u64_at};
use crate::error::{Result, other};
use crate::source::Source;
use std::collections::HashMap;

const UNKNOWN_FOLDER: &str = "Klasörü bilinmiyor";
const ROOT: u64 = 5;
const COMPRESSED: u16 = 0x0001;
const ENCRYPTED: u16 = 0x4000;

struct Geometry {
    start: u64,
    cluster: u64,
    record: usize,
    mft: u64,
    mirror: u64,
    size: u64,
}

#[derive(Default, Clone)]
struct Data {
    resident: Option<Vec<u8>>,
    /// Pieces with their first virtual cluster; a fragmented file has several.
    pieces: Vec<(u64, Vec<Extent>)>,
    size: u64,
    valid: u64,
    flags: u16,
    unit: u64,
}

struct Name {
    parent: u64,
    parent_seq: u16,
    text: String,
}

struct Record {
    in_use: bool,
    folder: bool,
    seq: u16,
    base: u64,
    name: Option<Name>,
    modified: i64,
    data: Option<Data>,
    list: Option<Data>,
}

struct Folder {
    name: Name,
    seq: u16,
    in_use: bool,
}

fn geometry(source: &Source, start: u64) -> Result<Geometry> {
    let boot = source.read(start, 512);
    let sector = u16_at(&boot, 11) as u64;
    let per_cluster = match boot.get(13).copied().unwrap_or(0) {
        n @ 1..=128 => n as u64,
        n => 1 << (256 - n as u32).min(31),
    };
    let cluster = sector * per_cluster;
    let record = match boot.get(64).copied().unwrap_or(0) as i8 {
        n if n > 0 => n as u64 * cluster,
        n => 1u64 << (n.unsigned_abs() as u32).min(31),
    };
    if !matches!(sector, 512 | 1024 | 2048 | 4096) || cluster > 2 << 20 || !(512..=65536).contains(&record) {
        return other("NTFS başlangıç bilgisi bozuk");
    }
    Ok(Geometry {
        start,
        cluster,
        record: record as usize,
        mft: u64_at(&boot, 48),
        mirror: u64_at(&boot, 56),
        size: u64_at(&boot, 40).saturating_mul(sector),
    })
}

/// Decode the list of clusters. `None` when it is damaged.
fn runs(geo: &Geometry, data: &[u8]) -> Option<Vec<Extent>> {
    let (mut at, mut cluster, mut out) = (0, 0i64, Vec::new());
    while let Some(&head) = data.get(at) {
        if head == 0 {
            return Some(out);
        }
        let (n, m) = ((head & 15) as usize, (head >> 4) as usize);
        if n == 0 || n > 8 || m > 8 {
            return None;
        }
        let number = |from: usize, width: usize| -> Option<i64> {
            let bytes = data.get(from..from + width)?;
            let mut value = if bytes[width - 1] & 0x80 != 0 { -1i64 } else { 0 };
            for &b in bytes.iter().rev() {
                value = value << 8 | b as i64;
            }
            Some(value)
        };
        let length = number(at + 1, n)?;
        if length <= 0 || length as u64 > geo.size / geo.cluster + 1 {
            return None;
        }
        let offset = if m == 0 {
            None
        } else {
            cluster = cluster.checked_add(number(at + 1 + n, m)?)?;
            if cluster < 0 || cluster as u64 * geo.cluster >= geo.size {
                return None;
            }
            Some(geo.start + cluster as u64 * geo.cluster)
        };
        out.push(Extent { offset, length: length as u64 * geo.cluster });
        at += 1 + n + m;
    }
    Some(out)
}

fn fixup(record: &mut [u8]) -> bool {
    let (offset, count) = (u16_at(record, 4) as usize, u16_at(record, 6) as usize);
    if !record.starts_with(b"FILE") || count < 2 || (count - 1) * 512 > record.len() || offset + count * 2 > record.len() {
        return false;
    }
    let check = [record[offset], record[offset + 1]];
    for i in 1..count {
        let end = i * 512;
        if record[end - 2..end] != check {
            return false;
        }
        record[end - 2] = record[offset + i * 2];
        record[end - 1] = record[offset + i * 2 + 1];
    }
    true
}

pub fn unix_time(filetime: u64) -> i64 {
    if filetime == 0 { 0 } else { (filetime / 10_000_000) as i64 - 11_644_473_600 }
}

fn attribute_data(geo: &Geometry, attr: &[u8], resident: bool, flags: u16) -> Option<Data> {
    if resident {
        let (length, offset) = (u32_at(attr, 16) as usize, u16_at(attr, 20) as usize);
        let bytes = attr.get(offset..offset.checked_add(length)?)?.to_vec();
        return Some(Data { size: length as u64, valid: length as u64, resident: Some(bytes), flags, ..Data::default() });
    }
    let first = u64_at(attr, 16);
    let list = runs(geo, attr.get(u16_at(attr, 32) as usize..)?)?;
    let unit = 1u64 << (u16_at(attr, 34) as u32).min(16);
    let (size, valid) = if first == 0 { (u64_at(attr, 48), u64_at(attr, 56)) } else { (0, 0) };
    Some(Data { resident: None, pieces: vec![(first, list)], size, valid, flags, unit: unit * geo.cluster })
}

fn parse(geo: &Geometry, raw: &mut [u8]) -> Option<Record> {
    if !fixup(raw) {
        return None;
    }
    let flags = u16_at(raw, 22);
    let mut record = Record {
        in_use: flags & 1 != 0,
        folder: flags & 2 != 0,
        seq: u16_at(raw, 16),
        base: u64_at(raw, 32) & 0xFFFF_FFFF_FFFF,
        name: None,
        modified: 0,
        data: None,
        list: None,
    };
    let mut at = u16_at(raw, 20) as usize;
    let mut best = u8::MAX;
    while at + 24 <= raw.len() {
        let (kind, length) = (u32_at(raw, at), u32_at(raw, at + 4) as usize);
        if kind == 0xFFFF_FFFF || length < 24 || at + length > raw.len() {
            break;
        }
        let attr = &raw[at..at + length];
        let (resident, named, flags) = (attr[8] == 0, attr[9] != 0, u16_at(attr, 12));
        let value = u16_at(attr, 20) as usize;
        match kind {
            0x10 if resident => record.modified = unix_time(u64_at(attr, value + 8)),
            0x20 => record.list = attribute_data(geo, attr, resident, flags),
            0x30 if resident && attr.len() >= value + 66 => {
                // Prefer the long name over the old 8.3 one.
                let rank = if attr[value + 65] == 2 { 1 } else { 0 };
                let end = value + 66 + attr[value + 64] as usize * 2;
                if rank < best && attr.len() >= end {
                    best = rank;
                    let units: Vec<u16> = attr[value + 66..end].as_chunks::<2>().0.iter().map(|c| u16_at(c, 0)).collect();
                    let parent = u64_at(attr, value);
                    record.name = Some(Name {
                        parent: parent & 0xFFFF_FFFF_FFFF,
                        parent_seq: (parent >> 48) as u16,
                        text: String::from_utf16_lossy(&units),
                    });
                }
            }
            0x80 if !named => record.data = attribute_data(geo, attr, resident, flags),
            _ => {}
        }
        at += length;
    }
    Some(record)
}

fn read_all(source: &Source, data: &Data) -> Vec<u8> {
    match &data.resident {
        Some(bytes) => bytes.clone(),
        None => super::read_extents(source, &joined(&data.pieces), 0, data.size.min(1 << 32) as usize),
    }
}

fn joined(pieces: &[(u64, Vec<Extent>)]) -> Vec<Extent> {
    pieces.iter().flat_map(|p| p.1.iter().copied()).collect()
}

fn covered(extents: &[Extent]) -> u64 {
    extents.iter().map(|e| e.length).sum()
}

/// Where the master file table itself is stored.
fn table_extents(source: &Source, geo: &Geometry) -> Result<(Vec<Extent>, u64)> {
    let read = |offset: u64| {
        let mut raw = source.read(offset, geo.record);
        parse(geo, &mut raw)
    };
    let first = [geo.mft, geo.mirror]
        .iter()
        .find_map(|c| read(geo.start + c.saturating_mul(geo.cluster)).filter(|r| r.data.as_ref().is_some_and(|d| !d.pieces.is_empty())));
    let Some(Record { data: Some(mut data), list, .. }) = first else {
        return other("dosya tablosu bulunamadı, derin tarama deneyin");
    };
    if let Some(list) = list {
        // A very fragmented table continues in other records.
        let entries = read_all(source, &list);
        let mut at = 0;
        while at + 26 <= entries.len() {
            let length = u16_at(&entries, at + 4) as usize;
            let (kind, vcn, number) = (u32_at(&entries, at), u64_at(&entries, at + 8), u64_at(&entries, at + 16) & 0xFFFF_FFFF_FFFF);
            if kind == 0x80 && vcn > 0 {
                let raw = super::read_extents(source, &joined(&data.pieces), number * geo.record as u64, geo.record);
                let mut raw = raw;
                if raw.len() == geo.record
                    && let Some(Record { data: Some(more), .. }) = parse(geo, &mut raw)
                {
                    data.pieces.extend(more.pieces);
                    data.pieces.sort_by_key(|p| p.0);
                }
            }
            if length < 26 {
                break;
            }
            at += length;
        }
    }
    Ok((joined(&data.pieces), data.size))
}

fn folder_path(folders: &HashMap<u64, Folder>, name: &Name) -> String {
    let (mut parts, mut number, mut seq) = (Vec::new(), name.parent, name.parent_seq);
    while number != ROOT {
        match folders.get(&number) {
            // Deleting a record raises its sequence number by one.
            Some(f) if parts.len() < 128 && (f.seq == seq || (!f.in_use && f.seq == seq.wrapping_add(1))) => {
                parts.push(f.name.text.as_str());
                (number, seq) = (f.name.parent, f.name.parent_seq);
            }
            _ => {
                parts.push(UNKNOWN_FOLDER);
                break;
            }
        }
    }
    parts.reverse();
    parts.join("/")
}

pub fn scan(source: &Source, start: u64, watch: &Watch) -> Result<(Vec<DeletedFile>, bool)> {
    let geo = geometry(source, start)?;
    let (table, table_size) = table_extents(source, &geo)?;
    let mut folders = HashMap::new();
    let mut deleted: Vec<(u64, Record)> = Vec::new();
    let mut extra: HashMap<u64, Vec<Data>> = HashMap::new();
    let mut bitmap = Vec::new();
    let chunk = (1 << 20) / geo.record * geo.record;
    let (mut position, mut complete) = (0u64, true);
    while position < table_size {
        if source.is_gone() || (watch.stopped)() {
            complete = false;
            break;
        }
        let mut block = super::read_extents(source, &table, position, chunk.min((table_size - position) as usize));
        if block.is_empty() {
            break;
        }
        for (i, raw) in block.chunks_exact_mut(geo.record).enumerate() {
            let number = position / geo.record as u64 + i as u64;
            let Some(mut record) = parse(&geo, raw) else { continue };
            if number == 6 {
                bitmap = record.data.as_ref().map(|d| read_all(source, d)).unwrap_or_default();
            }
            if record.base != 0 {
                if let (false, Some(data)) = (record.in_use, record.data.take()) {
                    extra.entry(record.base).or_default().push(data);
                }
            } else if record.folder {
                if let Some(name) = record.name.take() {
                    folders.insert(number, Folder { name, seq: record.seq, in_use: record.in_use });
                }
            } else if !record.in_use && number >= 16 && record.name.is_some() {
                deleted.push((number, record));
            }
        }
        position += block.len() as u64;
        (watch.progress)(deleted.len() as u64);
    }

    let mut files = Vec::new();
    for (number, record) in deleted {
        let Some(name) = record.name else { continue };
        let mut data = record.data.unwrap_or_default();
        for more in extra.remove(&number).unwrap_or_default() {
            if more.size > 0 {
                (data.size, data.valid, data.flags, data.unit) = (more.size, more.valid, more.flags, more.unit);
            }
            data.pieces.extend(more.pieces);
        }
        if data.size == 0 {
            continue;
        }
        data.pieces.sort_by_key(|p| p.0);
        data.pieces.dedup_by_key(|p| p.0);
        let mut extents = joined(&data.pieces);
        let whole = data.resident.is_some() || covered(&extents) >= data.size;
        let compressed = data.flags & COMPRESSED != 0 && data.resident.is_none();
        if !compressed {
            trim(&mut extents, data.size);
        }
        let mut file = DeletedFile {
            folder: folder_path(&folders, &name),
            name: name.text,
            size: data.size,
            valid: data.valid,
            modified: record.modified,
            content: match data.resident {
                Some(bytes) => Content::Resident(bytes),
                None if compressed => Content::Compressed(extents, data.unit),
                None => Content::Extents(extents),
            },
            chance: Chance::Unrated,
            reason: String::new(),
        };
        if data.flags & ENCRYPTED != 0 {
            (file.chance, file.reason) = (Chance::Partial, "Windows ile şifrelenmiş, açmak için sahibinin anahtarı gerekir".into());
        } else if !whole {
            (file.chance, file.reason) = (Chance::Partial, "Yer bilgisinin bir bölümü kaybolmuş".into());
        }
        files.push(file);
    }
    let taken = |at: u64| {
        let cluster = (at - geo.start) / geo.cluster;
        bitmap.get((cluster / 8) as usize).is_some_and(|b| b >> (cluster % 8) & 1 == 1)
    };
    if bitmap.is_empty() {
        complete = false; // without it nothing can be promised
    }
    complete = complete && rate(source, &mut files, geo.cluster, &taken, watch);
    Ok((files, complete))
}

pub(super) fn trim(extents: &mut Vec<Extent>, size: u64) {
    let mut left = size;
    extents.retain_mut(|e| {
        e.length = e.length.min(left);
        left -= e.length;
        e.length > 0
    });
}

pub fn read_compressed(source: &Source, extents: &[Extent], unit: u64, offset: u64, length: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(length);
    let mut number = offset / unit;
    let mut skip = (offset % unit) as usize;
    while out.len() < length {
        let (from, to) = (number * unit, (number + 1) * unit);
        let (mut stored, mut present, mut position) = (Vec::new(), 0, 0u64);
        for e in extents {
            let (a, b) = (from.max(position), to.min(position + e.length));
            if a < b {
                present += b - a;
                if let Some(start) = e.offset {
                    stored.extend(source.read(start + a - position, (b - a) as usize));
                }
            }
            position += e.length;
            if position >= to {
                break;
            }
        }
        if present == 0 {
            break;
        }
        let mut data = if stored.is_empty() || stored.len() as u64 >= present { stored } else { lznt1(&stored, unit as usize) };
        data.resize(present as usize, 0);
        let part = &data[skip.min(data.len())..];
        out.extend_from_slice(&part[..part.len().min(length - out.len())]);
        skip = 0;
        number += 1;
    }
    out
}

/// The compression used by NTFS. Stops quietly at damaged data.
fn lznt1(data: &[u8], limit: usize) -> Vec<u8> {
    let (mut out, mut at) = (Vec::with_capacity(limit), 0);
    while at + 2 <= data.len() && out.len() < limit {
        let head = u16_at(data, at);
        if head == 0 {
            break;
        }
        let end = (at + 3 + (head & 0xFFF) as usize).min(data.len());
        at += 2;
        let begin = out.len();
        if head & 0x8000 == 0 {
            out.extend_from_slice(&data[at..end]);
        } else {
            while at < end {
                let flags = data[at];
                at += 1;
                for bit in 0..8 {
                    if at >= end {
                        break;
                    }
                    if flags >> bit & 1 == 0 {
                        out.push(data[at]);
                        at += 1;
                        continue;
                    }
                    let token = u16_at(data, at) as usize;
                    at += 2;
                    let done = out.len() - begin;
                    let mut shift = 12;
                    while shift > 4 && done > 1 << (16 - shift) {
                        shift -= 1;
                    }
                    let (back, count) = ((token >> shift) + 1, (token & ((1 << shift) - 1)) + 3);
                    if back > done || done + count > 4096 {
                        return out;
                    }
                    for _ in 0..count {
                        out.push(out[out.len() - back]);
                    }
                }
            }
        }
        at = end;
        if at < data.len() {
            out.resize(begin + 4096, 0);
        }
    }
    out.truncate(limit);
    out
}

#[cfg(test)]
mod tests {
    use super::lznt1;

    #[test]
    fn lznt1_matches_the_documented_example() {
        let packed = [
            0x38, 0xb0, 0x88, 0x46, 0x23, 0x20, 0x00, 0x20, 0x47, 0x20, 0x41, 0x00, 0x10, 0xa2, 0x47, 0x01, 0xa0, 0x45, 0x20,
            0x44, 0x00, 0x08, 0x45, 0x01, 0x50, 0x79, 0x00, 0xc0, 0x45, 0x20, 0x05, 0x24, 0x13, 0x88, 0x05, 0xb4, 0x02, 0x4a,
            0x44, 0xef, 0x03, 0x58, 0x02, 0x8c, 0x09, 0x16, 0x01, 0x48, 0x45, 0x00, 0xbe, 0x00, 0x9e, 0x00, 0x04, 0x01, 0x18,
            0x90, 0x00,
        ];
        assert_eq!(
            &lznt1(&packed, 4096)[..],
            &b"F# F# G A A G F# E D D E F# F# E E F# F# G A A G F# E D D E F# E D D E E F# D E F# G F# D E F# G F# E D E A F# F# G A A G F# E D D E F# E D D\0"[..]
        );
        // "aaaa..." : one literal followed by a copy of 9 bytes from distance 1
        assert_eq!(lznt1(&[0x03, 0xB0, 0x02, b'a', 0x06, 0x00], 10), b"aaaaaaaaaa");
    }
}
