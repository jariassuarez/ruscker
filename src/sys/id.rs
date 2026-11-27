use std::fs::File;
use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::domain::ports::IdGenerator;

/// Generates compact 12-hex-character node identifiers.
#[derive(Default)]
pub struct RandomIdGenerator {
    fallback_seq: AtomicU64,
}

impl RandomIdGenerator {
    pub fn new() -> Self {
        Self::default()
    }
}

impl IdGenerator for RandomIdGenerator {
    fn next_id(&self) -> String {
        let mut bytes = [0u8; 6];
        if let Ok(mut f) = File::open("/dev/urandom") {
            if f.read_exact(&mut bytes).is_ok() {
                return bytes.iter().map(|b| format!("{b:02x}")).collect();
            }
        }
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let seq = self.fallback_seq.fetch_add(1, Ordering::Relaxed);
        format!("{:012x}", (ts ^ seq) & 0x0000_ffff_ffff_ffff)
    }
}

#[cfg(test)]
mod tests {
    use super::RandomIdGenerator;
    use crate::domain::ports::IdGenerator;

    #[test]
    fn generates_distinct_12_hex_char_ids() {
        let gen = RandomIdGenerator::new();
        let a = gen.next_id();
        let b = gen.next_id();
        assert_eq!(a.len(), 12);
        assert_eq!(b.len(), 12);
        assert_ne!(a, b);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
    }
}
