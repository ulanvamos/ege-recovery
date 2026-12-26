//! exFAT, used by most large SD cards and USB sticks.

use super::{Chance, Content, DeletedFile, Extent, Watch, dos_time, rate, u16_at, u32_at, u64_at};
use crate::error::{Result, other};
use crate::source::Source;
use std::collections::HashSet;

struct ExFat {
    heap: u64,
    cluster: u64,
    end: u32,
    table: Vec<u8>,
    bitmap: Vec<u8>,
}

impl ExFat {
    fn valid(&self, c: u32) -> bool {
        (2..self.end).contains(&c)
    }
    fn free(&self, c: u32) -> bool {
        self.valid(c) && self.bitmap.get((c as usize - 2) / 8).is_some_and(|b| b >> ((c - 2) % 8) & 1 == 0)
    }
    fn chain(&self, first: u32, limit: usize) -> Vec<u32> {
        let (mut out, mut at) = (Vec::new(), first);
        while self.valid(at) && out.len() < limit {
            out.push(at);
            at = u32_at(&self.table, at as usize * 4);
        }
        out
    }
    fn extents(&self, clusters: &[u32], size: u64) -> Vec<Extent> {
        let mut out: Vec<Extent> = Vec::new();
        for &c in clusters {
            let start = self.heap + (c as u64 - 2) * self.cluster;
            match out.last_mut() {
                Some(e) if e.offset == Some(start - e.length) => e.length += self.cluster,
                _ => out.push(Extent { offset: Some(start), length: self.cluster }),
            }
        }
        super::ntfs::trim(&mut out, size);
        out
    }
    fn clusters(&self, entry: &Entry) -> Vec<u32> {
        let need = entry.size.div_ceil(self.cluster) as usize;
        let straight = || (entry.first..self.end).filter(|&c| self.valid(c)).take(need).collect::<Vec<_>>();
        if entry.contiguous {
            return straight();
        }
        let chain = self.chain(entry.first, need);
        if chain.len() == need || !entry.deleted {
            return chain;
        }
        if self.free(entry.first) {
            return (entry.first..self.end).filter(|&c| self.free(c)).take(need).collect();
        }
        straight()
    }
}

struct Entry {
    name: String,
    folder: bool,
    deleted: bool,
    contiguous: bool,
    first: u32,
    size: u64,
    valid: u64,
    modified: i64,
}

fn entries(data: &[u8]) -> Vec<Entry> {
    let raws = data.as_chunks::<32>().0;
    let (mut out, mut at) = (Vec::new(), 0);
    while at < raws.len() && raws[at][0] != 0 {
        let head = &raws[at];
        at += 1;
        if head[0] & 0x7F != 0x05 {
            continue;
        }
        let deleted = head[0] & 0x80 == 0;
        let Some(stream) = raws.get(at).filter(|s| s[0] & 0x7F == 0x40) else { continue };
        let length = stream[3] as usize;
        let mut units = Vec::new();
        for part in raws[at + 1..].iter().take(length.div_ceil(15)).take_while(|p| p[0] & 0x7F == 0x41) {
            units.extend(part[2..].as_chunks::<2>().0.iter().map(|c| u16_at(c, 0)));
        }
        if units.len() < length || length == 0 {
            continue;
        }
        units.truncate(length);
        out.push(Entry {
            name: String::from_utf16_lossy(&units),
            folder: head[4] & 0x10 != 0,
            deleted,
            contiguous: stream[1] & 2 != 0,
            first: u32_at(stream, 20),
            size: u64_at(stream, 24),
            valid: u64_at(stream, 8),
            modified: dos_time(u16_at(head, 14), u16_at(head, 12)),
        });
        at += 1 + length.div_ceil(15);
    }
    out
}

pub fn scan(source: &Source, start: u64, watch: &Watch) -> Result<(Vec<DeletedFile>, bool)> {
    let boot = source.read(start, 512);
    let (sector_bits, cluster_bits) = (boot[108], boot[109]);
    if !(9..=12).contains(&sector_bits) || sector_bits + cluster_bits > 25 {
        return other("exFAT başlangıç bilgisi bozuk");
    }
    let (sector, cluster) = (1u64 << sector_bits, 1u64 << (sector_bits + cluster_bits));
    let count = u32_at(&boot, 92).min(0xFFFF_FFF0);
    let table = source.read(start + u32_at(&boot, 80) as u64 * sector, (count as usize + 2) * 4);
    let mut fs = ExFat { heap: start + u32_at(&boot, 88) as u64 * sector, cluster, end: count + 2, table, bitmap: vec![] };

    let read = |fs: &ExFat, clusters: &[u32], size: u64| {
        super::read_extents(source, &fs.extents(clusters, size), 0, size.min(1 << 32) as usize)
    };
    let root = fs.chain(u32_at(&boot, 96), 65536);
    let root_data = read(&fs, &root, root.len() as u64 * cluster);
    for raw in root_data.as_chunks::<32>().0.iter().filter(|r| r[0] == 0x81) {
        let size = u64_at(raw, 24);
        let clusters = fs.chain(u32_at(raw, 20), size.div_ceil(cluster) as usize);
        fs.bitmap = read(&fs, &clusters, size);
    }
    let mut stack = vec![(root_data, String::new(), false)];
    let (mut files, mut seen) = (Vec::new(), HashSet::new());
    let mut complete = !fs.bitmap.is_empty();
    while let Some((data, folder, inside_deleted)) = stack.pop() {
        if source.is_gone() || (watch.stopped)() {
            complete = false;
            break;
        }
        for mut entry in entries(&data) {
            // Windows may delete a folder without ever marking the files inside it.
            entry.deleted |= inside_deleted;
            if entry.folder {
                let path = if folder.is_empty() { entry.name.clone() } else { format!("{folder}/{}", entry.name) };
                // The old entry of a moved folder points at a place that is still in use.
                let usable = !entry.deleted || fs.free(entry.first);
                if usable && folder.matches('/').count() < 64 && seen.insert(entry.first) {
                    let size = entry.size.min(256 << 20);
                    stack.push((read(&fs, &fs.clusters(&entry), size), path, entry.deleted));
                }
            } else if entry.deleted && entry.size > 0 {
                files.push(DeletedFile {
                    content: Content::Extents(fs.extents(&fs.clusters(&entry), entry.size)),
                    name: entry.name,
                    folder: folder.clone(),
                    size: entry.size,
                    valid: entry.valid.min(entry.size),
                    modified: entry.modified,
                    chance: Chance::Unrated,
                    reason: String::new(),
                });
            }
        }
        (watch.progress)(files.len() as u64);
    }
    let taken = |at: u64| !fs.free(((at - fs.heap) / fs.cluster) as u32 + 2);
    complete = complete && rate(source, &mut files, cluster, &taken, watch);
    Ok((files, complete))
}
