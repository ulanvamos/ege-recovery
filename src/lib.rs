//! Ege Recovery: silinmiş dosyaları kurtaran motor.

pub mod disks;
pub mod error;
pub mod fs;
pub mod imaging;
pub mod jpeg;
pub mod media;
pub mod photorec;
pub mod recover;
pub mod salvage;
pub mod source;
pub mod validate;
pub mod windows;

pub fn human(size: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let step = (0..4).find(|&i| size >> (10 * (i + 1)) == 0).unwrap_or(4);
    if step == 0 { format!("{size} B") } else { format!("{:.1} {}", size as f64 / (1u64 << (10 * step)) as f64, UNITS[step]) }
}

/// "27.12.2026 14:05", empty for unknown dates.
pub fn local_date(seconds: i64) -> String {
    if seconds <= 0 {
        return String::new();
    }
    let (days, rest) = (seconds.div_euclid(86400) + 719_468, seconds.rem_euclid(86400));
    let era = days.div_euclid(146_097);
    let of_era = days.rem_euclid(146_097);
    let year = (of_era - of_era / 1460 + of_era / 36524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year + year / 4 - year / 100);
    let shifted = (5 * of_year + 2) / 153;
    let (day, month) = (of_year - (153 * shifted + 2) / 5 + 1, if shifted < 10 { shifted + 3 } else { shifted - 9 });
    let year = year + era * 400 + (month <= 2) as i64;
    format!("{day:02}.{month:02}.{year} {:02}:{:02}", rest / 3600, rest / 60 % 60)
}

#[cfg(test)]
mod tests {
    #[test]
    fn dates_and_sizes_are_readable() {
        assert_eq!(super::local_date(1_798_380_300), "27.12.2026 14:05");
        assert_eq!(super::local_date(951_782_400), "29.02.2000 00:00");
        assert_eq!(super::local_date(super::fs::dos_time((46 << 9) | (12 << 5) | 27, (14 << 11) | (5 << 5))), "27.12.2026 14:05");
        assert_eq!(super::human(1536), "1.5 KB");
    }
}
