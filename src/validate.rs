//! Decides whether a recovered file is whole.
//!
//! `Some(true)` is a promise, so it is given only when the content was really decoded or
//! carries checksums that were verified. Everything that merely looks tidy returns `None`.

use crate::media::{extension, group_of, header_matches, is_raw_photo, mp3_frame, sniff, Group};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub good: Option<bool>,
    pub reason: String,
}

const WHOLE: Verdict = Verdict { good: Some(true), reason: String::new() };
const NOT_DECODED: &str = "Yapısı düzgün, içeriği çözülerek denetlenmedi";
const TAIL_LOST: &str = "Dosyanın sonu eksik";
const DAMAGED: &str = "Bir bölümü bozuk";
/// Larger pictures are not loaded into memory.
pub const PICTURE_LIMIT: u64 = 1 << 30;

fn bad(reason: impl Into<String>) -> Verdict {
    Verdict { good: Some(false), reason: reason.into() }
}
fn unsure(reason: impl Into<String>) -> Verdict {
    Verdict { good: None, reason: reason.into() }
}

fn be32(data: &[u8], at: usize) -> u64 {
    data.get(at..at + 4).map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as u64)
}
fn le32(data: &[u8], at: usize) -> u64 {
    data.get(at..at + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as u64)
}

/// Decoders may panic on damaged input; that must not end the program.
pub fn guarded<T>(work: impl FnOnce() -> T) -> Option<T> {
    catch_unwind(AssertUnwindSafe(work)).ok()
}

pub fn validate_file(path: &Path, name: &str) -> std::io::Result<Verdict> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    let mut head = vec![0; size.min(1024) as usize];
    file.read_exact(&mut head)?;
    if header_matches(name, &head) == Some(false) {
        return Ok(bad("İçerik dosya türüyle uyuşmuyor"));
    }
    let kind = sniff(&head).unwrap_or("");
    if kind == "raw" || kind == "tif" && is_raw_photo(name) {
        return Ok(unsure("Fotoğraf makinesi ham dosyası, içi denetlenmedi"));
    }
    if matches!(kind, "mp4" | "heif") {
        return Ok(mp4(path, &mut file, size, kind));
    }
    if matches!(kind, "zip") {
        return Ok(archive(file));
    }
    if matches!(kind, "wav" | "avi") {
        if le32(&head, 4) + 8 > size + 1 {
            return Ok(bad(TAIL_LOST));
        }
        return Ok(unsure(if kind == "wav" { "Çalınabilir, ham seste bozulma kesin anlaşılamaz" } else { NOT_DECODED }));
    }
    if size > PICTURE_LIMIT {
        return Ok(unsure(NOT_DECODED));
    }
    let mut data = head;
    file.read_to_end(&mut data)?;
    let verdict = guarded(|| match kind {
        "jpg" => jpeg(&data),
        "png" => png(&data),
        "gif" => gif(&data),
        "webp" if le32(&data, 4) + 8 > size + 1 => bad(TAIL_LOST),
        "webp" | "bmp" | "tif" | "ico" => plain_picture(&data, kind),
        "mp3" => mp3(path, &data),
        "ogg" => ogg(&data),
        "flac" | "aac" => sound(path, true),
        "aiff" | "caf" | "mkv" => match sound(path, false) {
            v if v.good == Some(true) => unsure(NOT_DECODED),
            v => v,
        },
        "pdf" => pdf(&data),
        _ if group_of(name) != Group::Other => unsure(NOT_DECODED),
        _ => unsure("Bu dosya türü için denetim yok"),
    });
    Ok(verdict.unwrap_or_else(|| bad(DAMAGED)))
}

/// A long run of zeros inside compressed data usually means lost clusters.
fn hole(data: &[u8]) -> bool {
    data.get(4096..).is_some_and(|d| d.as_chunks::<4096>().0.iter().any(|c| c.iter().all(|&b| b == 0)))
}

fn compressed_picture(data: &[u8]) -> Verdict {
    if hole(data) { unsure("Resim açılıyor ama içinde şüpheli bir boşluk var") } else { WHOLE }
}

fn jpeg(data: &[u8]) -> Verdict {
    use zune_jpeg::errors::DecodeErrors;
    if !data[data.len().saturating_sub(65536)..].windows(2).any(|w| w == b"\xff\xd9") {
        return bad(TAIL_LOST);
    }
    if crate::jpeg::complete(data) == Some(false) {
        return bad(DAMAGED);
    }
    match strict_jpeg(data) {
        Ok(()) if scan_length_fits(data) => compressed_picture(data),
        Err(DecodeErrors::Unsupported(_)) => unsure("Bu JPG çeşidi çözülerek denetlenemiyor"),
        _ => bad(DAMAGED),
    }
}

fn strict_jpeg(data: &[u8]) -> Result<(), zune_jpeg::errors::DecodeErrors> {
    let options = zune_core::options::DecoderOptions::new_safe().set_strict_mode(true).set_max_width(65535).set_max_height(65535);
    zune_jpeg::JpegDecoder::new_with_options(zune_core::bytestream::ZCursor::new(data), options).decode().map(|_| ())
}

/// Picture data may only contain real markers; foreign data nearly always breaks this.
fn scan_length_fits(data: &[u8]) -> bool {
    let mut at = 2;
    let segment = |at: usize| 2 + data.get(at + 2..at + 4).map_or(0, |b| u16::from_be_bytes([b[0], b[1]]) as usize);
    while at + 4 <= data.len() && data[at] == 0xFF && data[at + 1] != 0xDA {
        at += if data[at + 1] == 0xFF { 1 } else { segment(at) };
    }
    if data.get(at..at + 2) != Some(&[0xFF, 0xDA]) {
        return false;
    }
    at += segment(at);
    while let Some(found) = data.get(at..).and_then(|d| d.iter().position(|&b| b == 0xFF)) {
        at += found;
        match data.get(at + 1) {
            Some(0xD9) => return true,
            Some(0xFF) => at += 1,
            Some(0 | 0xD0..=0xD7) => at += 2,
            Some(0xC4 | 0xDA..=0xDD | 0xE0..=0xEF | 0xFE) => at += segment(at),
            _ => return false,
        }
    }
    false
}

fn png(data: &[u8]) -> Verdict {
    let mut at = 8;
    loop {
        if at + 12 > data.len() {
            return bad(TAIL_LOST);
        }
        let length = be32(data, at) as usize;
        let Some(body) = data.get(at + 4..at + 8 + length) else { return bad(if length > data.len() { DAMAGED } else { TAIL_LOST }) };
        if crc32fast::hash(body) as u64 != be32(data, at + 8 + length) || at + 12 + length > data.len() {
            return bad(DAMAGED);
        }
        if body.starts_with(b"IEND") {
            break;
        }
        at += 12 + length;
    }
    if image::load_from_memory(data).is_ok() { WHOLE } else { bad(DAMAGED) }
}

fn gif(data: &[u8]) -> Verdict {
    use image::AnimationDecoder;
    if !data[data.len().saturating_sub(64)..].contains(&0x3B) {
        return bad(TAIL_LOST);
    }
    let frames = image::codecs::gif::GifDecoder::new(std::io::Cursor::new(data)).map(|d| d.into_frames().all(|f| f.is_ok()));
    if frames.unwrap_or(false) { compressed_picture(data) } else { bad(DAMAGED) }
}

fn plain_picture(data: &[u8], kind: &str) -> Verdict {
    match image::load_from_memory(data) {
        Err(image::ImageError::Unsupported(_)) => unsure("Bu resim çeşidi çözülerek denetlenemiyor"),
        Err(_) => bad(DAMAGED),
        Ok(_) if kind == "webp" => compressed_picture(data),
        Ok(_) => unsure("Resim açılıyor ama bu türde renk bozulması kesin anlaşılamaz"),
    }
}

// --- sound

/// Decode the whole sound track.
fn sound(path: &Path, required: bool) -> Verdict {
    use symphonia::core::{codecs::audio::AudioDecoderOptions, errors::Error, formats::TrackType, io::MediaSourceStream};
    let Ok(file) = File::open(path) else { return unsure(NOT_DECODED) };
    let stream = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = symphonia::core::formats::probe::Hint::new();
    hint.with_extension(&extension(&path.to_string_lossy()));
    let failed = |text: &str| if required { bad(text) } else { unsure(NOT_DECODED) };
    let Ok(mut format) = symphonia::default::get_probe().probe(&hint, stream, Default::default(), Default::default()) else {
        return failed("Ses açılamadı");
    };
    let Some(track) = format.default_track(TrackType::Audio) else { return unsure(NOT_DECODED) };
    let (id, params) = (track.id, track.codec_params.clone());
    let options = AudioDecoderOptions::default().verify(true);
    let Some(mut decoder) = params
        .as_ref()
        .and_then(|p| p.audio())
        .and_then(|p| symphonia::default::get_codecs().make_audio_decoder(p, &options).ok())
    else {
        return unsure(NOT_DECODED);
    };
    let (mut total, mut broken) = (0u64, 0u64);
    loop {
        match format.next_packet() {
            Ok(Some(packet)) if packet.track_id == id => {
                total += 1;
                broken += decoder.decode(&packet).is_err() as u64;
            }
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(Error::ResetRequired) => decoder.reset(),
            Err(Error::IoError(_)) => return bad(TAIL_LOST),
            Err(_) => return bad(DAMAGED),
        }
    }
    if total == 0 {
        return failed("Ses verisi bulunamadı");
    }
    if broken > 0 {
        return bad(format!("Sesin %{} kadarı bozuk", (100 * broken / total).max(1)));
    }
    if decoder.finalize().verify_ok == Some(false) { bad(DAMAGED) } else { WHOLE }
}

fn mp3(path: &Path, data: &[u8]) -> Verdict {
    let (mut at, mut end) = (0, data.len());
    if data.starts_with(b"ID3") && data.len() > 10 {
        at = 10 + data[6..10].iter().fold(0, |n, &b| n << 7 | (b & 127) as usize);
    }
    if end >= 128 && &data[end - 128..end - 125] == b"TAG" {
        end -= 128;
    }
    let (mut frames, mut lost) = (0, 0);
    while at + 4 <= end {
        if let Some(length) = mp3_frame(&data[at..]) {
            if at + length > end {
                return bad(TAIL_LOST);
            }
            frames += 1;
            at += length;
            continue;
        }
        if data[at..].starts_with(b"APETAGEX") || data[at..].starts_with(b"LYRICSBE") || frames > 0 && data[at..end].iter().all(|&b| b == 0) {
            break;
        }
        // Continue where two frames follow each other again.
        let next = (at + 1..end.saturating_sub(4)).find(|&i| {
            data[i] == 0xFF && mp3_frame(&data[i..]).is_some_and(|n| i + n >= end || mp3_frame(&data[i + n..]).is_some())
        });
        let next = next.unwrap_or(end);
        lost += if frames > 0 { next - at } else { 0 };
        at = next;
    }
    if frames == 0 {
        return bad("Ses verisi bulunamadı");
    }
    if lost > 0 {
        return bad(format!("Sesin %{} kadarı bozuk", (100 * lost / data.len()).max(1)));
    }
    sound(path, true)
}

/// Ogg pages (Vorbis, Opus, WhatsApp voice notes) carry checksums.
fn ogg(data: &[u8]) -> Verdict {
    let (mut at, mut ended) = (0, false);
    while at < data.len() {
        let Some(head) = data.get(at..at + 27).filter(|h| h.starts_with(b"OggS")) else {
            return bad(if data.len() - at < 27 { TAIL_LOST } else { DAMAGED });
        };
        let segments = head[26] as usize;
        let body: usize = data.get(at + 27..at + 27 + segments).unwrap_or(&[]).iter().map(|&b| b as usize).sum();
        let Some(page) = data.get(at..at + 27 + segments + body) else { return bad(TAIL_LOST) };
        let sum = page.iter().enumerate().fold(0u32, |sum, (i, &b)| {
            let b = if (22..26).contains(&i) { 0 } else { b };
            (0..8).fold(sum ^ (b as u32) << 24, |s, _| s << 1 ^ if s >> 31 == 1 { 0x04C1_1DB7 } else { 0 })
        });
        if sum as u64 != le32(page, 22) {
            return bad(DAMAGED);
        }
        ended = head[5] & 4 != 0;
        at += page.len();
    }
    if ended { WHOLE } else { unsure("Hatasız ama kaydın sonu eksik olabilir") }
}

// --- MP4, MOV, 3GP, HEIC

struct Atom {
    tag: [u8; 4],
    body: u64,
    /// None when it runs past its container.
    end: Option<u64>,
}

fn atoms(file: &mut File, start: u64, end: u64) -> Vec<Atom> {
    let (mut at, mut out) = (start, Vec::new());
    while at + 8 <= end && out.len() < 100_000 {
        let head = piece(file, at, 16);
        if head.len() < 8 {
            break;
        }
        let (mut length, mut header) = (be32(&head, 0), 8);
        if length == 1 {
            (length, header) = (be32(&head, 8) << 32 | be32(&head, 12), 16);
        } else if length == 0 {
            length = end - at;
        }
        let stop = at.checked_add(length).filter(|&s| length >= header && s <= end);
        out.push(Atom { tag: [head[4], head[5], head[6], head[7]], body: at + header, end: stop });
        match stop {
            Some(s) => at = s,
            None => break,
        }
    }
    out
}

fn piece(file: &mut File, at: u64, length: usize) -> Vec<u8> {
    let mut data = Vec::new();
    if file.seek(SeekFrom::Start(at)).is_ok() {
        let _ = file.take(length as u64).read_to_end(&mut data);
    }
    data
}

fn find(file: &mut File, start: u64, end: u64, path: &[&[u8; 4]]) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    for atom in atoms(file, start, end) {
        if let (true, Some(stop)) = (&atom.tag == path[0], atom.end) {
            if path.len() == 1 {
                out.push((atom.body, stop));
            } else {
                out.extend(find(file, atom.body, stop, &path[1..]));
            }
        }
    }
    out
}

/// Position and size of every sample of a track.
fn samples(file: &mut File, table: (u64, u64)) -> Vec<(u64, u64)> {
    let mut load = |tag: &[u8; 4]| {
        find(file, table.0, table.1, &[tag]).first().map(|&(a, b)| piece(file, a, (b - a).min(1 << 30) as usize)).unwrap_or_default()
    };
    let (sizes, short, long, plan) = (load(b"stsz"), load(b"stco"), load(b"co64"), load(b"stsc"));
    let (same, count) = (be32(&sizes, 4), be32(&sizes, 8).min(100_000_000));
    let chunks: Vec<u64> = if short.len() >= 8 {
        short[8..].as_chunks::<4>().0.iter().map(|c| be32(c, 0)).collect()
    } else {
        long.get(8..).unwrap_or(&[]).as_chunks::<8>().0.iter().map(|c| be32(c, 0) << 32 | be32(c, 4)).collect()
    };
    let plan: Vec<(u64, u64)> = plan.get(8..).unwrap_or(&[]).as_chunks::<12>().0.iter().map(|c| (be32(c, 0), be32(c, 4))).collect();
    let (mut out, mut number, mut step) = (Vec::new(), 0u64, 0);
    for (index, mut offset) in chunks.into_iter().enumerate() {
        while plan.get(step + 1).is_some_and(|p| p.0 <= index as u64 + 1) {
            step += 1;
        }
        for _ in 0..plan.get(step).map_or(1, |p| p.1) {
            if number >= count {
                return out;
            }
            let size = if same > 0 { same } else { be32(&sizes, 12 + number as usize * 4) };
            out.push((offset, size));
            offset += size;
            number += 1;
        }
    }
    out
}

/// Size of the length field in front of H.264 and H.265 units, None for other codecs.
fn unit_width(file: &mut File, table: (u64, u64)) -> Option<usize> {
    let (a, b) = *find(file, table.0, table.1, &[b"stsd"]).first()?;
    let data = piece(file, a, (b - a).min(65536) as usize);
    [(b"avcC", 8), (b"hvcC", 25)].iter().find_map(|(tag, skip)| {
        let at = data.windows(4).position(|w| w == *tag)?;
        Some((data.get(at + skip)? & 3) as usize + 1)
    })
}

fn sample_fits(file: &mut File, offset: u64, size: u64, width: usize) -> bool {
    let (mut at, end) = (offset, offset + size);
    while at < end {
        let head = piece(file, at, width);
        let length = head.iter().fold(0u64, |n, &b| n << 8 | b as u64);
        if head.len() < width || length == 0 || at + width as u64 + length > end {
            return false;
        }
        at += width as u64 + length;
    }
    true
}

fn mp4(path: &Path, file: &mut File, size: u64, kind: &str) -> Verdict {
    let top = atoms(file, 0, size);
    let has = |tag: &[u8; 4]| top.iter().any(|a| &a.tag == tag && a.end.is_some());
    if kind == "heif" {
        let whole = has(b"meta") && top.iter().all(|a| a.end.is_some());
        return if whole { unsure(NOT_DECODED) } else { bad(TAIL_LOST) };
    }
    if !has(b"moov") {
        return bad("Oynatma bilgisi eksik, onarılması gerekir");
    }
    if top.iter().any(|a| a.end.is_none()) {
        return bad(TAIL_LOST);
    }
    let (mut total, mut broken, mut pictures) = (0u64, 0u64, false);
    for table in find(file, 0, size, &[b"moov", b"trak", b"mdia", b"minf", b"stbl"]) {
        let width = unit_width(file, table);
        pictures |= width.is_some();
        for (offset, length) in samples(file, table) {
            total += 1;
            let fits = offset + length <= size && width.is_none_or(|w| sample_fits(file, offset, length, w));
            broken += !fits as u64;
        }
    }
    if broken > 0 {
        return bad(format!("Kaydın %{} kadarı bozuk veya eksik", (100 * broken / total).max(1)));
    }
    let heard = guarded(|| sound(path, false)).unwrap_or_else(|| bad("Sesi bozuk"));
    let only_sound = !pictures && crate::media::group_of(&path.to_string_lossy()) == Group::Audio;
    match heard.good {
        Some(false) => heard,
        Some(true) if only_sound => WHOLE,
        Some(true) => unsure("Yapısı ve sesi düzgün, görüntüsü çözülerek denetlenmedi"),
        None => unsure(NOT_DECODED),
    }
}

// --- documents

fn pdf(data: &[u8]) -> Verdict {
    let tail = &data[data.len().saturating_sub(2048)..];
    let has = |text: &[u8]| tail.windows(text.len()).any(|w| w == text);
    if has(b"startxref") && has(b"%%EOF") { unsure("Başı ve sonu düzgün, içi denetlenmedi") } else { bad(TAIL_LOST) }
}

fn archive(file: File) -> Verdict {
    use zip::result::ZipError;
    let Ok(mut archive) = zip::ZipArchive::new(std::io::BufReader::new(file)) else { return bad("Dosya bozuk veya eksik") };
    for i in 0..archive.len() {
        match archive.by_index(i) {
            Ok(mut entry) => {
                // Reading to the end verifies the checksum.
                if std::io::copy(&mut entry, &mut std::io::sink()).is_err() {
                    return bad(DAMAGED);
                }
            }
            Err(ZipError::UnsupportedArchive(_) | ZipError::InvalidPassword) => return unsure("Şifreli veya farklı sıkıştırılmış, içi denetlenemedi"),
            Err(_) => return bad(DAMAGED),
        }
    }
    WHOLE
}
