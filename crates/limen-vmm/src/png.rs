//! A minimal RGB PNG encoder used to capture presented frames for validation.
//!
//! Presentation captures are a debugging and regression-testing facility, so
//! the encoder only needs to be correct and dependency-free; it reuses the
//! `flate2` zlib implementation the VMM already links for kernel images.

use anyhow::{Context, Result};
use flate2::{Compression, Crc, write::ZlibEncoder};
use std::io::Write;

const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
const COLOR_TYPE_RGB: u8 = 2;

fn chunk(output: &mut Vec<u8>, kind: [u8; 4], payload: &[u8]) -> Result<()> {
    let length = u32::try_from(payload.len()).context("PNG chunk exceeds 4 GiB")?;
    output.extend_from_slice(&length.to_be_bytes());
    output.extend_from_slice(&kind);
    output.extend_from_slice(payload);
    let mut crc = Crc::new();
    crc.update(&kind);
    crc.update(payload);
    output.extend_from_slice(&crc.sum().to_be_bytes());
    Ok(())
}

/// Encodes tightly packed 8-bit BGRA pixels as an opaque RGB PNG.
///
/// Scanout surfaces frequently carry an undefined or zero alpha channel, so
/// the alpha is dropped rather than baked into a transparent image that would
/// be indistinguishable from a black frame.
pub(crate) fn encode_bgra_as_rgb(width: u32, height: u32, bgra: &[u8]) -> Result<Vec<u8>> {
    let pixels = usize::try_from(width)
        .ok()
        .and_then(|width| width.checked_mul(usize::try_from(height).ok()?))
        .context("PNG dimensions overflow")?;
    if width == 0 || height == 0 {
        anyhow::bail!("cannot encode an empty PNG");
    }
    if bgra.len() < pixels * 4 {
        anyhow::bail!("BGRA buffer is shorter than {width}x{height}");
    }

    let row_bytes = usize::try_from(width).expect("validated width") * 3;
    let mut raw = Vec::with_capacity((row_bytes + 1) * usize::try_from(height).expect("height"));
    for row in bgra.chunks_exact(usize::try_from(width).expect("validated width") * 4) {
        raw.push(0); // filter type: none
        for pixel in row.as_chunks::<4>().0 {
            raw.push(pixel[2]);
            raw.push(pixel[1]);
            raw.push(pixel[0]);
        }
    }

    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder
        .write_all(&raw)
        .context("could not deflate PNG image data")?;
    let deflated = encoder.finish().context("could not finish PNG deflate")?;

    let mut header = Vec::with_capacity(13);
    header.extend_from_slice(&width.to_be_bytes());
    header.extend_from_slice(&height.to_be_bytes());
    header.extend_from_slice(&[8, COLOR_TYPE_RGB, 0, 0, 0]);

    let mut png = Vec::with_capacity(deflated.len() + 64);
    png.extend_from_slice(&SIGNATURE);
    chunk(&mut png, *b"IHDR", &header)?;
    chunk(&mut png, *b"IDAT", &deflated)?;
    chunk(&mut png, *b"IEND", &[])?;
    Ok(png)
}
