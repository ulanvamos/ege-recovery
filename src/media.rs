//! Recognises image, video and audio formats, old and new, by extension and by content.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Image,
    Video,
    Audio,
    Other,
}

impl Group {
    pub const ALL: [Group; 4] = [Group::Image, Group::Video, Group::Audio, Group::Other];
    pub fn label(self) -> &'static str {
        match self {
            Group::Image => "Resim",
            Group::Video => "Video",
            Group::Audio => "Ses",
            Group::Other => "Diğer",
        }
    }
}

const RAW: &str = " dng nef nrw cr2 cr3 crw arw sr2 srf pef srw orf rw2 raw raf x3f mrw 3fr fff erf kdc dcr mos iiq mef rwl gpr ";
const IMAGE: &str = " jpg jpeg jpe jfif jfi thm insp mpo png apng gif bmp dib tif tiff webp heic heif hif avif jxl jp2 j2k jpx psd psb ico cur tga pcx svg ";
const VIDEO: &str = " mp4 m4v mov qt 3gp 3gpp 3g2 f4v insv lrv avi divx mkv webm wmv asf flv mpg mpeg mpe m1v m2v vob mod tod ts mts m2ts m2t rm rmvb ogv ogm mxf dv ";
const AUDIO: &str = " mp3 mp2 aac wav w64 aif aiff aifc flac amr awb wma m4a m4b m4r caf au snd mid midi ape wv ac3 eac3 dts ogg oga opus spx mka tta mpc voc ra ";
/// Raw streams and header-less formats: a missing signature proves nothing.
const LOOSE: &str = " mp3 mp2 aac ts mts m2ts m2t vob mpg mpeg mpe ac3 eac3 dts ";
const UNSIGNED: &str = " tga pcx svg m1v m2v dv mod tod mp2 w64 ";
const ZIP: &str = " zip docx xlsx pptx odt ods odp epub jar apk ";
const OLE: &str = " doc xls ppt msg ";

fn listed(list: &str, ext: &str) -> bool {
    !ext.is_empty() && !ext.contains(' ') && list.contains(&format!(" {ext} "))
}

pub fn extension(name: &str) -> String {
    match name.rsplit(['/', '\\']).next().unwrap_or(name).rsplit_once('.') {
        Some((_, ext)) => ext.to_ascii_lowercase(),
        None => String::new(),
    }
}

pub fn group_of(name: &str) -> Group {
    let ext = extension(name);
    if listed(IMAGE, &ext) || listed(RAW, &ext) {
        Group::Image
    } else if listed(VIDEO, &ext) {
        Group::Video
    } else if listed(AUDIO, &ext) {
        Group::Audio
    } else {
        Group::Other
    }
}

pub fn is_raw_photo(name: &str) -> bool {
    listed(RAW, &extension(name))
}

pub fn kind_group(kind: &str) -> Group {
    match kind {
        "jpg" | "png" | "gif" | "bmp" | "tif" | "webp" | "heif" | "jxl" | "jp2" | "psd" | "ico" | "raw" => Group::Image,
        "mp4" | "avi" | "mkv" | "asf" | "flv" | "mpg" | "ts" | "rm" | "mxf" => Group::Video,
        "ogg" | "mp3" | "aac" | "wav" | "aiff" | "flac" | "amr" | "caf" | "au" | "mid" | "ape" | "wv" | "ac3" | "dts"
        | "tta" | "mpc" | "voc" => Group::Audio,
        _ => Group::Other,
    }
}

const PREFIXES: &[(&[u8], &str)] = &[
    (b"\xff\xd8\xff", "jpg"), (b"\x89PNG\r\n\x1a\n", "png"), (b"GIF87a", "gif"), (b"GIF89a", "gif"),
    (b"II*\0", "tif"), (b"MM\0*", "tif"), (b"II+\0", "tif"), (b"MM\0+", "tif"),
    (b"IIU\0", "raw"), (b"IIRO", "raw"), (b"IIRS", "raw"), (b"MMOR", "raw"), (b"FUJIFILMCCD-RAW", "raw"),
    (b"FOVb", "raw"), (b"\0MRM", "raw"), (b"II\x1a\0\0\0HEAPCCDR", "raw"),
    (b"8BPS", "psd"), (b"\0\0\x01\0", "ico"), (b"\0\0\x02\0", "ico"),
    (b"\xff\x0a", "jxl"), (b"\0\0\0\x0cJXL ", "jxl"), (b"\0\0\0\x0cjP  ", "jp2"), (b"\xff\x4f\xff\x51", "jp2"),
    (b"\x1a\x45\xdf\xa3", "mkv"), (b"\x30\x26\xb2\x75\x8e\x66\xcf\x11", "asf"), (b"FLV\x01", "flv"),
    (b"\0\0\x01\xba", "mpg"), (b"\0\0\x01\xb3", "mpg"), (b".RMF", "rm"), (b".ra\xfd", "rm"),
    (b"\x06\x0e\x2b\x34", "mxf"), (b"OggS", "ogg"),
    (b"fLaC", "flac"), (b"#!AMR", "amr"), (b"caff", "caf"), (b".snd", "au"), (b"MThd", "mid"), (b"MAC ", "ape"),
    (b"wvpk", "wv"), (b"\x0b\x77", "ac3"), (b"\x7f\xfe\x80\x01", "dts"), (b"TTA1", "tta"), (b"MPCK", "mpc"),
    (b"MP+", "mpc"), (b"Creative Voice File", "voc"), (b"ADIF", "aac"), (b"ID3", "mp3"),
    (b"%PDF", "pdf"), (b"PK\x03\x04", "zip"), (b"PK\x05\x06", "zip"), (b"Rar!", "rar"), (b"7z\xbc\xaf\x27\x1c", "7z"),
    (b"\xd0\xcf\x11\xe0", "ole"), (b"SQLite format 3\0", "sqlite"), (b"MZ", "exe"),
];

/// Content kind from the first bytes. Transport streams need about 400 bytes.
pub fn sniff(head: &[u8]) -> Option<&'static str> {
    let part = |a: usize, b: usize| head.get(a..b).unwrap_or(&[]);
    if matches!(part(0, 4), b"RIFF" | b"RF64") {
        return match part(8, 12) {
            b"WEBP" => Some("webp"),
            b"WAVE" => Some("wav"),
            b"AVI " | b"AVIX" => Some("avi"),
            _ => None,
        };
    }
    if part(0, 4) == b"FORM" && matches!(part(8, 12), b"AIFF" | b"AIFC") {
        return Some("aiff");
    }
    match part(4, 8) {
        b"ftyp" => {
            return Some(match part(8, 12) {
                b"crx " => "raw",
                b"heic" | b"heix" | b"heim" | b"heis" | b"hevc" | b"mif1" | b"msf1" | b"avif" | b"avis" => "heif",
                _ => "mp4",
            });
        }
        b"moov" | b"mdat" | b"wide" | b"free" | b"skip" | b"pnot" => return Some("mp4"),
        _ => {}
    }
    if let Some((_, kind)) = PREFIXES.iter().find(|(prefix, _)| head.starts_with(prefix)) {
        return Some(kind);
    }
    if part(0, 2) == b"BM" && part(6, 10) == [0; 4] {
        return Some("bmp");
    }
    if [(0, 188), (4, 192)].iter().any(|(start, step)| (0..3).all(|i| head.get(start + i * step) == Some(&0x47))) {
        return Some("ts");
    }
    if head.len() >= 4 && head[0] == 0xFF {
        if head[1] & 0xF6 == 0xF0 {
            return Some("aac");
        }
        if mp3_frame(head).is_some() {
            return Some("mp3");
        }
    }
    None
}

/// None: this extension has no signature to compare. A photo or clip saved under the wrong
/// extension of the same group still counts as a match.
pub fn header_matches(name: &str, head: &[u8]) -> Option<bool> {
    let (ext, kind) = (extension(name), sniff(head));
    let fixed = match ext.as_str() {
        e if listed(ZIP, e) => Some("zip"),
        e if listed(OLE, e) => Some("ole"),
        "pdf" => Some("pdf"),
        "rar" => Some("rar"),
        "7z" => Some("7z"),
        "sqlite" => Some("sqlite"),
        "exe" | "dll" => Some("exe"),
        _ => None,
    };
    if fixed.is_some() {
        return Some(kind == fixed);
    }
    let claimed = group_of(name);
    if claimed == Group::Other || listed(UNSIGNED, &ext) {
        return None;
    }
    let Some(kind) = kind else {
        return if listed(LOOSE, &ext) { None } else { Some(false) };
    };
    let found = kind_group(kind);
    Some(found == claimed || matches!((found, claimed), (Group::Video, Group::Audio) | (Group::Audio, Group::Video)))
}

/// Length of the MPEG audio frame that starts here.
pub fn mp3_frame(head: &[u8]) -> Option<usize> {
    if head.len() < 4 || head[0] != 0xFF || head[1] & 0xE0 != 0xE0 {
        return None;
    }
    const V1L1: [u32; 14] = [32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448];
    const V1L2: [u32; 14] = [32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384];
    const V1L3: [u32; 14] = [32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
    const V2L1: [u32; 14] = [32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256];
    const V2L3: [u32; 14] = [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
    let (version, layer) = (head[1] >> 3 & 3, head[1] >> 1 & 3);
    let (rate, sample, padding) = ((head[2] >> 4) as usize, (head[2] >> 2 & 3) as usize, (head[2] >> 1 & 1) as u32);
    if version == 1 || layer == 0 || rate == 0 || rate == 15 || sample == 3 {
        return None;
    }
    let table = match (version, layer) {
        (3, 3) => V1L1,
        (3, 2) => V1L2,
        (3, _) => V1L3,
        (_, 3) => V2L1,
        _ => V2L3,
    };
    let rate = table[rate - 1] * 1000;
    let sample = [44100, 48000, 32000][sample] >> match version { 3 => 0, 2 => 1, _ => 2 };
    Some(if layer == 3 {
        (12 * rate / sample + padding) * 4
    } else {
        (if layer == 1 && version != 3 { 72 } else { 144 }) * rate / sample + padding
    } as usize)
}
