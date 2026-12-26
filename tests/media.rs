mod common;

use common::*;
use ege_recovery::media::{Group, group_of, header_matches, sniff};
use ege_recovery::recover::{Outcome, assess, assess_files};
use ege_recovery::validate::validate_file;
use ege_recovery::{photorec, salvage};
use image::{GenericImageView, ImageFormat};

fn verdict(name: &str, data: &[u8]) -> Option<bool> {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join(name);
    std::fs::write(&path, data).unwrap();
    validate_file(&path, name).unwrap().good
}

#[test]
fn only_proven_files_are_intact() {
    let webp = picture(ImageFormat::WebP, 1, 320, 240);
    let samples = [
        ("a.jpg", jpg(1), Some(true)), ("a.png", png(1), Some(true)), ("a.webp", webp, Some(true)),
        ("a.gif", picture(ImageFormat::Gif, 1, 200, 150), Some(true)), ("a.bmp", picture(ImageFormat::Bmp, 1, 200, 150), None),
        ("a.mp3", mp3(300), Some(true)), ("a.opus", ogg(20), Some(true)), ("a.docx", docx(1), Some(true)),
        ("a.mp4", mp4(100), None), ("a.wav", wav(200_000), None),
    ];
    for (name, data, expected) in samples {
        assert_eq!(verdict(name, &data), expected, "{name}");
        assert_eq!(verdict(name, &data[..data.len() * 2 / 3]), Some(false), "yarım {name}");
    }
}

#[test]
fn foreign_data_inside_is_noticed() {
    for (name, data) in [("a.jpg", jpg(1)), ("a.png", png(1)), ("a.mp3", mp3(300)), ("a.opus", ogg(30)), ("a.mp4", mp4(100)), ("a.docx", docx(1))] {
        for part in 3..8 {
            let mut broken = data.clone();
            let at = data.len() * part / 10;
            broken[at..at + 4096].copy_from_slice(&noise(part as u64, 4096));
            assert_eq!(verdict(name, &broken), Some(false), "{name} {part}");
        }
    }
}

/// The hard case: a cluster of a photo replaced by part of another photo or by zeros.
#[test]
fn mixed_photos_are_rarely_missed() {
    let (data, other) = (jpg(1), jpg(2));
    let (mut tried, mut missed) = (0, 0);
    for at in (4096..data.len() - 8192).step_by(4096) {
        for piece in [&other[at..at + 4096], &[0; 4096][..]] {
            let mut broken = data.clone();
            broken[at..at + 4096].copy_from_slice(piece);
            tried += 1;
            missed += (verdict("a.jpg", &broken) == Some(true)) as u32;
        }
    }
    println!("{tried} bozuk fotoğraftan {missed} tanesi kaçtı");
    assert!(tried >= 20 && missed * 20 <= tried, "{missed}/{tried}");
}

#[test]
fn half_a_picture_is_still_delivered() {
    let folder = tempfile::tempdir().unwrap();
    for (name, data, whole) in [("foto.jpg", jpg(1), photo(1, 640, 480)), ("foto.png", png(1), photo(1, 320, 240))] {
        let path = folder.path().join(name);
        let half = &data[..data.len() / 2];
        std::fs::write(&path, half).unwrap();
        let (outcome, _, extra) = assess(&path, name, "");
        assert_eq!(outcome, Outcome::Partial);
        assert!(std::fs::read(&path).unwrap() == half, "ham dosya değişti");
        let extra = extra.unwrap_or_else(|| panic!("{name} onarılamadı"));
        assert!(extra.to_string_lossy().contains("onarılmış"));
        let fixed = image::open(extra).unwrap();
        assert_eq!(fixed.dimensions(), whole.dimensions());
        let difference: u32 = (0..whole.width()).map(|x| fixed.get_pixel(x, 20)[2].abs_diff(whole.get_pixel(x, 20)[2]) as u32).sum();
        assert!(difference / whole.width() < 14, "{name}: üst bölüm farklı ({difference})");
    }
}

#[test]
fn cut_wav_gets_correct_lengths() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("ses.wav");
    std::fs::write(&path, &wav(200_000)[..100_000]).unwrap();
    let fixed = std::fs::read(assess(&path, "ses.wav", "").2.unwrap()).unwrap();
    assert_eq!((fixed.len(), &fixed[4..8], &fixed[40..44]), (100_000, &99_992u32.to_le_bytes()[..], &99_956u32.to_le_bytes()[..]));
}

#[test]
fn thumbnail_inside_a_destroyed_photo_is_saved() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("foto.jpg");
    let small = picture(ImageFormat::Jpeg, 3, 160, 120);
    std::fs::write(&path, [b"\xff\xd8\xff\xe1\x20\x00Exif\0\0", &small[..], &noise(1, 50_000)].concat()).unwrap();
    let (outcome, _, extra) = assess(&path, "foto.jpg", "");
    let extra = extra.unwrap();
    assert!(outcome == Outcome::Partial && extra.to_string_lossy().contains("küçük kopya"));
    assert_eq!(image::open(extra).unwrap().width(), 160);
    let raw = [b"II*\0", &[0; 500][..], &picture(ImageFormat::Jpeg, 4, 1000, 700), &[0; 5000]].concat();
    let (shown, note) = salvage::preview(&raw, 900);
    assert!(shown.unwrap().width() == 900 && !note.is_empty());
}

#[test]
fn old_and_new_formats_are_recognised() {
    let ts = [&[0, 0, 0, 0, 0x47][..], &[0; 187]].concat().repeat(5);
    let heads: &[(&str, &[u8])] = &[
        ("a.heic", b"\0\0\0\x18ftypheic"), ("a.3gp", b"\0\0\0\x18ftyp3gp4"), ("a.mov", b"\0\0\0\x14ftypqt  "), ("eski.mov", b"\0\0\x10\0moov"),
        ("a.avi", b"RIFF\0\0\0\0AVI LIST"), ("a.mkv", b"\x1a\x45\xdf\xa3"), ("a.wmv", b"\x30\x26\xb2\x75\x8e\x66\xcf\x11"),
        ("a.flv", b"FLV\x01"), ("a.mpg", b"\0\0\x01\xba"), ("a.rm", b".RMF"), ("a.opus", b"OggS"), ("a.flac", b"fLaC"),
        ("a.amr", b"#!AMR\n"), ("a.aiff", b"FORM\0\0\0\0AIFF"), ("a.mid", b"MThd"), ("a.cr2", b"II*\0\x10\0\0\0CR"),
        ("a.cr3", b"\0\0\0\x18ftypcrx "), ("a.raf", b"FUJIFILMCCD-RAW"), ("a.orf", b"IIRO"), ("a.nef", b"MM\0*"),
        ("a.m4a", b"\0\0\0\x18ftypM4A "), ("a.mts", &ts), ("a.aac", b"\xff\xf1\x50\x80"),
    ];
    for (name, head) in heads {
        let mut head = head.to_vec();
        head.resize(1024, 1);
        assert_ne!(group_of(name), Group::Other, "{name}");
        assert!(sniff(&head).is_some(), "{name}");
        assert_eq!(header_matches(name, &head), Some(true), "{name}");
        assert_ne!(header_matches(name, &b"bambaska veri".repeat(90)), Some(true), "{name}");
    }
    assert_eq!(header_matches("whatsapp.jpg", b"RIFF\0\0\0\0WEBPVP8 "), Some(true));
    assert_eq!(header_matches("foto.jpg", b"PK\x03\x04"), Some(false));
}

#[test]
fn deep_scan_finds_media_without_file_records() {
    if photorec::find().is_none() {
        eprintln!("PhotoRec yok, bu deneme atlandı");
        return;
    }
    let folder = tempfile::tempdir().unwrap();
    let mut disk = noise(2, 1 << 20);
    for data in [jpg(1), png(3), mp3(300), wav(200_000)] {
        let padded = data.len().next_multiple_of(4096) + 65536;
        let start = disk.len();
        disk.extend(data);
        disk.resize(start + padded, 0);
    }
    disk.resize(disk.len() + (1 << 20), 0);
    let image = folder.path().join("bicimsiz.img");
    std::fs::write(&image, &disk).unwrap();
    let out = folder.path().join("out");
    let found = photorec::deep_scan(&image.to_string_lossy(), &out, &|_| {}, &|| false).unwrap();
    let contents: Vec<Vec<u8>> = found.iter().map(|p| std::fs::read(p).unwrap()).collect();
    assert!(contents.contains(&jpg(1)) && contents.contains(&png(3)));
    let has = |ext: &str| found.iter().any(|p| p.extension().is_some_and(|e| e == ext));
    assert!(has("mp3") && has("wav"));
    assert!(std::fs::read(&image).unwrap() == disk);
    let judged = assess_files(&found, &out, &|_, _| {}, &|| false).unwrap();
    assert!(judged.iter().filter(|r| r.original.ends_with("jpg") || r.original.ends_with("png")).all(|r| r.outcome == Outcome::Intact));
}
