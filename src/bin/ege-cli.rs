//! Command line version, also used for the end-to-end test on GitHub.

use ege_recovery::error::{Result, other};
use ege_recovery::fs::{self, Watch};
use ege_recovery::source::Source;
use ege_recovery::{disks, human, imaging, photorec, recover};
use std::path::Path;

const HELP: &str = r"Kullanım:
  ege-cli diskler
  ege-cli tara <disk veya kopya>
  ege-cli kurtar <disk veya kopya> <hedef klasör> [aranacak metin]
  ege-cli kopyala <disk> <kopya.img>
  ege-cli derin <disk veya kopya> <hedef klasör>";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = run(&args.iter().map(String::as_str).collect::<Vec<_>>()) {
        eprintln!("Hata: {e}");
        std::process::exit(1);
    }
}

fn scan(source: &Source) -> Result<fs::ScanResult> {
    let result = fs::scan(source, &Watch { progress: &|_| {}, stopped: &|| false })?;
    result.volumes.iter().for_each(|v| eprintln!("Bölüm: {v}"));
    result.notes.iter().for_each(|n| eprintln!("Not: {n}"));
    Ok(result)
}

fn run(args: &[&str]) -> Result<()> {
    match args {
        ["diskler"] => {
            for d in disks::list()? {
                println!("{}  {}  {}  {}  {}  {}", d.path(), human(d.size), d.name, d.media, d.health, d.letters.join(" "));
            }
        }
        ["tara", source] => {
            let result = scan(&Source::open(source)?)?;
            for f in &result.files {
                println!("{:<26} {:>10}  {}  {}", f.chance.label(), human(f.size), f.path(), f.reason);
            }
            println!("{} silinmiş dosya bulundu.", result.files.len());
        }
        ["kurtar", source, target, rest @ ..] => {
            let source = Source::open(source)?;
            disks::check_destination(&source.path, Path::new(target))?;
            let mut files = scan(&source)?.files;
            if let Some(text) = rest.first() {
                files.retain(|f| f.path().to_lowercase().contains(&text.to_lowercase()));
            }
            let done = recover::recover(&source, &files, Path::new(target), &|_, _| {}, &|| false)?;
            for r in &done {
                println!("{:<18} {}  {}", r.outcome.label(), r.original, r.reason);
            }
            println!("{} dosya işlendi.", done.len());
        }
        ["kopyala", source, image] => {
            let state = imaging::create(&Source::open(source)?, Path::new(image), &|_, _| {}, &|| false)?;
            println!("Kopya tamam. Okunamayan alan: {}", human(state.bad_bytes()));
        }
        ["derin", source, target] => {
            let found = photorec::deep_scan(source, Path::new(target), &|_| {}, &|| false)?;
            for r in recover::assess_files(&found, Path::new(target), &|_, _| {}, &|| false)? {
                println!("{:<18} {}  {}", r.outcome.label(), r.original, r.reason);
            }
            println!("{} dosya bulundu.", found.len());
        }
        _ => return other(HELP),
    }
    Ok(())
}
