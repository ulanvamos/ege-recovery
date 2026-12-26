//! Disk listing and the "never write to the source disk" check.

use crate::error::{Error, Result, other};
use crate::source::is_device;
use crate::windows;
use serde::Deserialize;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const LIST: &str = r#"
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$media = @{}
Get-PhysicalDisk -ErrorAction SilentlyContinue | ForEach-Object { $media["$($_.DeviceId)"] = "$($_.MediaType)" }
$parts = @(Get-Partition -ErrorAction SilentlyContinue)
$disks = @(Get-Disk | ForEach-Object {
  $n = $_.Number
  [pscustomobject]@{ number = $n; name = "$($_.FriendlyName)"; size = [long]$_.Size; bus = "$($_.BusType)"
    health = "$($_.HealthStatus)"; media = "$($media["$n"])"
    letters = @($parts | Where-Object { $_.DiskNumber -eq $n -and $_.DriveLetter } | ForEach-Object { "$($_.DriveLetter)" }) }
})
ConvertTo-Json -InputObject $disks -Depth 4 -Compress
"#;

#[derive(Debug, Clone, Deserialize)]
pub struct Disk {
    pub number: u32,
    pub name: String,
    pub size: u64,
    pub bus: String,
    pub health: String,
    pub media: String,
    pub letters: Vec<String>,
}

impl Disk {
    pub fn path(&self) -> String {
        format!(r"\\.\PhysicalDrive{}", self.number)
    }
    pub fn is_ssd(&self) -> bool {
        self.media == "SSD" || self.bus == "NVMe"
    }
}

pub fn list() -> Result<Vec<Disk>> {
    let done = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", LIST])
        .creation_flags(CREATE_NO_WINDOW)
        .output()?;
    let text = String::from_utf8_lossy(&done.stdout);
    serde_json::from_str(text.trim_start_matches('\u{feff}').trim()).or_else(|_| other("Diskler listelenemedi."))
}

fn source_disks(source: &str) -> Result<Vec<u32>> {
    let name = source.trim_start_matches(r"\\.\").to_ascii_lowercase();
    match name.strip_prefix("physicaldrive").and_then(|n| n.parse().ok()) {
        Some(number) => Ok(vec![number]),
        None => windows::volume_disks(source.trim_end_matches('\\')),
    }
}

fn existing_parent(path: &Path) -> Result<PathBuf> {
    let full = std::path::absolute(path)?;
    let found = full.ancestors().find(|p| p.exists()).ok_or_else(|| Error::Other("Hedef bulunamadı.".into()))?;
    // Resolves junctions and links, which may lead to another disk.
    Ok(found.canonicalize()?)
}

/// Refuse a destination on the source disk. Unknown counts as unsafe.
pub fn check_destination(source: &str, destination: &Path) -> Result<()> {
    if !is_device(source) {
        let same = matches!((Path::new(source).canonicalize(), destination.canonicalize()), (Ok(a), Ok(b)) if a == b);
        return if same { Err(Error::UnsafeDestination("Hedef, kaynağın kendisi olamaz.".into())) } else { Ok(()) };
    }
    let disks = source_disks(source).and_then(|s| {
        let folder = existing_parent(destination)?;
        Ok((s, windows::folder_disks(&folder.to_string_lossy())?))
    });
    match disks {
        Ok((from, to)) if from.iter().any(|d| to.contains(d)) => Err(Error::UnsafeDestination(
            "Hedef klasör taranan diskin üzerinde. Silinen dosyaların üzerine yazmamak için başka bir disk seçin.".into(),
        )),
        Ok(_) => Ok(()),
        Err(e) => Err(Error::UnsafeDestination(format!("Hedefin hangi diskte olduğu anlaşılamadı: {e}"))),
    }
}
