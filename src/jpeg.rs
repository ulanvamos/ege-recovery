//! Walks through the compressed data of a JPEG block by block without building the picture.
//!
//! Ordinary decoders are lenient: when a cluster of another photo lands inside a file they
//! often show a shifted picture and report no error. Here every block has to be there, the
//! data has to end exactly after the last block, and brightness has to stay in range.

#[derive(Default, Clone)]
struct Huffman {
    /// Per code length: first code, first index, number of codes.
    lengths: [(u32, u32, u32); 17],
    symbols: Vec<u8>,
}

#[derive(Default, Clone, Copy)]
struct Component {
    id: u8,
    h: u32,
    v: u32,
    quant: usize,
}

struct Bits<'a> {
    data: &'a [u8],
    at: usize,
    hold: u32,
    count: u32,
}

impl Bits<'_> {
    fn bit(&mut self) -> Option<u32> {
        if self.count == 0 {
            let byte = *self.data.get(self.at)?;
            if byte == 0xFF {
                if *self.data.get(self.at + 1)? != 0 {
                    return None; // a marker where picture data is still missing
                }
                self.at += 1;
            }
            self.at += 1;
            (self.hold, self.count) = (byte as u32, 8);
        }
        self.count -= 1;
        Some(self.hold >> self.count & 1)
    }

    fn value(&mut self, size: u32) -> Option<i32> {
        let mut value = 0i32;
        for _ in 0..size {
            value = value << 1 | self.bit()? as i32;
        }
        Some(if size > 0 && value < 1 << (size - 1) { value - (1 << size) + 1 } else { value })
    }

    fn symbol(&mut self, table: &Huffman) -> Option<u8> {
        let mut code = 0;
        for &(first, index, count) in &table.lengths[1..] {
            code = code << 1 | self.bit()?;
            if code >= first && code - first < count {
                return table.symbols.get((index + code - first) as usize).copied();
            }
        }
        None
    }

    /// Move to the next marker, which must follow immediately.
    fn marker(&mut self) -> Option<u8> {
        self.count = 0;
        while self.data.get(self.at) == Some(&0xFF) && self.data.get(self.at + 1) == Some(&0xFF) {
            self.at += 1;
        }
        if self.data.get(self.at) != Some(&0xFF) {
            return None;
        }
        self.data.get(self.at + 1).copied()
    }
}

fn huffman(data: &[u8]) -> Option<Huffman> {
    let mut table = Huffman::default();
    let (mut code, mut index) = (0u32, 0u32);
    for (slot, &count) in table.lengths[1..].iter_mut().zip(data.get(..16)?) {
        let count = count as u32;
        *slot = (code, index, count);
        code = (code + count) << 1;
        index += count;
    }
    table.symbols = data.get(16..16 + index as usize)?.to_vec();
    Some(table)
}

/// Some(true): every block is present. Some(false): damaged. None: a kind of JPEG that this
/// check does not cover (progressive, arithmetic, lossless).
pub fn complete(data: &[u8]) -> Option<bool> {
    let (mut dc, mut ac) = (vec![Huffman::default(); 4], vec![Huffman::default(); 4]);
    let (mut quant, mut components) = ([1i32; 4], Vec::<Component>::new());
    let (mut width, mut height, mut restart, mut scans) = (0u32, 0u32, 0u32, 0);
    let mut at = 2;
    loop {
        while data.get(at) == Some(&0xFF) && data.get(at + 1) == Some(&0xFF) {
            at += 1;
        }
        let (Some(&0xFF), Some(&marker)) = (data.get(at), data.get(at + 1)) else { return Some(false) };
        if marker == 0xD9 {
            return Some(scans > 0);
        }
        let Some(length) = data.get(at + 2..at + 4).map(|b| u16::from_be_bytes([b[0], b[1]]) as usize) else { return Some(false) };
        let Some(body) = data.get(at + 4..at + 2 + length.max(2)) else { return Some(false) };
        at += 2 + length;
        match marker {
            0xC0 | 0xC1 => {
                if body.len() < 6 || body[0] != 8 || body.len() < 6 + body[5] as usize * 3 {
                    return None;
                }
                height = u16::from_be_bytes([body[1], body[2]]) as u32;
                width = u16::from_be_bytes([body[3], body[4]]) as u32;
                components = body[6..].as_chunks::<3>().0.iter().take(body[5] as usize)
                    .map(|c| Component { id: c[0], h: (c[1] >> 4) as u32, v: (c[1] & 15) as u32, quant: (c[2] & 3) as usize })
                    .collect();
                if width == 0 || height == 0 || components.iter().any(|c| !(1..=4).contains(&c.h) || !(1..=4).contains(&c.v)) {
                    return None;
                }
            }
            0xC2..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => return None,
            0xC4 => {
                let mut rest = body;
                while rest.len() > 17 {
                    let Some(table) = huffman(&rest[1..]) else { return Some(false) };
                    let used = 17 + table.symbols.len();
                    (if rest[0] >> 4 == 0 { &mut dc } else { &mut ac })[(rest[0] & 3) as usize] = table;
                    rest = &rest[used..];
                }
            }
            0xDB => {
                let mut rest = body;
                while rest.len() >= 65 {
                    let wide = rest[0] >> 4 != 0;
                    quant[(rest[0] & 3) as usize] = if wide { u16::from_be_bytes([rest[1], rest[2]]) as i32 } else { rest[1] as i32 };
                    rest = &rest[(if wide { 129 } else { 65 }).min(rest.len())..];
                }
            }
            0xDD if body.len() >= 2 => restart = u16::from_be_bytes([body[0], body[1]]) as u32,
            0xDA => {
                let count = body.first().copied().unwrap_or(0) as usize;
                let mut parts = Vec::new();
                for spec in body.get(1..1 + count * 2).unwrap_or(&[]).as_chunks::<2>().0 {
                    let Some(c) = components.iter().find(|c| c.id == spec[0]) else { return Some(false) };
                    parts.push((*c, (spec[1] >> 4 & 3) as usize, (spec[1] & 3) as usize));
                }
                if parts.is_empty() {
                    return Some(false);
                }
                let mut bits = Bits { data, at, hold: 0, count: 0 };
                if scan(&mut bits, &components, &parts, (&dc, &ac), &quant, (width, height), restart).is_none() {
                    return Some(false);
                }
                at = bits.at;
                scans += 1;
            }
            _ => {}
        }
    }
}

type Part = (Component, usize, usize);

fn scan(bits: &mut Bits, all: &[Component], parts: &[Part], tables: (&[Huffman], &[Huffman]), quant: &[i32; 4],
        size: (u32, u32), restart: u32) -> Option<()> {
    let (h, v) = (all.iter().map(|c| c.h).max()?, all.iter().map(|c| c.v).max()?);
    let units = if let [(only, ..)] = parts {
        // A single component is stored without padding blocks.
        (size.0 * only.h).div_ceil(h * 8) as u64 * (size.1 * only.v).div_ceil(v * 8) as u64
    } else {
        size.0.div_ceil(h * 8) as u64 * size.1.div_ceil(v * 8) as u64
    };
    let mut level = [0i32; 4];
    for unit in 0..units {
        if restart > 0 && unit > 0 && unit % restart as u64 == 0 {
            let expected = 0xD0 + ((unit / restart as u64 - 1) % 8) as u8;
            if bits.marker()? != expected {
                return None;
            }
            bits.at += 2;
            level = [0; 4];
        }
        for (i, (c, dc, ac)) in parts.iter().enumerate() {
            let blocks = if parts.len() == 1 { 1 } else { c.h * c.v };
            for _ in 0..blocks {
                let size = bits.symbol(&tables.0[*dc])? as u32;
                if size > 11 {
                    return None;
                }
                let slot = level.get_mut(i)?;
                *slot += bits.value(size)?;
                let step = quant[c.quant];
                // An 8 bit picture cannot be brighter than white or darker than black.
                if (*slot * step).abs() > 1040 + 2 * step {
                    return None;
                }
                let mut k = 1;
                while k < 64 {
                    let symbol = bits.symbol(&tables.1[*ac])?;
                    let (run, size) = ((symbol >> 4) as u32, (symbol & 15) as u32);
                    if size == 0 {
                        if run < 15 {
                            break;
                        }
                        k += 16;
                        continue;
                    }
                    k += run + 1;
                    if k > 64 || size > 10 {
                        return None;
                    }
                    bits.value(size)?;
                }
            }
        }
    }
    bits.marker().map(|_| ())
}
