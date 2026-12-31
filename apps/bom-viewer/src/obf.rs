//! Compile-time XOR byte obfuscation for internal storage identifiers so they do not sit verbatim in `.rdata`.

pub(crate) const fn encode<const N: usize>(input: &[u8], seed: u8) -> [u8; N] {
    let mut out = [0u8; N];
    let mut index = 0;
    while index < N {
        let mask = seed.wrapping_add((index as u8).wrapping_mul(37)).rotate_left(3) ^ 0x5A;
        out[index] = input[index] ^ mask;
        index += 1;
    }
    out
}

pub(crate) fn decode(encoded: &[u8], seed: u8) -> String {
    let seed = std::hint::black_box(seed);
    let encoded = std::hint::black_box(encoded);
    let mut bytes = Vec::with_capacity(encoded.len());
    for (index, &byte) in encoded.iter().enumerate() {
        let mask = seed.wrapping_add((index as u8).wrapping_mul(37)).rotate_left(3) ^ 0x5A;
        bytes.push(byte ^ mask);
    }
    String::from_utf8(bytes).unwrap_or_default()
}

macro_rules! obf_str {
    ($seed:expr, $literal:expr) => {{
        const RAW: &[u8] = $literal.as_bytes();
        const LEN: usize = RAW.len();
        static ENC: [u8; LEN] = crate::obf::encode::<LEN>(RAW, $seed);
        static CACHE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        CACHE.get_or_init(|| crate::obf::decode(&ENC, $seed)).as_str()
    }};
}

pub(crate) use obf_str;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoded_bytes_hide_plaintext_and_round_trip() {
        const TEXT: &str = "BomDesktop";
        const ENC: [u8; TEXT.len()] = encode::<{ TEXT.len() }>(TEXT.as_bytes(), 0x43);
        assert_ne!(&ENC, TEXT.as_bytes());
        assert_eq!(decode(&ENC, 0x43), TEXT);
        assert_eq!(obf_str!(0x71, "viewbooks"), "viewbooks");
    }
}
