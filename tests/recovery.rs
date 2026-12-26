mod common;

use common::*;
use ege_recovery::error::Error;
use ege_recovery::fs::{Chance, Content, Watch};
use ege_recovery::recover::{Outcome, recover, safe_name};
use ege_recovery::source::Source;
use ege_recovery::{disks, fs, imaging};
use std::path::Path;

fn save(source: &Source, files: &[fs::DeletedFile], to: &Path) -> Vec<(ege_recovery::recover::Recovered, Vec<u8>)> {
    let done = recover(source, files, to, &|_, _| {}, &|| false).unwrap();
    done.into_iter().map(|r| (r.clone(), std::fs::read(r.output.unwrap()).unwrap())).collect()
}

fn fat_round_trip(kind: fatfs::FatType, size: usize) {
    let folder = tempfile::tempdir().unwrap();
    let image = folder.path().join("disk.img");
    let disk = fat_disk(kind, size);
    std::fs::write(&image, &disk).unwrap();
    let source = Source::open(&image.to_string_lossy()).unwrap();
    let found = scan(&source);
    assert_eq!(found.files.len(), wanted().len());
    let saved = save(&source, &found.files, &folder.path().join("çıktı"));
    for (path, data) in wanted() {
        let (r, content) = saved.iter().find(|(r, _)| r.original == path)
            .unwrap_or_else(|| panic!("{path} yok: {:?}", saved.iter().map(|s| &s.0.original).collect::<Vec<_>>()));
        assert!(*content == data, "{path} farklı");
        // Windows clears half of the position on FAT32. Media is found again by its content,
        // plain text cannot be, so nothing may be promised for it.
        let text = if kind == fatfs::FatType::Fat32 { Outcome::Partial } else { Outcome::Unchecked };
        assert_eq!(r.outcome, if path.ends_with("TXT") { text } else { Outcome::Intact }, "{path} {}", r.reason);
    }
    assert!(std::fs::read(&image).unwrap() == disk, "kaynak değişti");
    let report = std::fs::read_to_string(folder.path().join("çıktı/kurtarma-raporu.csv")).unwrap();
    assert_eq!(report.lines().count(), 5);
}

#[test]
fn fat12_files_come_back_byte_for_byte() {
    fat_round_trip(fatfs::FatType::Fat12, 4);
}
#[test]
fn fat16_files_come_back_byte_for_byte() {
    fat_round_trip(fatfs::FatType::Fat16, 32);
}
#[test]
fn fat32_files_come_back_byte_for_byte() {
    fat_round_trip(fatfs::FatType::Fat32, 64);
}

#[test]
fn partition_tables_are_followed() {
    let fat = fat_disk(fatfs::FatType::Fat16, 32);
    let start = 2048 * 512;
    let mut mbr = vec![0u8; start];
    mbr[446 + 4] = 0x0E;
    mbr[446 + 8..446 + 12].copy_from_slice(&2048u32.to_le_bytes());
    mbr[510..512].copy_from_slice(&[0x55, 0xAA]);
    let mut gpt = vec![0u8; start];
    gpt[446 + 4] = 0xEE;
    gpt[510..512].copy_from_slice(&[0x55, 0xAA]);
    gpt[512..520].copy_from_slice(b"EFI PART");
    gpt[512 + 72] = 2;
    gpt[512 + 80] = 128;
    gpt[512 + 84] = 128;
    gpt[1024..1040].copy_from_slice(&[7; 16]);
    gpt[1024 + 32..1024 + 40].copy_from_slice(&2048u64.to_le_bytes());
    for mut disk in [mbr, gpt] {
        disk.extend(&fat);
        let source = Fake::healthy(disk);
        let found = scan(&source);
        assert_eq!(found.files.len(), wanted().len());
        assert!(named(&found, "Deniz kenarı.jpg").read(&source, 0, 1 << 20) == jpg(1));
    }
}

#[test]
fn lost_content_is_reported_honestly() {
    let mut disk = fat_disk(fatfs::FatType::Fat16, 32);
    let find = |disk: &[u8], data: &[u8]| disk.windows(64).step_by(512).position(|w| w == &data[..64]).unwrap() * 512;
    let (photo, school) = (jpg(1), png(2));
    let at = find(&disk, &photo);
    disk[at..at + photo.len()].fill(0);
    let at = find(&disk, &school);
    disk[at..at + school.len()].fill(0x41);
    let found = scan(&Fake::healthy(disk));
    assert_eq!(named(&found, "Deniz kenarı.jpg").chance, Chance::Erased);
    assert_eq!(found.files.iter().find(|f| f.name.ends_with("KUL.PNG")).unwrap().chance, Chance::Overwritten);
}

#[test]
fn foreign_data_in_the_middle_is_not_called_intact() {
    let mut disk = fat_disk(fatfs::FatType::Fat16, 32);
    let school = png(2);
    let at = disk.windows(64).step_by(512).position(|w| w == &school[..64]).unwrap() * 512 + 20480;
    disk[at..at + 512].fill(b'X');
    let folder = tempfile::tempdir().unwrap();
    let source = Fake::healthy(disk);
    let files: Vec<_> = scan(&source).files.into_iter().filter(|f| f.name.ends_with("KUL.PNG")).collect();
    let (r, _) = save(&source, &files, folder.path()).remove(0);
    assert_eq!(r.outcome, Outcome::Partial);
}

/// Text that NTFS compression shrinks: 16 clusters stored in one.
fn squeezed() -> (Vec<u8>, Vec<u8>) {
    let plain = vec![b'a'; 16 * CLUSTER];
    let packed = [0x03u8, 0xB0, 0x02, b'a', 0xFC, 0x0F].repeat(16);
    (plain, packed)
}

fn ntfs_disk() -> Vec<u8> {
    let mut n = Ntfs::new();
    let (photo, film) = (jpg(4), mp4(120));
    // A deleted folder inside a living one. Deleting raises the sequence number.
    n.put(24, record(3, 1, 0, &[file_name(5, 5, "Resimlerim")]));
    n.put(25, record(2, 8, 0, &[file_name(24, 1, "Tatil Klasörü")]));
    n.write(300, &photo);
    n.put(26, record(0, 2, 0, &[file_name(25, 7, "Şelale.jpg"), outside(&[(Some(300), photo.len().div_ceil(CLUSTER) as u32)], photo.len(), 0, false)]));
    // In three pieces, the last of them described by another record.
    let (a, b) = (10 * CLUSTER, 15 * CLUSTER);
    n.write(700, &film[..a]);
    n.write(500, &film[a..b]);
    n.write(900, &film[b..]);
    let rest = film.len() - b;
    n.put(27, record(0, 3, 0, &[file_name(24, 1, "parçalı video.mp4"), outside(&[(Some(700), 10), (Some(500), 5)], film.len(), 0, false)]));
    n.put(40, record(0, 1, 27 | 2 << 48, &[outside(&[(Some(900), rest.div_ceil(CLUSTER) as u32)], 0, 15, false)]));
    n.put(28, record(0, 2, 0, &[file_name(5, 5, "küçük not.txt"), resident(0x80, "Bu not tablonun içinde.".as_bytes())]));
    let data = noise(8, 3 * CLUSTER);
    n.write(1200, &data);
    n.occupy(1201, 1);
    n.put(29, record(0, 2, 0, &[file_name(99, 1, "yarısı gitmiş.bin"), outside(&[(Some(1200), 3)], data.len(), 0, false)]));
    let (plain, packed) = squeezed();
    n.write(1300, &packed);
    n.put(30, record(0, 2, 0, &[file_name(5, 5, "sıkışık.txt"), outside(&[(Some(1300), 1), (None, 15)], plain.len(), 0, true)]));
    n.occupy(1400, 2);
    n.put(31, record(1, 2, 0, &[file_name(5, 5, "duruyor.bin"), outside(&[(Some(1400), 2)], 5000, 0, false)]));
    n.finish()
}

#[test]
fn ntfs_names_folders_and_pieces_come_back() {
    let folder = tempfile::tempdir().unwrap();
    let source = Fake::healthy(ntfs_disk());
    let found = scan(&source);
    assert_eq!(found.files.len(), 5, "{:?}", found.notes);
    assert_eq!(named(&found, "Şelale.jpg").folder, "Resimlerim/Tatil Klasörü");
    assert_eq!(named(&found, "yarısı gitmiş.bin").folder, "Klasörü bilinmiyor");
    assert_eq!(named(&found, "yarısı gitmiş.bin").chance, Chance::Partial);
    assert!(matches!(named(&found, "küçük not.txt").content, Content::Resident(_)));
    let saved = save(&source, &found.files, folder.path());
    let content = |name: &str| saved.iter().find(|(r, _)| r.original.ends_with(name)).unwrap();
    assert!(content("Şelale.jpg").1 == jpg(4));
    assert_eq!(content("Şelale.jpg").0.outcome, Outcome::Intact);
    assert!(content("parçalı video.mp4").1 == mp4(120));
    assert_eq!(content("parçalı video.mp4").0.outcome, Outcome::Unchecked);
    assert_eq!(content("küçük not.txt").1, "Bu not tablonun içinde.".as_bytes());
    assert!(content("sıkışık.txt").1 == squeezed().0);
    assert_eq!(content("yarısı gitmiş.bin").0.outcome, Outcome::Partial);
}

#[test]
fn damaged_ntfs_never_crashes() {
    let good = ntfs_disk();
    for seed in 0..300u64 {
        let mut disk = good.clone();
        for spot in noise(seed + 1, 24).as_chunks::<3>().0 {
            // Hit the boot sector or the file table.
            let at = if spot[0] < 40 { spot[1] as usize * 2 } else { 4 * CLUSTER + (spot[0] as usize * 256 + spot[1] as usize) % (8 * CLUSTER) };
            disk[at] = spot[2];
        }
        let source = Fake::healthy(disk);
        if let Ok(result) = fs::scan(&source, &Watch { progress: &|_| {}, stopped: &|| false }) {
            result.files.iter().for_each(|f| drop(f.read(&source, 0, 1 << 20)));
        }
    }
}

#[test]
fn exfat_files_come_back() {
    let files = [("Düğün videosu 2019.mp4", mp4(90), true), ("dağınık fotoğraf.jpg", jpg(12), false)];
    let source = Fake::healthy(exfat_disk(&files));
    let found = scan(&source);
    assert_eq!(found.files.len(), 2, "{:?}", found.notes);
    for (name, data, _) in &files {
        let file = named(&found, name);
        assert!(file.read(&source, 0, 1 << 24) == *data, "{name}");
        assert_eq!(file.chance, Chance::Likely);
    }
}

#[test]
fn unknown_disk_gives_a_note() {
    let found = scan(&Fake::healthy(vec![0; 1 << 20]));
    assert!(found.files.is_empty() && !found.notes.is_empty());
}

#[test]
fn stopped_scan_makes_no_promise() {
    let source = Fake::healthy(fat_disk(fatfs::FatType::Fat16, 32));
    let calls = std::cell::Cell::new(0);
    // Let the folders be read, then stop before the contents are checked.
    let stopped = || {
        calls.set(calls.get() + 1);
        calls.get() > 4
    };
    let result = fs::scan(&source, &Watch { progress: &|_| {}, stopped: &stopped }).unwrap();
    assert!(result.stopped);
    assert!(result.files.iter().all(|f| f.chance == Chance::Unrated));
}

#[test]
fn unplugging_is_an_error_and_leaves_no_fake_file() {
    let disk = fat_disk(fatfs::FatType::Fat16, 32);
    let photo = jpg(1);
    let at = disk.windows(64).step_by(512).position(|w| w == &photo[..64]).unwrap() as u64 * 512;
    let files: Vec<_> = scan(&Fake::healthy(disk.clone())).files.into_iter().filter(|f| f.name.ends_with("jpg")).collect();
    let broken = Fake::source(disk.clone(), &[], at + 4096);
    let folder = tempfile::tempdir().unwrap();
    assert!(matches!(recover(&broken, &files, folder.path(), &|_, _| {}, &|| false), Err(Error::Gone)));
    let left = std::fs::read_dir(folder.path().join("Tatil Fotoğrafları")).unwrap().count();
    assert_eq!(left, 0);
    let broken = Fake::source(disk, &[], at);
    assert!(matches!(fs::scan(&broken, &Watch { progress: &|_| {}, stopped: &|| false }), Err(Error::Gone)));
}

#[test]
fn copy_skips_only_bad_sectors() {
    let folder = tempfile::tempdir().unwrap();
    let data = noise(5, 3 << 20);
    let image = folder.path().join("kopya.img");
    let state = imaging::create(&Fake::source(data.clone(), &[3, 4, 3000], u64::MAX), &image, &|_, _| {}, &|| false).unwrap();
    assert!(state.done);
    assert_eq!(state.bad, [(1536, 1024), (1_536_000, 512)]);
    let mut expected = data;
    expected[1536..2560].fill(0);
    expected[1_536_000..1_536_512].fill(0);
    assert!(std::fs::read(image).unwrap() == expected);
}

#[test]
fn copy_continues_after_unplugging() {
    let folder = tempfile::tempdir().unwrap();
    let data = noise(6, 5 << 20);
    let image = folder.path().join("kopya.img");
    let copy = |s: &Source| imaging::create(s, &image, &|_, _| {}, &|| false);
    assert!(matches!(copy(&Fake::source(data.clone(), &[], 2 << 20)), Err(Error::Gone)));
    let state = copy(&Fake::healthy(data.clone())).unwrap();
    assert!(state.done && state.bad.is_empty());
    assert!(std::fs::read(&image).unwrap() == data);
    assert!(copy(&Fake::healthy(data[..4 << 20].to_vec())).is_err(), "başka diske devam edilmemeli");
}

#[test]
fn unreadable_sectors_become_zeros_and_are_counted() {
    let data = noise(1, 4096);
    let source = Fake::source(data.clone(), &[2], u64::MAX);
    let read = source.read(0, 4096);
    assert!(read[..1024] == data[..1024] && read[1024..1536] == [0; 512] && read[1536..] == data[1536..]);
    assert_eq!(source.bad_reads(), 1);
    assert_eq!(Fake::healthy(data.clone()).read(700, 50), data[700..750]);
}

#[test]
fn names_cannot_escape_or_break_windows() {
    for raw in ["..", "../../x", "CON", "a:b", "", "nul.txt", "son. ", "com1.jpg", "a\0b"] {
        let name = safe_name(raw);
        assert!(!name.is_empty() && !name.contains(['/', '\\', ':', '\0']) && !name.ends_with(['.', ' ']), "{raw} -> {name}");
        assert!(!["con", "nul.txt", "com1.jpg"].contains(&name.to_lowercase().as_str()));
    }
}

#[test]
fn the_scanned_disk_is_refused_as_destination() {
    let system = std::env::var("SystemDrive").unwrap();
    let here = format!(r"{system}\Users\olmayan klasör\çıktı");
    let refused = disks::check_destination(&format!(r"\\.\{system}"), Path::new(&here));
    assert!(matches!(refused, Err(Error::UnsafeDestination(_))));
    assert!(matches!(disks::check_destination(r"\\.\PhysicalDrive99", Path::new(r"Q:\yok")), Err(Error::UnsafeDestination(_))));
}

/// Windows clears the upper half of the start cluster on FAT32.
#[test]
fn photos_are_found_again_after_windows_deletes_on_fat32() {
    let mut disk = std::io::Cursor::new(vec![0u8; 80 << 20]);
    fatfs::format_volume(&mut disk, fatfs::FormatVolumeOptions::new().fat_type(fatfs::FatType::Fat32).bytes_per_cluster(512)).unwrap();
    {
        use std::io::Write;
        let fs = fatfs::FileSystem::new(&mut disk, fatfs::FsOptions::new()).unwrap();
        let root = fs.root_dir();
        root.create_file("dolgu.bin").unwrap().write_all(&noise(3, 40 << 20)).unwrap();
        root.create_file("Uzaktaki fotoğraf.jpg").unwrap().write_all(&jpg(21)).unwrap();
        root.create_file("Kayıp fotoğraf.jpg").unwrap().write_all(&jpg(22)).unwrap();
        root.remove("Uzaktaki fotoğraf.jpg").unwrap();
        root.remove("Kayıp fotoğraf.jpg").unwrap();
    }
    let mut disk = disk.into_inner();
    let entries: Vec<usize> = (0..disk.len()).step_by(32).filter(|&i| disk[i] == 0xE5 && &disk[i + 8..i + 11] == b"JPG").collect();
    assert_eq!(entries.len(), 2);
    for at in entries {
        assert!(disk[at + 20] > 0, "deneme yüksek küme numarası gerektirir");
        disk[at + 20..at + 22].fill(0);
    }
    let lost = jpg(22);
    let at = disk.windows(lost.len().min(4096)).step_by(512).position(|w| w == &lost[..4096]).unwrap() * 512;
    disk[at..at + lost.len()].fill(0);
    let source = Fake::healthy(disk);
    let found = scan(&source);
    assert_eq!(named(&found, "Uzaktaki fotoğraf.jpg").chance, Chance::Likely);
    assert!(named(&found, "Uzaktaki fotoğraf.jpg").read(&source, 0, 1 << 20) == jpg(21));
    assert!(matches!(named(&found, "Kayıp fotoğraf.jpg").chance, Chance::Overwritten | Chance::Erased));
}

fn number(disk: &[u8], at: usize, width: usize) -> usize {
    disk[at..at + width].iter().rev().fold(0, |n, &b| n << 8 | b as usize)
}

/// Delete a folder the way Windows does: only its own entry is marked, the files inside keep
/// looking alive, and all their space is released.
#[test]
fn files_inside_a_deleted_fat_folder_come_back() {
    for (kind, size) in [(fatfs::FatType::Fat16, 32), (fatfs::FatType::Fat32, 80)] {
        let mut disk = std::io::Cursor::new(vec![0u8; size << 20]);
        let mut options = fatfs::FormatVolumeOptions::new().fat_type(kind);
        if kind == fatfs::FatType::Fat32 {
            options = options.bytes_per_cluster(512);
        }
        fatfs::format_volume(&mut disk, options).unwrap();
        {
            use std::io::Write;
            let fs = fatfs::FileSystem::new(&mut disk, fatfs::FsOptions::new()).unwrap();
            let root = fs.root_dir();
            if kind == fatfs::FatType::Fat32 {
                root.create_file("dolgu.bin").unwrap().write_all(&noise(3, 40 << 20)).unwrap();
            }
            root.create_dir("Tatil Klasörü").unwrap();
            root.create_dir("Tatil Klasörü/Alt").unwrap();
            root.create_file("Tatil Klasörü/Deniz.jpg").unwrap().write_all(&jpg(31)).unwrap();
            root.create_file("Tatil Klasörü/Alt/Şelale.png").unwrap().write_all(&png(32)).unwrap();
        }
        let mut disk = disk.into_inner();
        let wide = kind == fatfs::FatType::Fat32;
        let (width, table) = (if wide { 4 } else { 2 }, number(&disk, 14, 2) * 512);
        let table_size = number(&disk, if wide { 36 } else { 22 }, if wide { 4 } else { 2 }) * 512;
        let find = |name: &[u8]| disk.windows(name.len()).step_by(32).position(|w| w == name).unwrap() * 32;
        let folder = (0..disk.len()).step_by(32).find(|&i| disk[i + 11] == 0x10 && disk[i..].starts_with(b"TATILK")).unwrap();
        let entries = [folder, find(b"ALT        "), find(b"DENIZ   JPG"),
            (0..disk.len()).step_by(32).find(|&i| &disk[i + 8..i + 11] == b"PNG" && disk[i + 11] != 0x0F).unwrap()];
        for at in entries {
            let mut cluster = number(&disk, at + 26, 2) | if wide { number(&disk, at + 20, 2) << 16 } else { 0 };
            assert!(!wide || cluster > 65535);
            while cluster >= 2 && cluster < if wide { 0x0FFF_FFF8 } else { 0xFFF8 } {
                let slot = table + cluster * width;
                let next = number(&disk, slot, width) & 0x0FFF_FFFF;
                for copy in 0..number(&disk, 16, 1) {
                    disk[slot + copy * table_size..][..width].fill(0);
                }
                cluster = next;
            }
        }
        disk[folder] = 0xE5;
        disk[folder + 20..folder + 22].fill(0);
        let mut part = folder - 32;
        while disk[part + 11] == 0x0F {
            disk[part] = 0xE5;
            part -= 32;
        }
        let source = Fake::healthy(disk);
        let found = scan(&source);
        let photo = named(&found, "Deniz.jpg");
        assert_eq!((photo.folder.as_str(), photo.chance), ("Tatil Klasörü", Chance::Likely));
        assert!(photo.read(&source, 0, 1 << 20) == jpg(31));
        let inner = named(&found, "Şelale.png");
        assert_eq!(inner.folder, "Tatil Klasörü/Alt");
        assert!(inner.read(&source, 0, 1 << 20) == png(32));
    }
}

#[test]
fn files_inside_a_deleted_exfat_folder_come_back() {
    let mut disk = exfat_disk(&[("Deniz.jpg", jpg(33), true), ("Şelale.png", png(34), false)]);
    let place = |cluster: usize| 256 * 512 + (cluster - 2) * CLUSTER;
    // Move the entries into a folder of their own and make them look alive.
    let mut inside = disk[place(3) + 32..place(3) + CLUSTER].to_vec();
    inside.chunks_mut(32).filter(|e| e[0] != 0).for_each(|e| e[0] |= 0x80);
    disk[place(900)..place(900) + inside.len()].copy_from_slice(&inside);
    let mut entries = vec![0u8; CLUSTER - 32];
    entries[0] = 0x05;
    entries[1] = 2;
    entries[4] = 0x10;
    entries[32] = 0x40;
    entries[33] = 3;
    entries[35] = 5;
    entries[32 + 20..32 + 24].copy_from_slice(&900u32.to_le_bytes());
    entries[32 + 24..32 + 32].copy_from_slice(&(CLUSTER as u64).to_le_bytes());
    entries[64] = 0x41;
    "Tatil".encode_utf16().enumerate().for_each(|(i, u)| entries[66 + i * 2..68 + i * 2].copy_from_slice(&u.to_le_bytes()));
    disk[place(3) + 32..place(3) + CLUSTER].copy_from_slice(&entries);
    let source = Fake::healthy(disk);
    let found = scan(&source);
    assert_eq!(named(&found, "Deniz.jpg").folder, "Tatil");
    assert!(named(&found, "Deniz.jpg").read(&source, 0, 1 << 20) == jpg(33));
    assert!(named(&found, "Şelale.png").read(&source, 0, 1 << 20) == png(34));
}
