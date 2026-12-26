//! Resumable disk copy: readable areas first, bad areas retried afterwards.

use crate::disks::check_destination;
use crate::error::{Error, Result, other};
use crate::source::Source;
use crate::windows;
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const CHUNK: u64 = 1024 * 1024;
const SAVE_EVERY: u64 = 64;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct State {
    pub source: String,
    pub size: u64,
    pub position: u64,
    pub retry: Vec<(u64, u64)>,
    pub bad: Vec<(u64, u64)>,
    #[serde(skip)]
    pub done: bool,
}

impl State {
    pub fn bad_bytes(&self) -> u64 {
        self.bad.iter().map(|b| b.1).sum()
    }
}

fn map_path(image: &Path) -> PathBuf {
    let mut name = image.as_os_str().to_owned();
    name.push(".map.json");
    name.into()
}

fn save(image: &Path, out: &mut File, state: &State) -> Result<()> {
    out.sync_data()?;
    let target = map_path(image);
    let temp = target.with_extension("tmp");
    let mut file = File::create(&temp)?;
    file.write_all(serde_json::to_string(state).map_err(|e| Error::Other(e.to_string()))?.as_bytes())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(temp, target)?;
    Ok(())
}

fn load(image: &Path, source: &Source) -> Result<State> {
    if image.exists() && map_path(image).exists() {
        let text = std::fs::read_to_string(map_path(image))?;
        let state: State = serde_json::from_str(&text).or_else(|_| other("Kopya bilgisi okunamadı."))?;
        if state.source != source.path || state.size != source.size {
            return other("Bu kopya başka bir diske ait, devam edilemez.");
        }
        return Ok(state);
    }
    if image.exists() {
        return other("Bu adda bir dosya zaten var.");
    }
    Ok(State { source: source.path.clone(), size: source.size, position: 0, retry: vec![], bad: vec![], done: false })
}

/// Copy the source. `State::done` is false when stopped early.
pub fn create(source: &Source, image: &Path, progress: &dyn Fn(u64, u64), stopped: &dyn Fn() -> bool) -> Result<State> {
    check_destination(&source.path, image)?;
    let mut state = load(image, source)?;
    let folder = std::path::absolute(image)?.parent().map(Path::to_path_buf).unwrap_or_default();
    if windows::free_space(&folder.to_string_lossy()).is_some_and(|free| free < source.size - state.position) {
        return other("Hedef diskte kopya için yeterli boş yer yok.");
    }
    let mut out = OpenOptions::new().write(true).create(true).truncate(false).open(image)?;
    let outcome = copy(source, image, &mut out, &mut state, progress, stopped);
    save(image, &mut out, &state)?;
    outcome?;
    Ok(state)
}

fn copy(source: &Source, image: &Path, out: &mut File, state: &mut State, progress: &dyn Fn(u64, u64),
        stopped: &dyn Fn() -> bool) -> Result<()> {
    let mut count = 0;
    while state.position < source.size {
        if stopped() {
            return Ok(());
        }
        let (offset, length) = (state.position, CHUNK.min(source.size - state.position));
        let data = match source.read_strict(offset, length as usize) {
            Ok(data) => data,
            Err(Error::Gone) => return Err(Error::Gone),
            Err(_) => {
                state.retry.push((offset, length));
                vec![0; length as usize]
            }
        };
        out.seek(SeekFrom::Start(offset))?;
        out.write_all(&data)?;
        state.position += length;
        count += 1;
        if count % SAVE_EVERY == 0 {
            save(image, out, state)?;
        }
        progress(state.position, source.size);
    }
    while let Some(&(offset, length)) = state.retry.first() {
        if stopped() {
            return Ok(());
        }
        let mut bad = Vec::new();
        for at in (offset..offset + length).step_by(source.sector as usize) {
            let size = source.sector.min(offset + length - at);
            match source.read_strict(at, size as usize) {
                Ok(data) => {
                    out.seek(SeekFrom::Start(at))?;
                    out.write_all(&data)?;
                }
                Err(Error::Gone) => return Err(Error::Gone),
                Err(_) => bad.push((at, size)),
            }
        }
        for (at, size) in bad {
            match state.bad.last_mut() {
                Some(last) if last.0 + last.1 == at => last.1 += size,
                _ => state.bad.push((at, size)),
            }
        }
        state.retry.remove(0);
        save(image, out, state)?;
    }
    state.done = true;
    Ok(())
}
