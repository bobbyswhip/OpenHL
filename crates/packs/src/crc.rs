// SPDX-License-Identifier: AGPL-3.0-or-later
//! The two CRC-32 variants the containers use, table-driven, built at compile time.

/// PNG / zlib CRC-32 (reflected, polynomial 0xEDB88320, init and final XOR 0xFFFFFFFF).
pub(crate) fn png(parts: &[&[u8]]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for p in parts {
        for &b in *p {
            c = PNG_TABLE[((c ^ u32::from(b)) & 0xFF) as usize] ^ (c >> 8);
        }
    }
    c ^ 0xFFFF_FFFF
}

/// Ogg CRC-32 (not reflected, polynomial 0x04C11DB7, init 0, no final XOR).
pub(crate) fn ogg(parts: &[&[u8]]) -> u32 {
    let mut c = 0u32;
    for p in parts {
        for &b in *p {
            c = (c << 8) ^ OGG_TABLE[(((c >> 24) as u8) ^ b) as usize];
        }
    }
    c
}

const PNG_TABLE: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut n = 0;
    while n < 256 {
        let mut c = n as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        t[n] = c;
        n += 1;
    }
    t
};

const OGG_TABLE: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut n = 0;
    while n < 256 {
        let mut c = (n as u32) << 24;
        let mut k = 0;
        while k < 8 {
            c = if c & 0x8000_0000 != 0 { (c << 1) ^ 0x04C1_1DB7 } else { c << 1 };
            k += 1;
        }
        t[n] = c;
        n += 1;
    }
    t
};

#[cfg(test)]
mod tests {
    #[test]
    fn known_values() {
        // The standard check value of CRC-32/ISO-HDLC and of CRC-32/OGG ("123456789").
        assert_eq!(super::png(&[b"123456789"]), 0xCBF4_3926);
        assert_eq!(super::ogg(&[b"123456789"]), 0x89A1_897F);
    }
}
