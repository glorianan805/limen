//! EDID 1.4 plus `DisplayID` 1.3 timings for the virtual connector.
//!
//! Detailed timings use fixed blanking (160 horizontal, 40 vertical pixels).
//! `DisplayID` avoids the base EDID's 4095-pixel/655.35 MHz limits on Retina
//! outputs. The selected rate is first and preferred; no physical Mac panel
//! capability is inferred from these virtual modes.

const RATES: [u16; 3] = [30, 60, 120];
const STANDARD_SIZES: &[(u32, u32)] = &[
    (640, 480),
    (800, 600),
    (848, 480),
    (1024, 768),
    (1280, 720),
    (1280, 768),
    (1280, 800),
    (1280, 960),
    (1280, 1024),
    (1360, 768),
    (1366, 768),
    (1400, 1050),
    (1440, 900),
    (1600, 900),
    (1600, 1200),
    (1680, 1050),
    (1792, 1344),
    (1856, 1392),
    (1920, 1080),
    (1920, 1200),
    (1920, 1440),
    (2048, 1152),
    (2560, 1440),
    (2560, 1600),
    (3840, 2160),
    (4096, 2160),
];

fn checksum(bytes: &mut [u8]) {
    let last = bytes.len() - 1;
    bytes[last] = bytes[..last]
        .iter()
        .fold(0u8, |sum, x| sum.wrapping_add(*x))
        .wrapping_neg();
}

fn clock(width: u32, height: u32, hz: u16) -> u32 {
    u32::try_from((u64::from(width + 160) * u64::from(height + 40) * u64::from(hz) + 5000) / 10_000)
        .expect("bounded virtual display clock")
}

pub(super) fn build(width: u32, height: u32, preferred_hz: u16) -> Vec<u8> {
    let mut modes = vec![(width, height, preferred_hz)];
    for hz in RATES {
        if hz != preferred_hz {
            modes.push((width, height, hz));
        }
    }
    for &(w, h) in STANDARD_SIZES {
        if (w, h) != (width, height) {
            modes.push((w, h, 60));
        }
    }
    let mut edid = vec![0u8; 128];
    edid[..8].copy_from_slice(&[0, 255, 255, 255, 255, 255, 255, 0]);
    edid[8..10].copy_from_slice(&0x312du16.to_be_bytes()); // LIM
    edid[10] = 1;
    edid[16] = 1;
    edid[17] = 36; // 2026
    edid[18] = 1;
    edid[19] = 4;
    edid[20] = 0x80; // digital, unspecified interface/depth
    edid[23] = 120; // gamma 2.2
    edid[24] = 0x06; // sRGB, preferred detailed timing
    // sRGB chromaticities, encoded per EDID 1.4.
    edid[25..35].copy_from_slice(&[0xee, 0x91, 0xa3, 0x54, 0x4c, 0x99, 0x26, 0x0f, 0x50, 0x54]);
    edid[35] = 0x21; // 640x480, 800x600 @60
    edid[36] = 0x08; // 1024x768 @60
    edid[38..54].fill(1); // unused standard timing pairs
    for (index, &(w, h, hz)) in modes.iter().take(3).enumerate() {
        let d = &mut edid[54 + index * 18..72 + index * 18];
        let pixel_clock = clock(w, h, hz);
        if width > 4095
            || height > 4095
            || clock(width, height, preferred_hz) > 65535
            || pixel_clock > 65535
        {
            d[3] = 0x10; // DisplayID carries this timing without truncation
            continue;
        }
        d[..2].copy_from_slice(&u16::try_from(pixel_clock).unwrap().to_le_bytes());
        d[2] = w.to_le_bytes()[0];
        d[3] = 160;
        d[4] = u8::try_from((w >> 8) << 4).unwrap();
        d[5] = h.to_le_bytes()[0];
        d[6] = 40;
        d[7] = u8::try_from((h >> 8) << 4).unwrap();
        d[8] = 48;
        d[9] = 32;
        d[10] = 0x35;
        d[17] = 0x1a; // separate +H/-V
    }
    edid[108..126].copy_from_slice(&[
        0, 0, 0, 0xfc, 0, b'L', b'i', b'm', b'e', b'n', b' ', b'D', b'i', b's', b'p', b'l', b'a',
        b'y',
    ]);
    // Five 20-byte timings per extension, each with both an inner DisplayID
    // checksum and the mandatory outer 128-byte EDID checksum.
    for (block_index, group) in modes.chunks(5).enumerate() {
        let mut block = [0u8; 128];
        let payload = 3 + group.len() * 20;
        block[..8].copy_from_slice(&[
            0x70,
            0x13,
            u8::try_from(payload).unwrap(),
            3,
            0,
            3,
            0,
            u8::try_from(group.len() * 20).unwrap(),
        ]);
        for (index, &(w, h, hz)) in group.iter().enumerate() {
            let t = &mut block[8 + index * 20..28 + index * 20];
            // Type I encodes the clock in 10 kHz units minus one.
            t[..3].copy_from_slice(&(clock(w, h, hz) - 1).to_le_bytes()[..3]);
            t[3] = if block_index == 0 && index == 0 {
                0x88
            } else {
                0x08
            };
            for (offset, value) in [
                (4, w - 1),
                (6, 159),
                (8, 0x002f | 0x8000),
                (10, 31),
                (12, h - 1),
                (14, 39),
                (16, 2),
                (18, 4),
            ] {
                t[offset..offset + 2].copy_from_slice(&u16::try_from(value).unwrap().to_le_bytes());
            }
        }
        checksum(&mut block[1..payload + 6]);
        checksum(&mut block);
        edid.extend_from_slice(&block);
    }
    edid[126] = u8::try_from(edid.len() / 128 - 1).unwrap();
    checksum(&mut edid[..128]);
    edid
}

#[cfg(test)]
mod tests {
    use super::*;

    // Parse on-wire fields independently of the writer, including clocks,
    // blanking, preferred flags and every block's checksum.
    #[test]
    fn timings_round_trip_at_all_rates_and_retina_sizes() {
        for (w, h) in [
            (1280, 720),
            (1920, 1080),
            (3024, 1700),
            (4096, 2160),
            (16384, 16384),
        ] {
            for preferred in RATES {
                let edid = build(w, h, preferred);
                assert_eq!(&edid[..8], &[0, 255, 255, 255, 255, 255, 255, 0]);
                assert_eq!(usize::from(edid[126]) + 1, edid.len() / 128);
                assert!(edid.len() <= 1024);
                let mut rates = Vec::new();
                for block in edid.as_chunks::<128>().0 {
                    assert_eq!(block.iter().fold(0u8, |s, x| s.wrapping_add(*x)), 0);
                    if block[0] != 0x70 {
                        continue;
                    }
                    assert_eq!(
                        block[1..usize::from(block[2]) + 6]
                            .iter()
                            .fold(0u8, |s, x| s.wrapping_add(*x)),
                        0
                    );
                    for t in block[8..8 + usize::from(block[7])].as_chunks::<20>().0 {
                        let read = |i| u32::from(u16::from_le_bytes([t[i], t[i + 1]])) + 1;
                        let (width, height) = (read(4), read(12));
                        let pixel_clock =
                            f64::from(u32::from_le_bytes([t[0], t[1], t[2], 0]) + 1) * 10_000.0;
                        let hz = pixel_clock / f64::from((width + read(6)) * (height + read(14)));
                        if (width, height) == (w, h) {
                            rates.push(
                                RATES
                                    .into_iter()
                                    .find(|rate| (hz - f64::from(*rate)).abs() < 0.02)
                                    .unwrap(),
                            );
                            assert!((hz - hz.round()).abs() < 0.02);
                            assert_eq!(t[3] & 0x80 != 0, rates.len() == 1);
                        }
                    }
                }
                assert_eq!(rates[0], preferred);
                rates.sort_unstable();
                assert_eq!(rates, RATES);
            }
        }
    }
}
