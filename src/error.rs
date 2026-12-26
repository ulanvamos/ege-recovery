use std::fmt;

#[derive(Debug)]
pub enum Error {
    /// The device was unplugged or stopped responding.
    Gone,
    /// The requested area could not be read.
    Unreadable(u64),
    /// The destination could harm the files that are to be recovered.
    UnsafeDestination(String),
    Io(std::io::Error),
    Other(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::Gone => write!(f, "Disk bağlantısı koptu."),
            Error::Unreadable(at) => write!(f, "{at} konumu okunamadı."),
            Error::UnsafeDestination(text) | Error::Other(text) => write!(f, "{text}"),
            Error::Io(e) => match e.kind() {
                std::io::ErrorKind::StorageFull => write!(f, "Hedef diskte yer kalmadı."),
                std::io::ErrorKind::NotFound => write!(f, "Dosya veya klasör bulunamadı."),
                std::io::ErrorKind::PermissionDenied => write!(f, "Erişim izni yok."),
                _ => write!(f, "{e}"),
            },
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

pub fn other<T>(text: impl Into<String>) -> Result<T> {
    Err(Error::Other(text.into()))
}
