use std::fmt;

use rand::{Rng, RngCore, SeedableRng};
use rand_chacha::ChaCha8Rng;
use serde::{Deserialize, Serialize};

/// Verfügbare Testmuster (analog zu badblocks).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PatternType {
    /// 0x00 - Alle Bits 0
    Zero,
    /// 0xFF - Alle Bits 1
    One,
    /// 0xAA - Alternierende Bits (10101010)
    AltAa,
    /// 0x55 - Alternierende Bits (01010101)
    Alt55,
    /// Reproduzierbare Zufallsdaten (ChaCha8Rng mit Seed)
    Random,
}

/// Feste Reihenfolge aller Testmuster.
pub const PATTERN_SEQUENCE: [PatternType; 5] = [
    PatternType::Zero,
    PatternType::One,
    PatternType::AltAa,
    PatternType::Alt55,
    PatternType::Random,
];

/// Standard-Auswahl in der GUI (ohne Random für schnelleren Basis-Test).
pub const DEFAULT_GUI_PATTERNS: [PatternType; 4] = [
    PatternType::Zero,
    PatternType::One,
    PatternType::AltAa,
    PatternType::Alt55,
];

impl PatternType {
    /// Kurzer Code für JSON/CLI/Session (kompatibel mit Python-Version).
    pub fn as_code(self) -> &'static str {
        match self {
            PatternType::Zero => "00",
            PatternType::One => "FF",
            PatternType::AltAa => "AA",
            PatternType::Alt55 => "55",
            PatternType::Random => "RND",
        }
    }

    /// Lesbarer Anzeigename für GUI und Logs.
    pub fn display_name(self) -> &'static str {
        match self {
            PatternType::Zero => "0x00 (Null)",
            PatternType::One => "0xFF (Eins)",
            PatternType::AltAa => "0xAA (Alt-1)",
            PatternType::Alt55 => "0x55 (Alt-2)",
            PatternType::Random => "Random",
        }
    }

    /// Fester Byte-Wert für deterministische Muster, `None` für `Random`.
    pub fn fill_byte(self) -> Option<u8> {
        match self {
            PatternType::Zero => Some(0x00),
            PatternType::One => Some(0xFF),
            PatternType::AltAa => Some(0xAA),
            PatternType::Alt55 => Some(0x55),
            PatternType::Random => None,
        }
    }

    /// Parst einen Pattern-Code (case-insensitive, unterstützt auch `0x`-Präfix und Aliase).
    pub fn from_code(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "00" | "0x00" | "zero" => Some(PatternType::Zero),
            "ff" | "0xff" | "one" => Some(PatternType::One),
            "aa" | "0xaa" | "alt_aa" | "alt-aa" | "alt-1" => Some(PatternType::AltAa),
            "55" | "0x55" | "alt_55" | "alt-55" | "alt-2" => Some(PatternType::Alt55),
            "rnd" | "random" => Some(PatternType::Random),
            _ => None,
        }
    }

    /// Position in `PATTERN_SEQUENCE` (0..=4).
    pub fn sequence_index(self) -> usize {
        match self {
            PatternType::Zero => 0,
            PatternType::One => 1,
            PatternType::AltAa => 2,
            PatternType::Alt55 => 3,
            PatternType::Random => 4,
        }
    }
}

impl fmt::Display for PatternType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_code())
    }
}

/// Generator für Testmuster-Chunks mit reproduzierbarem Seed für `Random`.
#[derive(Debug, Clone)]
pub struct PatternGenerator {
    pattern_type: PatternType,
    seed: Option<u64>,
    rng: Option<ChaCha8Rng>,
}

impl PatternGenerator {
    /// Erstellt einen neuen Generator. Für `PatternType::Random` wird bei `seed = None`
    /// ein neuer zufälliger `u64`-Seed erzeugt.
    pub fn new(pattern_type: PatternType, seed: Option<u64>) -> Self {
        if pattern_type == PatternType::Random {
            let actual_seed = seed.unwrap_or_else(|| rand::thread_rng().gen());
            let rng = ChaCha8Rng::seed_from_u64(actual_seed);
            Self {
                pattern_type,
                seed: Some(actual_seed),
                rng: Some(rng),
            }
        } else {
            Self {
                pattern_type,
                seed: None,
                rng: None,
            }
        }
    }

    pub fn pattern_type(&self) -> PatternType {
        self.pattern_type
    }

    pub fn seed(&self) -> Option<u64> {
        self.seed
    }

    /// Füllt den übergebenen Buffer in-place ohne zusätzliche Allokation.
    pub fn fill_chunk(&mut self, buf: &mut [u8]) {
        if let Some(byte) = self.pattern_type.fill_byte() {
            buf.fill(byte);
        } else if let Some(rng) = self.rng.as_mut() {
            rng.fill_bytes(buf);
        }
    }

    /// Erzeugt einen neuen Chunk der angegebenen Größe.
    pub fn generate_chunk(&mut self, size: usize) -> Vec<u8> {
        let mut buf = vec![0u8; size];
        self.fill_chunk(&mut buf);
        buf
    }

    /// Setzt den Generator auf den Anfang zurück (re-initialisiert RNG mit gespeichertem Seed).
    pub fn reset(&mut self) {
        if self.pattern_type == PatternType::Random {
            if let Some(seed) = self.seed {
                self.rng = Some(ChaCha8Rng::seed_from_u64(seed));
            }
        }
    }

    /// Überspringt `bytes` Bytes im Ausgabestrom.
    ///
    /// Für `Random` nutzt `ChaCha8Rng::set_word_pos` O(1)-Springen für ganze 64-Byte-Blöcke
    /// (exakt äquivalent zum sequentiellen `fill_bytes` auf 64-Byte-Grenzen) und konsumiert
    /// eventuell verbleibende Bytes über einen kleinen Stack-Buffer.
    /// Für feste Bitmuster ist dies ein No-Op.
    pub fn skip_bytes(&mut self, bytes: u64) {
        if self.pattern_type != PatternType::Random || bytes == 0 {
            return;
        }
        let Some(rng) = self.rng.as_mut() else {
            return;
        };

        // ChaCha8Rng arbeitet in 32-bit-Words (4 Bytes); fill_bytes verwirft angebrochene
        // 4-Byte-Reste am Ende nicht über Blockgrenzen anders als set_word_pos bei Vielfachen von 4.
        // Wir springen nur dann per set_word_pos, wenn die aktuelle Word-Position ein Vielfaches
        // von 16 (64 Bytes) ist oder der Aufrufer direkt am Start/Chunk-Grenze steht.
        let full_words = bytes / 4;
        let remainder = (bytes % 4) as usize;
        if full_words > 0 {
            let current_pos = rng.get_word_pos();
            rng.set_word_pos(current_pos + full_words as u128);
        }
        if remainder > 0 {
            let mut tmp = [0u8; 4];
            rng.fill_bytes(&mut tmp[..remainder]);
        }
    }
}

/// Erkennt das Bitmuster eines gelesenen Byte-Samples (wie im Python `FileAnalyzer`).
pub fn detect_pattern_from_sample(sample: &[u8]) -> Option<PatternType> {
    if sample.is_empty() {
        return None;
    }

    if sample.iter().all(|&b| b == 0x00) {
        return Some(PatternType::Zero);
    }
    if sample.iter().all(|&b| b == 0xFF) {
        return Some(PatternType::One);
    }
    if sample.iter().all(|&b| b == 0xAA) {
        return Some(PatternType::AltAa);
    }
    if sample.iter().all(|&b| b == 0x55) {
        return Some(PatternType::Alt55);
    }

    // Heuristik: mehr als 10 verschiedene Byte-Werte => Random
    let mut seen = [false; 256];
    let mut unique = 0usize;
    for &b in sample {
        if !seen[b as usize] {
            seen[b as usize] = true;
            unique += 1;
            if unique > 10 {
                return Some(PatternType::Random);
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pattern_codes_roundtrip() {
        for p in PATTERN_SEQUENCE {
            assert_eq!(PatternType::from_code(p.as_code()), Some(p));
            assert_eq!(
                PatternType::from_code(&p.as_code().to_lowercase()),
                Some(p)
            );
        }
        assert_eq!(PatternType::from_code("0x00"), Some(PatternType::Zero));
        assert_eq!(PatternType::from_code("0xFF"), Some(PatternType::One));
        assert_eq!(PatternType::from_code("0xAA"), Some(PatternType::AltAa));
        assert_eq!(PatternType::from_code("0x55"), Some(PatternType::Alt55));
        assert_eq!(PatternType::from_code("random"), Some(PatternType::Random));
        assert_eq!(PatternType::from_code("invalid"), None);
    }

    #[test]
    fn test_fixed_patterns_generate_and_detect() {
        for p in [
            PatternType::Zero,
            PatternType::One,
            PatternType::AltAa,
            PatternType::Alt55,
        ] {
            let mut gen = PatternGenerator::new(p, None);
            let chunk = gen.generate_chunk(1024);
            let byte = p.fill_byte().unwrap();
            assert!(chunk.iter().all(|&b| b == byte));
            assert_eq!(detect_pattern_from_sample(&chunk), Some(p));
        }
    }

    #[test]
    fn test_random_reproducible_and_skip_bytes() {
        let seed = 42_u64;
        let chunk_size = 4096_usize;

        let mut seq = PatternGenerator::new(PatternType::Random, Some(seed));
        let c0 = seq.generate_chunk(chunk_size);
        let c1 = seq.generate_chunk(chunk_size);
        let c2 = seq.generate_chunk(chunk_size);

        // Reset reproduces exact same data
        seq.reset();
        assert_eq!(seq.generate_chunk(chunk_size), c0);

        // Detect random pattern
        assert_eq!(detect_pattern_from_sample(&c0[..1024]), Some(PatternType::Random));

        // skip_bytes matches sequential generation
        let mut skipped = PatternGenerator::new(PatternType::Random, Some(seed));
        skipped.skip_bytes((chunk_size * 2) as u64);
        assert_eq!(skipped.generate_chunk(chunk_size), c2);

        // Skipping one chunk matches c1
        let mut skipped1 = PatternGenerator::new(PatternType::Random, Some(seed));
        skipped1.skip_bytes(chunk_size as u64);
        assert_eq!(skipped1.generate_chunk(chunk_size), c1);

        // Non-block-aligned skip (64 + 12 = 76 bytes)
        let mut seq_small = PatternGenerator::new(PatternType::Random, Some(seed));
        let _ = seq_small.generate_chunk(76);
        let expected_tail = seq_small.generate_chunk(32);

        let mut skip_small = PatternGenerator::new(PatternType::Random, Some(seed));
        skip_small.skip_bytes(76);
        assert_eq!(skip_small.generate_chunk(32), expected_tail);
    }

    #[test]
    fn test_detect_unknown_sample() {
        assert_eq!(detect_pattern_from_sample(&[]), None);
        assert_eq!(detect_pattern_from_sample(&[0x12; 1024]), None);
    }
}
