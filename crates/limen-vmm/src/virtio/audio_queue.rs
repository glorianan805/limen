#![allow(unsafe_code)]

use std::{ffi::c_void, ptr::NonNull};

use anyhow::{Context, Result, bail};

use super::sound::{AudioFormat, AudioReceipt, AudioSink};
use crate::audio_deadline::{OutputDeadline, StallChange};

unsafe extern "C" {
    fn limen_audio_output_new(sample_rate: u32, channels: u32, bits_per_sample: u32)
    -> *mut c_void;
    fn limen_audio_output_write(
        output: *mut c_void,
        bytes: *const u8,
        length: usize,
        timeout_ms: u32,
        accepted: *mut usize,
    ) -> i32;
    fn limen_audio_output_free(output: *mut c_void);
    fn limen_audio_output_completed_bytes(output: *mut c_void) -> u64;
}

/// Safe Rust owner for the tiny `AudioToolbox` C bridge. The bridge owns the
/// callback/buffer lifetime; the virtio-snd device only supplies interleaved
/// signed PCM periods. Writes wait for native buffers only within
/// [`OutputDeadline`]'s bound, so a stalled callback drops audio instead of
/// stalling the VMM coordinator.
pub(super) struct CoreAudioSink {
    output: Option<NonNull<c_void>>,
    format: Option<AudioFormat>,
    deadline: OutputDeadline,
    bytes: u64,
    hash: u64,
    /// Set after the host output fails (device unplugged, coreaudiod
    /// restart, no output device). Sound stops, but completions keep a
    /// wall-clock pace so the guest keeps running.
    degraded: Option<SilentClock>,
}

#[derive(Clone, Copy)]
struct SilentClock {
    since: std::time::Instant,
    base: u64,
    bytes_per_second: u64,
}

impl Default for CoreAudioSink {
    fn default() -> Self {
        Self {
            output: None,
            format: None,
            deadline: OutputDeadline::default(),
            bytes: 0,
            hash: 0xcbf2_9ce4_8422_2325,
            degraded: None,
        }
    }
}

impl AudioSink for CoreAudioSink {
    fn completed_bytes(&self) -> u64 {
        if let Some(clock) = self.degraded {
            let elapsed = clock.since.elapsed().as_secs_f64();
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                clippy::cast_precision_loss
            )]
            let paced = clock.base + (elapsed * clock.bytes_per_second as f64) as u64;
            return paced.min(self.bytes);
        }
        self.deadline.completed(self.native_completed_bytes())
    }

    fn write(&mut self, format: AudioFormat, pcm: &[u8]) -> Result<()> {
        if pcm.is_empty() {
            return Ok(());
        }
        if self.degraded.is_none()
            && let Err(error) = self.write_native(format, pcm)
        {
            // An audio problem must never end the session (2026-11-16 audit:
            // a rejected AudioQueue buffer exited the VMM and quarantined the
            // disk). Continue silently until Limen restarts.
            eprintln!("LIMEN_AUDIO_OUTPUT_FAILED:{error:#}; continuing without sound");
            let base = self.deadline.completed(self.native_completed_bytes());
            let bytes_per_second = u64::from(format.sample_rate)
                * u64::from(format.channels)
                * u64::from(format.bits_per_sample).div_ceil(8);
            self.degraded = Some(SilentClock {
                since: std::time::Instant::now(),
                base,
                bytes_per_second: bytes_per_second.max(1),
            });
        } else if self.degraded.is_none() {
            return Ok(());
        }
        // Silent path: count the bytes so completions advance with time.
        self.bytes = self
            .bytes
            .checked_add(u64::try_from(pcm.len())?)
            .context("audio byte count overflow")?;
        Ok(())
    }

    fn flush(&mut self) -> Result<AudioReceipt> {
        Ok(AudioReceipt {
            bytes: self.bytes,
            fnv1a64: self.hash,
        })
    }
}

impl CoreAudioSink {
    fn write_native(&mut self, format: AudioFormat, pcm: &[u8]) -> Result<()> {
        if let Some(current) = self.format {
            if current != format {
                bail!("virtio-snd changed host PCM format while playback was active");
            }
        } else {
            let raw = unsafe {
                limen_audio_output_new(
                    format.sample_rate,
                    u32::from(format.channels),
                    u32::from(format.bits_per_sample),
                )
            };
            self.output = Some(
                NonNull::new(raw)
                    .context("AudioToolbox could not create Limen's default output queue")?,
            );
            self.format = Some(format);
        }
        let output = self.output.context("Limen audio output disappeared")?;
        let native_completed = self.native_completed_bytes();
        let timeout = self.deadline.timeout(native_completed);
        let timeout_ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX);
        let mut accepted = 0_usize;
        let status = unsafe {
            limen_audio_output_write(
                output.as_ptr(),
                pcm.as_ptr(),
                pcm.len(),
                timeout_ms,
                &raw mut accepted,
            )
        };
        if status != 0 {
            bail!("AudioToolbox output queue rejected PCM data with status {status}");
        }
        match self.deadline.finish(native_completed, pcm.len(), accepted) {
            Some(StallChange::Started) => eprintln!(
                "audio output stopped consuming within {} ms; dropping guest audio until it recovers",
                timeout.as_millis()
            ),
            Some(StallChange::Recovered) => eprintln!(
                "audio output recovered; {} guest audio bytes were dropped in total",
                self.deadline.dropped()
            ),
            None => {}
        }
        self.bytes = self
            .bytes
            .checked_add(u64::try_from(pcm.len())?)
            .context("audio byte count overflow")?;
        for byte in pcm {
            self.hash ^= u64::from(*byte);
            self.hash = self.hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        Ok(())
    }

    fn native_completed_bytes(&self) -> u64 {
        self.output.map_or(0, |output| {
            // The bridge reads the callback counter under its own mutex.
            unsafe { limen_audio_output_completed_bytes(output.as_ptr()) }
        })
    }
}

impl Drop for CoreAudioSink {
    fn drop(&mut self) {
        if let Some(output) = self.output.take() {
            unsafe { limen_audio_output_free(output.as_ptr()) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_output_keeps_audio_time_without_running_ahead() {
        let mut sink = CoreAudioSink::default();
        sink.bytes = 5_000;
        sink.degraded = Some(SilentClock {
            since: std::time::Instant::now()
                .checked_sub(std::time::Duration::from_secs(1))
                .unwrap(),
            base: 0,
            bytes_per_second: 1_000,
        });
        // Completions follow wall-clock time at the stream's byte rate...
        let paced = sink.completed_bytes();
        assert!((1_000..1_200).contains(&paced), "{paced}");
        // ...and never get ahead of what the guest actually queued.
        sink.bytes = 500;
        assert_eq!(sink.completed_bytes(), 500);
        // Writes keep counting bytes instead of failing.
        let format = AudioFormat {
            sample_rate: 48_000,
            channels: 2,
            bits_per_sample: 16,
        };
        sink.write(format, &[0; 64]).unwrap();
        assert_eq!(sink.bytes, 564);
    }

    #[test]
    #[ignore = "requires a macOS output device; writes silence only"]
    fn native_queue_completes_repeated_silent_buffers_after_idle() {
        let mut sink = CoreAudioSink::default();
        let format = AudioFormat {
            channels: 2,
            sample_rate: 48_000,
            bits_per_sample: 16,
        };
        for cycle in 1..=3_u64 {
            sink.write(format, &[0; 16 * 1024]).unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
            while sink.completed_bytes() < cycle * 16 * 1024 {
                assert!(
                    std::time::Instant::now() < deadline,
                    "native callback stopped on cycle {cycle}"
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    }
}
