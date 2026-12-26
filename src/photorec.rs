//! Runs PhotoRec as a separate program for deep scans that need no file records.

use crate::disks::{CREATE_NO_WINDOW, check_destination};
use crate::error::{Result, other};
use crate::source::is_device;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn search(folder: &Path, depth: u32) -> Option<PathBuf> {
    let direct = folder.join("photorec_win.exe");
    if direct.is_file() {
        return Some(direct);
    }
    let folders = std::fs::read_dir(folder).ok()?.flatten().map(|e| e.path()).filter(|p| depth > 0 && p.is_dir());
    folders.into_iter().find_map(|p| search(&p, depth - 1))
}

pub fn tools_folder() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    // Next to the program, or in the project folder while developing.
    exe.ancestors().skip(1).take(5).map(|p| p.join("tools")).find(|p| p.is_dir()).unwrap_or_else(|| exe.with_file_name("tools"))
}

pub fn find() -> Option<PathBuf> {
    search(&tools_folder(), 3)
}

pub fn recovered_files(destination: &Path) -> Vec<PathBuf> {
    let list = |p: &Path| std::fs::read_dir(p).into_iter().flatten().flatten().map(|e| e.path()).collect::<Vec<_>>();
    let folders = list(destination).into_iter().filter(|p| p.is_dir() && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("derin.")));
    folders.flat_map(|f| list(&f)).filter(|p| p.is_file() && p.file_name().is_some_and(|n| n != "report.xml")).collect()
}

pub fn deep_scan(source: &str, destination: &Path, progress: &dyn Fn(u64), stopped: &dyn Fn() -> bool) -> Result<Vec<PathBuf>> {
    check_destination(source, destination)?;
    let Some(program) = find() else {
        return other(format!("PhotoRec bulunamadı. TestDisk/PhotoRec paketini şu klasöre açın: {}", tools_folder().display()));
    };
    let destination = std::path::absolute(destination)?;
    std::fs::create_dir_all(&destination)?;
    if !recovered_files(&destination).is_empty() {
        return other("Bu klasörde önceki bir derin taramanın sonuçları var, boş bir klasör seçin.");
    }
    let source = if is_device(source) { PathBuf::from(source) } else { std::path::absolute(source)? };
    let mut process = Command::new(program)
        .args(["/log", "/logname"])
        .arg(destination.join("photorec.log"))
        .arg("/d")
        .arg(destination.join("derin"))
        .arg("/cmd")
        .arg(source)
        .arg("partition_none,options,keep_corrupted_file,paranoid_bf,fileopt,everything,enable,wholespace,search")
        // PhotoRec asks for administrator rights on every start. Run it with the rights we
        // already have: an image needs none, and for a real disk we are elevated anyway.
        .env("__COMPAT_LAYER", "RunAsInvoker")
        .current_dir(&destination)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    let status = loop {
        if let Some(status) = process.try_wait()? {
            break Some(status);
        }
        if stopped() {
            let _ = process.kill();
            let _ = process.wait();
            break None;
        }
        progress(recovered_files(&destination).len() as u64);
        std::thread::sleep(std::time::Duration::from_millis(500));
    };
    if status.is_some_and(|s| !s.success()) {
        return other("PhotoRec hata verdi. Ayrıntı: photorec.log");
    }
    Ok(recovered_files(&destination))
}
