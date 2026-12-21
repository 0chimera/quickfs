//! QuickFS: send files of any size straight to another device.
//!
//! See `PROTOCOL.md` for what goes over the wire.

pub mod client;
pub mod config;
pub mod discovery;
pub mod id;
pub mod internet;
pub mod letters;
pub mod model;
pub mod receive;
pub mod send;
pub mod server;
pub mod wire;

pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Result<T> = std::result::Result<T, Error>;

/// TCP port a device listens on unless its config says otherwise.
pub const DEFAULT_PORT: u16 = 47820;

/// `1536` -> `1.5 KB`.
pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 7] = ["B", "KB", "MB", "GB", "TB", "PB", "EB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    match unit {
        0 => format!("{bytes} B"),
        _ if value < 10.0 => format!("{value:.1} {}", UNITS[unit]),
        _ => format!("{value:.0} {}", UNITS[unit]),
    }
}

/// Names and paths come from other devices, so strip anything that could
/// drive a terminal, break a one-line label or make text read backwards.
pub fn printable(text: &str) -> String {
    let reorders = |c| matches!(c, '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    text.chars().filter(|c| !c.is_control() && !reorders(*c)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_readable() {
        assert_eq!(human_bytes(0), "0 B");
        assert_eq!(human_bytes(999), "999 B");
        assert_eq!(human_bytes(1536), "1.5 KB");
        assert_eq!(human_bytes(1023 * 1024), "1.0 MB");
        assert_eq!(human_bytes(u64::MAX), "16 EB");
    }

    #[test]
    fn control_characters_are_dropped() {
        assert_eq!(printable("a\x1b[31mb\nc"), "a[31mbc");
        assert_eq!(printable("a\u{202e}cba"), "acba");
    }
}
