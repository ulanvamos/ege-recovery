//! A tiny stand-in for MinGW's dlltool, which needs a full C toolchain to run.
//!
//! rustc calls it to turn a list of functions (.def) into an import library. This version
//! writes the short import format, which rust-lld understands. Only for local builds with
//! the windows-gnu toolchain; GitHub builds use MSVC and do not need it.

use std::{env, fs, process};

fn main() {
    let args: Vec<String> = env::args().collect();
    let value = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned();
    let (Some(def), Some(dll), Some(out)) = (value("-d"), value("-D"), value("-l")) else {
        eprintln!("usage: dlltool -d list.def -D name.dll -l output.lib");
        process::exit(1);
    };
    let text = fs::read_to_string(&def).expect("cannot read definition file");
    let mut members = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("EXPORTS") && !l.starts_with("LIBRARY")) {
        let mut words = line.split_whitespace();
        let name = words.next().unwrap().trim_matches('"');
        let ordinal = words.find_map(|w| w.strip_prefix('@')).and_then(|n| n.parse::<u16>().ok());
        assert!(!line.contains("=="), "renamed imports are not supported: {line}");
        members.push((name.to_string(), import(name, &dll, ordinal)));
    }

    // Symbol index: two names per function, all pointing at its member.
    let names: Vec<String> = members.iter().flat_map(|(n, _)| [n.clone(), format!("__imp_{n}")]).collect();
    let strings: usize = names.iter().map(|n| n.len() + 1).sum();
    let index = 4 + names.len() * 4 + strings;
    let mut at = 8 + 60 + index.next_multiple_of(2);
    let mut table = (names.len() as u32).to_be_bytes().to_vec();
    for (_, data) in &members {
        (0..2).for_each(|_| table.extend((at as u32).to_be_bytes()));
        at += 60 + data.len().next_multiple_of(2);
    }
    names.iter().for_each(|n| table.extend([n.as_bytes(), b"\0"].concat()));

    let mut archive = b"!<arch>\n".to_vec();
    append(&mut archive, "/", &table);
    members.iter().for_each(|(_, data)| append(&mut archive, "import.o/", data));
    fs::write(&out, archive).expect("cannot write import library");
}

fn import(name: &str, dll: &str, ordinal: Option<u16>) -> Vec<u8> {
    let strings = [name.as_bytes(), b"\0", dll.as_bytes(), b"\0"].concat();
    let mut data = Vec::new();
    for field in [0u16, 0xFFFF, 0, 0x8664, 0, 0] {
        data.extend(field.to_le_bytes());
    }
    data.extend((strings.len() as u32).to_le_bytes());
    data.extend(ordinal.unwrap_or(0).to_le_bytes());
    data.extend((if ordinal.is_some() { 0u16 } else { 1 << 2 }).to_le_bytes()); // by ordinal or by name
    data.extend(strings);
    data
}

fn append(archive: &mut Vec<u8>, name: &str, data: &[u8]) {
    archive.extend(format!("{name:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`\n", 0, 0, 0, "100644", data.len()).into_bytes());
    archive.extend(data);
    if data.len() % 2 == 1 {
        archive.push(b'\n');
    }
}
