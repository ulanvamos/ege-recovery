//! Gets something usable out of damaged media. The raw recovered file is never changed.

use crate::media::sniff;
use crate::validate::guarded;
use image::{DynamicImage, GrayImage, RgbImage};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

const REPAIRED: &str = "onarılmış";
const THUMBNAIL: &str = "küçük kopya";
const HEAD_LIMIT: u64 = 256 << 20;

/// Decode a JPEG as far as it goes; lost parts stay grey or black.
pub fn loose_jpeg(data: &[u8]) -> Option<DynamicImage> {
    use zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};
    guarded(|| {
        let options = DecoderOptions::new_safe().set_strict_mode(false).set_max_width(65535).set_max_height(65535)
            .jpeg_set_out_colorspace(ColorSpace::RGB);
        let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(data), options);
        let pixels = decoder.decode().ok()?;
        let (width, height) = decoder.dimensions()?;
        let (width, height) = (width as u32, height as u32);
        if pixels.len() == (width as usize) * height as usize {
            return GrayImage::from_raw(width, height, pixels).map(Into::into);
        }
        RgbImage::from_raw(width, height, pixels).map(Into::into)
    })?
}

/// JPEG previews stored inside photos and camera RAW files, largest first.
pub fn embedded_pictures(data: &[u8]) -> Vec<DynamicImage> {
    let (mut found, mut at) = (Vec::new(), 1);
    while let Some(next) = data.get(at..).and_then(|d| d.windows(3).position(|w| w == b"\xff\xd8\xff")) {
        at += next;
        if let Some(picture) = loose_jpeg(&data[at..data.len().min(at + (64 << 20))])
            && picture.width() >= 32
        {
            found.push(picture);
        }
        at += 3;
        if found.len() == 12 {
            break;
        }
    }
    found.sort_by_key(|p| std::cmp::Reverse(p.width() as u64 * p.height() as u64));
    found
}

/// Decode the rows of a PNG that survived; the missing part stays empty.
pub fn rebuild_png(data: &[u8]) -> Option<DynamicImage> {
    let be32 = |at: usize| data.get(at..at + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let (mut at, mut header, mut packed, mut keep) = (8, None, Vec::new(), Vec::new());
    while let (Some(length), Some(tag)) = (be32(at), data.get(at + 4..at + 8)) {
        let body = &data[at + 8..data.len().min((at + 8).saturating_add(length))];
        match tag {
            b"IHDR" if body.len() == 13 => header = Some(body),
            b"IDAT" => packed.extend_from_slice(body),
            b"PLTE" | b"tRNS" => keep.push((tag, body)),
            _ if !tag.iter().all(u8::is_ascii_alphabetic) => break,
            _ => {}
        }
        at = (at + 12).checked_add(length)?;
    }
    let header = header?;
    let size = |i: usize| u32::from_be_bytes([header[i], header[i + 1], header[i + 2], header[i + 3]]) as usize;
    let (width, height, depth) = (size(0), size(4), header[8] as usize);
    let channels = match header[9] { 0 | 3 => 1, 2 => 3, 4 => 2, 6 => 4, _ => return None };
    let pixels = width.checked_mul(height)?;
    if header[12] != 0 || pixels == 0 || pixels > 500_000_000 {
        return None;
    }
    let row = 1 + (width * channels * depth).div_ceil(8);
    let mut rows = vec![0; row * height];
    let mut reader = flate2::read::ZlibDecoder::new(&packed[..]);
    let mut filled = 0;
    while filled < rows.len() {
        match reader.read(&mut rows[filled..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => filled += n,
        }
    }
    // An impossible filter byte marks the first row that cannot be trusted.
    let good = (0..filled / row).find(|&y| rows[y * row] > 4).unwrap_or(filled / row);
    if good == 0 {
        return None;
    }
    rows[good * row..].fill(0);
    let mut whole = data[..8].to_vec();
    let mut chunk = |tag: &[u8], body: &[u8]| {
        whole.extend((body.len() as u32).to_be_bytes());
        let from = whole.len();
        whole.extend_from_slice(tag);
        whole.extend_from_slice(body);
        whole.extend(crc32fast::hash(&whole[from..]).to_be_bytes());
    };
    chunk(b"IHDR", header);
    keep.iter().for_each(|(tag, body)| chunk(tag, body));
    let mut writer = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    writer.write_all(&rows).ok()?;
    chunk(b"IDAT", &writer.finish().ok()?);
    chunk(b"IEND", b"");
    image::load_from_memory(&whole).ok()
}

fn free_name(path: &Path, label: &str, ext: &str) -> PathBuf {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    (1..)
        .map(|n| path.with_file_name(if n == 1 { format!("{stem} ({label}).{ext}") } else { format!("{stem} ({label} {n}).{ext}") }))
        .find(|p| !p.exists())
        .unwrap_or_default()
}

/// Correct the lengths in a WAV that was cut short, so players accept it.
fn repair_wav(path: &Path, output: &Path) -> std::io::Result<bool> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    let mut head = Vec::new();
    (&mut file).take(65536).read_to_end(&mut head)?;
    let mut at = 12;
    while head.get(at..at + 4).is_some_and(|t| t != b"data") {
        let length = head.get(at + 4..at + 8).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
        at = at.saturating_add(8 + length + length % 2);
    }
    if at + 8 >= head.len() || size > u32::MAX as u64 {
        return Ok(false);
    }
    head[4..8].copy_from_slice(&((size - 8) as u32).to_le_bytes());
    head[at + 4..at + 8].copy_from_slice(&((size - at as u64 - 8) as u32).to_le_bytes());
    let mut out = File::create_new(output)?;
    out.write_all(&head)?;
    std::io::copy(&mut file, &mut out)?;
    Ok(true)
}

/// Save a usable copy next to a damaged file. Returns its path.
pub fn salvage(path: &Path) -> std::io::Result<Option<PathBuf>> {
    let mut data = Vec::new();
    File::open(path)?.take(HEAD_LIMIT).read_to_end(&mut data)?;
    let kind = sniff(&data).unwrap_or("");
    if kind == "wav" {
        let output = free_name(path, REPAIRED, "wav");
        return Ok(repair_wav(path, &output)?.then_some(output));
    }
    let (picture, label) = match decode(&data, kind) {
        Some(p) => (Some(p), REPAIRED),
        None => (embedded_pictures(&data).into_iter().next(), THUMBNAIL),
    };
    let Some(picture) = picture else { return Ok(None) };
    let lossless = matches!(kind, "png" | "gif") && label == REPAIRED;
    let output = free_name(path, label, if lossless { "png" } else { "jpg" });
    let mut bytes = std::io::Cursor::new(Vec::new());
    let written = if lossless {
        picture.write_to(&mut bytes, image::ImageFormat::Png)
    } else {
        picture.to_rgb8().write_with_encoder(image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 95))
    };
    if written.is_err() {
        return Ok(None);
    }
    File::create_new(&output)?.write_all(bytes.get_ref())?;
    Ok(Some(output))
}

fn decode(data: &[u8], kind: &str) -> Option<DynamicImage> {
    match kind {
        "jpg" => loose_jpeg(data),
        "png" => guarded(|| image::load_from_memory(data).ok())?.or_else(|| rebuild_png(data)),
        "gif" | "webp" | "bmp" | "tif" | "ico" => guarded(|| image::load_from_memory(data).ok())?,
        _ => None,
    }
}

/// A picture to show before saving, plus a note about where it came from.
pub fn preview(data: &[u8], limit: u32) -> (Option<DynamicImage>, &'static str) {
    let kind = sniff(data).unwrap_or("");
    let (mut picture, mut note) = (decode(data, kind), "");
    if picture.is_none() || kind == "tif" {
        let inside = embedded_pictures(data).into_iter().next();
        if inside.as_ref().map_or(0, |p| p.width()) > picture.as_ref().map_or(0, |p| p.width()) {
            (picture, note) = (inside, "Dosyanın içindeki önizleme resmi");
        }
    }
    let picture = picture.map(|p| if p.width().max(p.height()) > limit { p.thumbnail(limit, limit) } else { p });
    if picture.is_none() { (None, "Önizleme yok") } else { (picture, note) }
}
