//! Writes recovered files to a safe destination and reports the outcome.

use crate::disks::check_destination;
use crate::error::{Error, Result, other};
use crate::fs::{Chance, Content, DeletedFile};
use crate::media::{Group, group_of};
use crate::salvage::salvage;
use crate::source::Source;
use crate::validate::validate_file;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

const BLOCK: usize = 1 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Outcome {
    Intact,
    Unchecked,
    Partial,
    Overwritten,
    Erased,
    Failed,
}

impl Outcome {
    pub fn label(self) -> &'static str {
        match self {
            Outcome::Intact => "Sağlam",
            Outcome::Unchecked => "Denetlenemedi",
            Outcome::Partial => "Kısmi",
            Outcome::Overwritten => "Üzerine yazılmış",
            Outcome::Erased => "İçerik silinmiş",
            Outcome::Failed => "Kurtarılamadı",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Recovered {
    pub original: String,
    pub size: u64,
    pub output: Option<PathBuf>,
    pub outcome: Outcome,
    pub reason: String,
    /// Repaired copy or thumbnail, saved separately.
    pub extra: Option<PathBuf>,
}

pub fn safe_name(name: &str) -> String {
    let clean: String = name.chars().map(|c| if c < ' ' || r#"<>:"/\|?*"#.contains(c) { '_' } else { c }).take(200).collect();
    let clean = clean.trim_end_matches(['.', ' ']);
    if clean.is_empty() {
        return "_".into();
    }
    let stem = clean.split('.').next().unwrap_or("").trim_end().to_ascii_lowercase();
    let numbered = |p: &str| stem.strip_prefix(p).is_some_and(|n| n.chars().count() == 1 && "0123456789¹²³".contains(n));
    let reserved = matches!(stem.as_str(), "con" | "prn" | "aux" | "nul") || numbered("com") || numbered("lpt");
    if reserved { format!("_{clean}") } else { clean.into() }
}

fn create_new(folder: &Path, name: &str) -> Result<(PathBuf, File)> {
    let (stem, ext) = name.rsplit_once('.').map_or((name, String::new()), |(s, e)| (s, format!(".{e}")));
    for number in 0..100_000 {
        let path = folder.join(if number == 0 { name.to_string() } else { format!("{stem} ({number}){ext}") });
        match File::create_new(&path) {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    other(format!("{name} için boş ad bulunamadı."))
}

pub fn recover(source: &Source, files: &[DeletedFile], destination: &Path, progress: &dyn Fn(u64, u64),
               stopped: &dyn Fn() -> bool) -> Result<Vec<Recovered>> {
    check_destination(&source.path, destination)?;
    let destination = std::path::absolute(destination)?;
    std::fs::create_dir_all(&destination)?;
    let mut results = Vec::new();
    let mut outcome = Ok(());
    for (number, file) in files.iter().enumerate() {
        if stopped() {
            break;
        }
        match recover_one(source, file, &destination) {
            Ok(r) => results.push(r),
            Err(e) => {
                outcome = Err(e);
                break;
            }
        }
        progress(number as u64 + 1, files.len() as u64);
    }
    report(&destination, &results)?;
    outcome.map(|_| results)
}

fn recover_one(source: &Source, file: &DeletedFile, destination: &Path) -> Result<Recovered> {
    let folder = file.folder.split('/').filter(|p| !p.is_empty()).fold(destination.to_path_buf(), |f, p| f.join(safe_name(p)));
    std::fs::create_dir_all(&folder)?;
    let (path, mut out) = create_new(&folder, &safe_name(&file.name))?;
    let bad_before = source.bad_reads();
    let written = write_content(source, file, &mut out);
    if source.is_gone() || written.is_err() {
        drop(out);
        let _ = std::fs::remove_file(&path);
        return Err(written.err().unwrap_or(Error::Gone));
    }
    let written = written?;
    if file.modified > 0 {
        let _ = out.set_modified(UNIX_EPOCH + Duration::from_secs(file.modified as u64));
    }
    drop(out);
    let damage = if written < file.size {
        "Dosyanın sonu okunamadı"
    } else if source.bad_reads() > bad_before {
        "Diskte okunamayan yerler var"
    } else {
        ""
    };
    let (mut outcome, mut reason, extra) = assess(&path, &file.name, damage);
    let known = match file.chance {
        Chance::Likely => None,
        Chance::Partial => Some(Outcome::Partial),
        Chance::Overwritten => Some(Outcome::Overwritten),
        Chance::Erased => Some(Outcome::Erased),
        Chance::Unrated => (outcome == Outcome::Intact).then_some(Outcome::Unchecked),
    };
    if let (Some(known), "") = (known, damage) {
        (outcome, reason) = (known, file.reason.clone());
    }
    Ok(Recovered { original: file.path(), size: file.size, output: Some(path), outcome, reason, extra })
}

fn write_content(source: &Source, file: &DeletedFile, out: &mut File) -> Result<u64> {
    let mut done = 0;
    // Compressed files are read in whole units.
    let block = if let Content::Compressed(_, unit) = file.content { BLOCK.next_multiple_of(unit as usize) } else { BLOCK };
    while done < file.size && !source.is_gone() {
        let data = file.read(source, done, block);
        if data.is_empty() {
            break;
        }
        out.write_all(&data)?;
        done += data.len() as u64;
    }
    Ok(done)
}

/// Judge a saved file and, if it is damaged media, save a usable copy next to it.
pub fn assess(path: &Path, name: &str, known_damage: &str) -> (Outcome, String, Option<PathBuf>) {
    let verdict = match validate_file(path, name) {
        Ok(v) => v,
        Err(e) => return (Outcome::Unchecked, Error::Io(e).to_string(), None),
    };
    if known_damage.is_empty() && verdict.good != Some(false) {
        return (if verdict.good.is_some() { Outcome::Intact } else { Outcome::Unchecked }, verdict.reason, None);
    }
    let extra = if group_of(name) == Group::Other { None } else { salvage(path).unwrap_or(None) };
    (Outcome::Partial, if known_damage.is_empty() { verdict.reason } else { known_damage.into() }, extra)
}

/// Judge files that PhotoRec already saved, and write the report.
pub fn assess_files(paths: &[PathBuf], destination: &Path, progress: &dyn Fn(u64, u64), stopped: &dyn Fn() -> bool) -> Result<Vec<Recovered>> {
    let mut results = Vec::new();
    for (number, path) in paths.iter().enumerate() {
        if stopped() {
            break;
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let (outcome, reason, extra) = assess(path, &name, "");
        let size = path.metadata().map_or(0, |m| m.len());
        results.push(Recovered { original: name, size, output: Some(path.clone()), outcome, reason, extra });
        progress(number as u64 + 1, paths.len() as u64);
    }
    report(destination, &results)?;
    Ok(results)
}

fn report(destination: &Path, results: &[Recovered]) -> Result<()> {
    let quote = |text: &str| {
        // A leading formula sign would be executed by spreadsheet programs.
        let text = if text.starts_with(['=', '+', '-', '@']) { format!("'{text}") } else { text.into() };
        format!("\"{}\"", text.replace('"', "\"\""))
    };
    let path = |p: &Option<PathBuf>| quote(&p.as_ref().map(|p| p.to_string_lossy()).unwrap_or_default());
    let mut text = String::from("\u{feff}Asıl yol;Boyut;Durum;Açıklama;Kaydedilen dosya;Onarılan kopya\r\n");
    for r in results {
        text += &format!("{};{};{};{};{};{}\r\n", quote(&r.original), r.size, r.outcome.label(), quote(&r.reason), path(&r.output), path(&r.extra));
    }
    create_new(destination, "kurtarma-raporu.csv")?.1.write_all(text.as_bytes())?;
    Ok(())
}
