//! Privacy rules for shared shader data, applied before any explicit upload.
//! Findings report a rule only; never copy the matching bytes into a log.
use anyhow::{Result, ensure};
use std::io::Read;

/// # Errors
/// Fails closed on an unsupported host, malformed rule, private text or I/O.
pub fn scan(mut source: impl Read) -> Result<()> {
    #[cfg(not(target_os = "macos"))]
    {
        let _ = &mut source;
        anyhow::bail!("shader hygiene unavailable on this host");
    }
    #[cfg(target_os = "macos")]
    {
        use objc2_foundation::{
            NSMatchingOptions, NSRange, NSRegularExpression, NSRegularExpressionOptions, NSString,
        };
        let rules: std::collections::BTreeMap<String, String> =
            serde_json::from_str(include_str!("../../../config/share-privacy-rules.json"))?;
        let patterns = rules
            .into_iter()
            .map(|(name, pattern)| {
                let regex = NSRegularExpression::regularExpressionWithPattern_options_error(
                    &NSString::from_str(&pattern),
                    NSRegularExpressionOptions::empty(),
                )
                .map_err(|_| anyhow::anyhow!("invalid shader hygiene rule"))?;
                Ok((name, regex))
            })
            .collect::<Result<Vec<_>>>()?;
        let personal = std::env::var("USER")
            .ok()
            .filter(|v| v.len() >= 3 && v != "limen");
        let mut tail = Vec::new();
        let mut block = vec![0u8; 256 * 1024];
        let mut total = 0usize;
        loop {
            let count = source.read(&mut block)?;
            if count == 0 {
                break;
            }
            total += count;
            ensure!(total <= 64 * 1024 * 1024, "shader share too large");
            tail.extend_from_slice(&block[..count]);
            let mut views = vec![String::from_utf8_lossy(&tail).into_owned()];
            for offset in [0, 1] {
                for big in [false, true] {
                    let units = tail[offset.min(tail.len())..]
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|c| {
                            if big {
                                u16::from_be_bytes([c[0], c[1]])
                            } else {
                                u16::from_le_bytes([c[0], c[1]])
                            }
                        })
                        .collect::<Vec<_>>();
                    views.push(String::from_utf16_lossy(&units));
                }
            }
            for view in views {
                if let Some(personal) = &personal {
                    ensure!(
                        !view.to_lowercase().contains(&personal.to_lowercase()),
                        "shader hygiene: personal identifier"
                    );
                }
                let string = NSString::from_str(&view);
                for (name, pattern) in &patterns {
                    ensure!(
                        pattern.numberOfMatchesInString_options_range(
                            &string,
                            NSMatchingOptions::empty(),
                            NSRange::new(0, string.length())
                        ) == 0,
                        "shader hygiene: {name}"
                    );
                }
            }
            if tail.len() > 8192 {
                tail.drain(..tail.len() - 8192);
            }
        }
        Ok(())
    }
}
#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    #[test]
    fn shares_use_public_rules_in_utf8_and_both_utf16_orders() {
        scan(b"shader harmless payload".as_slice()).unwrap();
        for text in [
            concat!("/Us", "ers/private-account/shader"),
            concat!("-----BEGIN PRIVATE", " KEY-----"),
            concat!("http://192.", "168.1.4/shaders"),
            "password = \"abcdefghijklmnopqrstuvwxyz\"",
        ] {
            assert!(scan(text.as_bytes()).is_err());
            for big in [true, false] {
                let bytes = text
                    .encode_utf16()
                    .flat_map(|c| {
                        if big {
                            c.to_be_bytes()
                        } else {
                            c.to_le_bytes()
                        }
                    })
                    .collect::<Vec<_>>();
                assert!(scan(bytes.as_slice()).is_err());
            }
        }
    }
}
