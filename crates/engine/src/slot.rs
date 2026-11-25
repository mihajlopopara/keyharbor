//! Redis Cluster key -> hash slot mapping, computed over the original key bytes.
//! Spec: https://redis.io/docs/latest/operate/oss_and_stack/reference/cluster-spec/

pub const SLOT_COUNT: u16 = 16384;

/// CRC16-CCITT (XMODEM), as used by Redis Cluster.
pub fn crc16(data: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// Returns the part of the key that is hashed: the content of the first `{...}`
/// if it is non-empty, otherwise the whole key.
pub fn hash_tag(key: &[u8]) -> &[u8] {
    if let Some(open) = key.iter().position(|&b| b == b'{') {
        if let Some(len) = key[open + 1..].iter().position(|&b| b == b'}') {
            if len > 0 {
                return &key[open + 1..open + 1 + len];
            }
        }
    }
    key
}

pub fn key_slot(key: &[u8]) -> u16 {
    crc16(hash_tag(key)) % SLOT_COUNT
}

/// Checks whether all keys map to one slot. Returns the shared slot, or the
/// first conflicting pair so the UI can explain a CROSSSLOT rejection up-front.
pub fn common_slot<'a>(keys: impl IntoIterator<Item = &'a [u8]>) -> Result<Option<u16>, (u16, u16)> {
    let mut first: Option<u16> = None;
    for k in keys {
        let s = key_slot(k);
        match first {
            None => first = Some(s),
            Some(f) if f != s => return Err((f, s)),
            _ => {}
        }
    }
    Ok(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc16_reference_vector() {
        // Reference value from the Redis Cluster specification.
        assert_eq!(crc16(b"123456789"), 0x31C3);
    }

    #[test]
    fn known_slots() {
        // Values cross-checked with `CLUSTER KEYSLOT`.
        assert_eq!(key_slot(b"foo"), 12182);
        assert_eq!(key_slot(b"bar"), 5061);
        assert_eq!(key_slot(b""), 0);
    }

    #[test]
    fn hash_tags_follow_spec_rules() {
        assert_eq!(hash_tag(b"{user1000}.following"), b"user1000");
        assert_eq!(key_slot(b"{user1000}.following"), key_slot(b"{user1000}.followers"));
        // Empty first tag -> whole key is hashed.
        assert_eq!(hash_tag(b"foo{}{bar}"), b"foo{}{bar}");
        // Only the first '{' and the first following '}' count.
        assert_eq!(hash_tag(b"foo{{bar}}zap"), b"{bar");
        assert_eq!(hash_tag(b"foo{bar}{zap}"), b"bar");
        // Unterminated tag -> whole key.
        assert_eq!(hash_tag(b"foo{bar"), b"foo{bar");
    }

    #[test]
    fn binary_keys_hash_raw_bytes() {
        let k = [0xffu8, b'{', 0x00, 0x01, b'}', 0x80];
        assert_eq!(hash_tag(&k), &[0x00, 0x01]);
        assert!(key_slot(&k) < SLOT_COUNT);
    }

    #[test]
    fn common_slot_detects_crossslot() {
        let same: [&[u8]; 2] = [b"{a}1", b"{a}2"];
        assert!(common_slot(same).unwrap().is_some());
        let diff: [&[u8]; 2] = [b"foo", b"bar"];
        assert_eq!(common_slot(diff), Err((12182, 5061)));
        assert_eq!(common_slot(std::iter::empty()), Ok(None));
    }
}
