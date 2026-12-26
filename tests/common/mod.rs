#![allow(dead_code)]
//! Builds small disks and media files with known content.

use ege_recovery::error::{Error, Result};
use ege_recovery::fs::{self, DeletedFile, ScanResult, Watch};
use ege_recovery::source::{Backend, Source};
use std::collections::HashSet;
use std::io::{Cursor, Write};

pub fn noise(seed: u64, size: usize) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..size)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 32) as u8
        })
        .collect()
}

pub fn photo(seed: u64, width: u32, height: u32) -> image::RgbImage {
    let dots = noise(seed, (width * height) as usize);
    image::RgbImage::from_fn(width, height, |x, y| {
        let d = dots[(y * width + x) as usize];
        let extra = if d > 240 { d / 2 } else { 0 };
        image::Rgb([(x * 120 / width) as u8 + extra, (y * 120 / height) as u8 + extra, 90 + extra / 2])
    })
}

pub fn picture(format: image::ImageFormat, seed: u64, width: u32, height: u32) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    photo(seed, width, height).write_to(&mut out, format).unwrap();
    out.into_inner()
}

pub fn jpg(seed: u64) -> Vec<u8> {
    picture(image::ImageFormat::Jpeg, seed, 640, 480)
}

pub fn png(seed: u64) -> Vec<u8> {
    picture(image::ImageFormat::Png, seed, 320, 240)
}

pub fn docx(seed: u64) -> Vec<u8> {
    let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
    z.start_file("word/document.xml", zip::write::SimpleFileOptions::default()).unwrap();
    z.write_all(&noise(seed, 30_000)).unwrap();
    z.finish().unwrap().into_inner()
}

/// Valid silent frames, 128 kbps at 44.1 kHz.
pub fn mp3(frames: usize) -> Vec<u8> {
    let mut frame = vec![0u8; 417];
    frame[..4].copy_from_slice(b"\xff\xfb\x90\x00");
    let mut out = b"ID3\x04\0\0\0\0\0\x0a".to_vec();
    out.extend([0; 10]);
    (0..frames).for_each(|_| out.extend(&frame));
    out
}

pub fn wav(size: usize) -> Vec<u8> {
    let mut out = b"RIFF".to_vec();
    out.extend((36 + size as u32).to_le_bytes());
    out.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0\x44\xac\0\0\x88\x58\x01\0\x02\0\x10\0data");
    out.extend((size as u32).to_le_bytes());
    out.extend(noise(6, size));
    out
}

pub fn ogg(pages: u32) -> Vec<u8> {
    let mut out = Vec::new();
    for n in 0..pages {
        let body = noise(n as u64 + 1, 255 * 16 + 100);
        let mut page = b"OggS\0".to_vec();
        page.push(if n == 0 { 2 } else if n + 1 == pages { 4 } else { 0 });
        page.extend((n as u64 * 960).to_le_bytes());
        page.extend(7u32.to_le_bytes());
        page.extend(n.to_le_bytes());
        page.extend([0; 4]);
        page.push(17);
        page.extend([255; 16]);
        page.push(100);
        page.extend(&body);
        let mut table = [0u32; 256];
        for (i, entry) in table.iter_mut().enumerate() {
            *entry = (0..8).fold((i as u32) << 24, |s, _| if s >> 31 == 1 { s << 1 ^ 0x04C1_1DB7 } else { s << 1 });
        }
        let sum = page.iter().fold(0u32, |s, &b| s << 8 ^ table[((s >> 24) as u8 ^ b) as usize]);
        page[22..26].copy_from_slice(&sum.to_le_bytes());
        out.extend(page);
    }
    out
}

fn atom(tag: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
    let body = parts.concat();
    [&(body.len() as u32 + 8).to_be_bytes()[..], tag, &body].concat()
}

/// An H.264 track made of noise in correctly sized units.
pub fn mp4(frames: u32) -> Vec<u8> {
    let samples: Vec<Vec<u8>> = (0..frames)
        .map(|i| {
            let size = 500 + (i * 797) % 2500;
            [&size.to_be_bytes()[..], &noise(i as u64 + 9, size as usize)].concat()
        })
        .collect();
    let be = |values: &[u32]| values.iter().flat_map(|v| v.to_be_bytes()).collect::<Vec<u8>>();
    let sizes: Vec<u32> = samples.iter().map(|s| s.len() as u32).collect();
    let moov = |offset: u32| {
        let codec = atom(b"avc1", &[&[0; 78], &atom(b"avcC", &[b"\x01\x64\0\x1f\xff"])]);
        let table = [
            atom(b"stsd", &[&[0; 8], &codec]),
            atom(b"stsz", &[&be(&[0, 0, frames]), &be(&sizes)]),
            atom(b"stsc", &[&be(&[0, 1, 1, frames, 1])]),
            atom(b"stco", &[&be(&[0, 1, offset])]),
        ]
        .concat();
        atom(b"moov", &[&atom(b"trak", &[&atom(b"mdia", &[&atom(b"minf", &[&atom(b"stbl", &[&table])])])])])
    };
    let head = atom(b"ftyp", &[b"isom\0\0\0\0isom"]);
    let offset = (head.len() + moov(0).len() + 8) as u32;
    [head, moov(offset), atom(b"mdat", &[&samples.concat()])].concat()
}

/// A disk in memory with unreadable sectors that can also be unplugged.
pub struct Fake {
    pub data: Vec<u8>,
    pub bad: HashSet<u64>,
    pub gone_at: u64,
}

impl Fake {
    pub fn source(data: Vec<u8>, bad: &[u64], gone_at: u64) -> Source {
        Source::with_backend("sahte", Box::new(Fake { data, bad: bad.iter().copied().collect(), gone_at }))
    }
    pub fn healthy(data: Vec<u8>) -> Source {
        Self::source(data, &[], u64::MAX)
    }
}

impl Backend for Fake {
    fn size(&self) -> u64 {
        self.data.len() as u64
    }
    fn read(&mut self, offset: u64, buffer: &mut [u8]) -> Result<()> {
        let end = offset + buffer.len() as u64;
        if end > self.gone_at {
            return Err(Error::Gone);
        }
        if (offset / 512..end.div_ceil(512)).any(|s| self.bad.contains(&s)) {
            return Err(Error::Unreadable(offset));
        }
        buffer.copy_from_slice(&self.data[offset as usize..end as usize]);
        Ok(())
    }
}

pub fn scan(source: &Source) -> ScanResult {
    fs::scan(source, &Watch { progress: &|_| {}, stopped: &|| false }).unwrap()
}

pub fn named<'a>(result: &'a ScanResult, name: &str) -> &'a DeletedFile {
    result.files.iter().find(|f| f.name == name).unwrap_or_else(|| {
        panic!("{name} yok, bulunanlar: {:?} {:?}", result.files.iter().map(DeletedFile::path).collect::<Vec<_>>(), result.notes)
    })
}

// ---------------------------------------------------------------- FAT

pub fn wanted() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("Tatil Fotoğrafları/Deniz kenarı.jpg", jpg(1)),
        ("Tatil Fotoğrafları/OKUL.PNG", png(2)),
        ("Belgeler/ödev son hali.docx", docx(3)),
        ("NOTLAR.TXT", b"ders notlari\r\n".repeat(900)),
    ]
}

/// A FAT disk where every wanted file was deleted by a real FAT driver.
pub fn fat_disk(kind: fatfs::FatType, megabytes: usize) -> Vec<u8> {
    let mut disk = Cursor::new(vec![0u8; megabytes << 20]);
    fatfs::format_volume(&mut disk, fatfs::FormatVolumeOptions::new().fat_type(kind)).unwrap();
    {
        let fs = fatfs::FileSystem::new(&mut disk, fatfs::FsOptions::new()).unwrap();
        let root = fs.root_dir();
        root.create_dir("Tatil Fotoğrafları").unwrap();
        root.create_dir("Belgeler").unwrap();
        root.create_file("KALAN.TXT").unwrap().write_all(&noise(77, 9000)).unwrap();
        for (path, data) in wanted() {
            root.create_file(path).unwrap().write_all(&data).unwrap();
        }
        for (path, _) in wanted() {
            root.remove(path).unwrap();
        }
    }
    disk.into_inner()
}

// ---------------------------------------------------------------- NTFS

pub const CLUSTER: usize = 4096;

/// Encode a cluster list. None is a hole.
pub fn runs(list: &[(Option<i64>, u32)]) -> Vec<u8> {
    let (mut out, mut last) = (Vec::new(), 0i64);
    for &(start, count) in list {
        match start {
            Some(s) => {
                out.push(0x44);
                out.extend(count.to_le_bytes());
                out.extend(((s - last) as i32).to_le_bytes());
                last = s;
            }
            None => {
                out.push(0x04);
                out.extend(count.to_le_bytes());
            }
        }
    }
    out.push(0);
    out
}

pub fn resident(kind: u32, value: &[u8]) -> Vec<u8> {
    let length = (24 + value.len()).next_multiple_of(8);
    let mut out = vec![0; length];
    out[..4].copy_from_slice(&kind.to_le_bytes());
    out[4..8].copy_from_slice(&(length as u32).to_le_bytes());
    out[16..20].copy_from_slice(&(value.len() as u32).to_le_bytes());
    out[20] = 24;
    out[24..24 + value.len()].copy_from_slice(value);
    out
}

pub fn outside(list: &[(Option<i64>, u32)], size: usize, first: u64, compressed: bool) -> Vec<u8> {
    let list = runs(list);
    let length = (64 + list.len()).next_multiple_of(8);
    let mut out = vec![0; length];
    out[0] = 0x80;
    out[4..8].copy_from_slice(&(length as u32).to_le_bytes());
    out[8] = 1;
    out[12] = compressed as u8;
    out[16..24].copy_from_slice(&first.to_le_bytes());
    out[32] = 64;
    out[34] = if compressed { 4 } else { 0 };
    for at in [40, 48, 56] {
        out[at..at + 8].copy_from_slice(&(size as u64).to_le_bytes());
    }
    out[64..64 + list.len()].copy_from_slice(&list);
    out
}

pub fn file_name(parent: u64, parent_seq: u16, name: &str) -> Vec<u8> {
    let units: Vec<u16> = name.encode_utf16().collect();
    let mut value = vec![0; 66];
    value[..8].copy_from_slice(&(parent | (parent_seq as u64) << 48).to_le_bytes());
    value[64] = units.len() as u8;
    value[65] = 1;
    value.extend(units.iter().flat_map(|u| u.to_le_bytes()));
    resident(0x30, &value)
}

pub fn record(flags: u16, seq: u16, base: u64, attributes: &[Vec<u8>]) -> Vec<u8> {
    let mut out = vec![0u8; 1024];
    out[..4].copy_from_slice(b"FILE");
    out[4] = 48;
    out[6] = 3;
    out[16..18].copy_from_slice(&seq.to_le_bytes());
    out[20] = 56;
    out[22..24].copy_from_slice(&flags.to_le_bytes());
    out[32..40].copy_from_slice(&base.to_le_bytes());
    let body = attributes.concat();
    out[56..56 + body.len()].copy_from_slice(&body);
    out[56 + body.len()..60 + body.len()].copy_from_slice(&[0xFF; 4]);
    // Protect the sector ends the way NTFS does.
    out[48..50].copy_from_slice(&[0x37, 0x13]);
    for i in 1..3 {
        let end = i * 512;
        out.copy_within(end - 2..end, 48 + i * 2);
        out[end - 2..end].copy_from_slice(&[0x37, 0x13]);
    }
    out
}

pub struct Ntfs {
    pub disk: Vec<u8>,
    bitmap: Vec<u8>,
}

impl Ntfs {
    pub const CLUSTERS: usize = 4096;
    const TABLE: usize = 4;

    pub fn new() -> Self {
        let mut disk = vec![0u8; Self::CLUSTERS * CLUSTER];
        disk[..11].copy_from_slice(b"\xeb\x52\x90NTFS    ");
        disk[11..13].copy_from_slice(&512u16.to_le_bytes());
        disk[13] = 8;
        disk[40..48].copy_from_slice(&((Self::CLUSTERS * 8) as u64).to_le_bytes());
        disk[48..56].copy_from_slice(&(Self::TABLE as u64).to_le_bytes());
        disk[56..64].copy_from_slice(&2u64.to_le_bytes());
        disk[64] = 0xF6;
        disk[510..512].copy_from_slice(&[0x55, 0xAA]);
        let mut ntfs = Self { disk, bitmap: vec![0; Self::CLUSTERS / 8] };
        ntfs.occupy(0, 20);
        // The table has 64 records in two separate places.
        ntfs.occupy(100, 8);
        let table = outside(&[(Some(4), 8), (Some(100), 8)], 64 * 1024, 0, false);
        ntfs.put(0, record(1, 1, 0, &[table]));
        ntfs.put(5, record(3, 5, 0, &[file_name(5, 5, ".")]));
        ntfs
    }

    pub fn occupy(&mut self, cluster: usize, count: usize) {
        (cluster..cluster + count).for_each(|c| self.bitmap[c / 8] |= 1 << (c % 8));
    }

    pub fn put(&mut self, number: usize, record: Vec<u8>) {
        let at = if number < 32 { Self::TABLE * CLUSTER + number * 1024 } else { 100 * CLUSTER + (number - 32) * 1024 };
        self.disk[at..at + 1024].copy_from_slice(&record);
    }

    pub fn write(&mut self, cluster: usize, data: &[u8]) {
        self.disk[cluster * CLUSTER..][..data.len()].copy_from_slice(data);
    }

    pub fn finish(mut self) -> Vec<u8> {
        let bitmap = resident(0x80, &self.bitmap);
        self.put(6, record(1, 6, 0, &[file_name(5, 5, "$Bitmap"), bitmap]));
        self.disk
    }
}

// ---------------------------------------------------------------- exFAT

pub fn exfat_disk(deleted: &[(&str, Vec<u8>, bool)]) -> Vec<u8> {
    const SECTOR: usize = 512;
    let (table, heap, count) = (32 * SECTOR, 256 * SECTOR, 1000usize);
    let mut disk = vec![0u8; heap + count * CLUSTER];
    disk[3..11].copy_from_slice(b"EXFAT   ");
    disk[80..84].copy_from_slice(&32u32.to_le_bytes());
    disk[88..92].copy_from_slice(&256u32.to_le_bytes());
    disk[92..96].copy_from_slice(&(count as u32).to_le_bytes());
    disk[96..100].copy_from_slice(&3u32.to_le_bytes());
    disk[108] = 9;
    disk[109] = 3;
    disk[510..512].copy_from_slice(&[0x55, 0xAA]);
    let link = |disk: &mut Vec<u8>, c: usize, next: u32| disk[table + c * 4..table + c * 4 + 4].copy_from_slice(&next.to_le_bytes());
    link(&mut disk, 2, u32::MAX);
    link(&mut disk, 3, u32::MAX);
    let place = |c: usize| heap + (c - 2) * CLUSTER;
    disk[place(2)] = 0b11; // bitmap and root are in use
    let mut entries = Vec::new();
    let mut bitmap = [0u8; 32];
    bitmap[0] = 0x81;
    bitmap[20..24].copy_from_slice(&2u32.to_le_bytes());
    bitmap[24..32].copy_from_slice(&(count.div_ceil(8) as u64).to_le_bytes());
    entries.extend(bitmap);
    let mut next = 10;
    for (name, data, contiguous) in deleted {
        let units: Vec<u16> = name.encode_utf16().collect();
        let needed = data.len().div_ceil(CLUSTER);
        // The non-contiguous file uses every second cluster.
        let clusters: Vec<usize> = (0..needed).map(|i| next + if *contiguous { i } else { i * 2 }).collect();
        for (i, &c) in clusters.iter().enumerate() {
            let part = &data[i * CLUSTER..data.len().min((i + 1) * CLUSTER)];
            disk[place(c)..place(c) + part.len()].copy_from_slice(part);
            if !contiguous {
                link(&mut disk, c, clusters.get(i + 1).map_or(u32::MAX, |&n| n as u32));
            }
        }
        next = clusters.last().unwrap() + 3;
        let mut head = [0u8; 32];
        head[0] = 0x05;
        head[1] = 1 + units.len().div_ceil(15) as u8;
        head[4] = 0x20;
        let mut stream = [0u8; 32];
        stream[0] = 0x40;
        stream[1] = 1 | (*contiguous as u8) << 1;
        stream[3] = units.len() as u8;
        stream[8..16].copy_from_slice(&(data.len() as u64).to_le_bytes());
        stream[20..24].copy_from_slice(&(clusters[0] as u32).to_le_bytes());
        stream[24..32].copy_from_slice(&(data.len() as u64).to_le_bytes());
        entries.extend(head);
        entries.extend(stream);
        for part in units.chunks(15) {
            let mut entry = [0u8; 32];
            entry[0] = 0x41;
            part.iter().enumerate().for_each(|(i, u)| entry[2 + i * 2..4 + i * 2].copy_from_slice(&u.to_le_bytes()));
            entries.extend(entry);
        }
    }
    let root = place(3);
    disk[root..root + entries.len()].copy_from_slice(&entries);
    disk
}
