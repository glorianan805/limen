use crate::{ApiTranslator, GraphicsBackend};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CacheState {
    Cold,
    Warm,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MeasurementRun {
    pub schema_version: u32,
    pub run_id: String,
    /// Canonical resolved launch configuration. Cold and warm measurements may
    /// share it because cache state is a measured condition, not a graphics
    /// configuration change. Older results predate this identity.
    #[serde(default)]
    pub configuration_id: Option<String>,
    pub profile_id: String,
    pub runtime_bundle: String,
    pub backend: GraphicsBackend,
    /// The translator actually requested for this measurement, when the
    /// launcher/runtime can report it. Older results remain valid without it.
    #[serde(default)]
    pub translator: Option<ApiTranslator>,
    pub cache_state: CacheState,
    pub frame_times_ms: Vec<f64>,
    #[serde(default)]
    pub render_times_ms: Vec<f64>,
    #[serde(default)]
    pub presentation_latencies_ms: Vec<f64>,
    #[serde(default)]
    pub present_call_times_ms: Vec<f64>,
    #[serde(default)]
    pub resource_samples: Vec<ResourceSample>,
    #[serde(default)]
    pub failures: Vec<RunFailure>,
    #[serde(default)]
    pub execution_architectures: BTreeMap<String, String>,
    #[serde(default)]
    pub dropped_frames: u64,
    #[serde(default)]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceSample {
    pub offset_ms: f64,
    pub vmm_cpu_percent: f64,
    pub renderer_cpu_percent: f64,
    pub resident_memory_bytes: u64,
    #[serde(default)]
    pub memory_available_percent: Option<f64>,
    #[serde(default)]
    pub package_power_watts: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunFailure {
    pub stage: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MeasurementSummary {
    pub run_id: String,
    pub sample_count: usize,
    pub duration_seconds: f64,
    pub average_fps: f64,
    pub one_percent_low_fps: f64,
    pub p50_frame_ms: f64,
    pub p95_frame_ms: f64,
    pub p99_frame_ms: f64,
    pub p50_render_ms: Option<f64>,
    pub p95_render_ms: Option<f64>,
    pub p50_presentation_latency_ms: Option<f64>,
    pub p95_presentation_latency_ms: Option<f64>,
    pub p50_present_call_ms: Option<f64>,
    pub p95_present_call_ms: Option<f64>,
    pub average_host_cpu_percent: Option<f64>,
    pub peak_resident_memory_bytes: Option<u64>,
    pub average_package_power_watts: Option<f64>,
    pub long_frames_over_50_ms: usize,
    pub dropped_frames: u64,
    pub failure_count: usize,
}

#[derive(Debug, Error, PartialEq)]
pub enum MeasurementError {
    #[error("measurement schema {0} is unsupported; expected 1")]
    UnsupportedSchema(u32),
    #[error("measurement contains no frame times")]
    NoFrames,
    #[error("measurement contains more than {0} frame times")]
    TooManyFrames(u32),
    #[error("render sample count {render} does not match frame sample count {frames}")]
    MismatchedRenderCount { frames: usize, render: usize },
    #[error("present-call sample count {present} does not match frame sample count {frames}")]
    MismatchedPresentCallCount { frames: usize, present: usize },
    #[error("frame time at index {index} must be finite and greater than zero; observed {value}")]
    InvalidFrameTime { index: usize, value: f64 },
    #[error(
        "{field} sample at index {index} must be finite and greater than zero; observed {value}"
    )]
    InvalidPositiveSample {
        field: &'static str,
        index: usize,
        value: f64,
    },
    #[error("{field} sample at index {index} must be finite and non-negative; observed {value}")]
    InvalidNonnegativeSample {
        field: &'static str,
        index: usize,
        value: f64,
    },
    #[error("resource sample {index} contains invalid {field} value {value}")]
    InvalidResourceSample {
        index: usize,
        field: &'static str,
        value: f64,
    },
}

impl MeasurementRun {
    /// Validates and summarizes the raw frame-time samples in this run.
    ///
    /// # Errors
    ///
    /// Returns an error for an unsupported schema, an empty or impractically
    /// large capture, or a frame time that is non-finite or not positive.
    pub fn summarize(&self) -> Result<MeasurementSummary, MeasurementError> {
        let sample_count = validate_measurement_run(self)?;
        let mut sorted = self.frame_times_ms.clone();
        sorted.sort_by(f64::total_cmp);

        let total_ms = sorted.iter().sum::<f64>();
        let mean_ms = total_ms / f64::from(sample_count);
        let slow_count = sorted.len().div_ceil(100);
        let slow_count_u32 =
            u32::try_from(slow_count).map_err(|_| MeasurementError::TooManyFrames(u32::MAX))?;
        let slow_mean_ms =
            sorted.iter().rev().take(slow_count).sum::<f64>() / f64::from(slow_count_u32);
        let (average_host_cpu_percent, peak_resident_memory_bytes, average_package_power_watts) =
            summarize_resources(&self.resource_samples)?;

        Ok(MeasurementSummary {
            run_id: self.run_id.clone(),
            sample_count: sorted.len(),
            duration_seconds: total_ms / 1_000.0,
            average_fps: 1_000.0 / mean_ms,
            one_percent_low_fps: 1_000.0 / slow_mean_ms,
            p50_frame_ms: percentile(&sorted, 50),
            p95_frame_ms: percentile(&sorted, 95),
            p99_frame_ms: percentile(&sorted, 99),
            p50_render_ms: optional_percentile(&self.render_times_ms, 50),
            p95_render_ms: optional_percentile(&self.render_times_ms, 95),
            p50_presentation_latency_ms: optional_percentile(&self.presentation_latencies_ms, 50),
            p95_presentation_latency_ms: optional_percentile(&self.presentation_latencies_ms, 95),
            p50_present_call_ms: optional_percentile(&self.present_call_times_ms, 50),
            p95_present_call_ms: optional_percentile(&self.present_call_times_ms, 95),
            average_host_cpu_percent,
            peak_resident_memory_bytes,
            average_package_power_watts,
            long_frames_over_50_ms: sorted.iter().filter(|value| **value > 50.0).count(),
            dropped_frames: self.dropped_frames,
            failure_count: self.failures.len(),
        })
    }
}

fn validate_measurement_run(run: &MeasurementRun) -> Result<u32, MeasurementError> {
    if run.schema_version != 1 {
        return Err(MeasurementError::UnsupportedSchema(run.schema_version));
    }
    if run.frame_times_ms.is_empty() {
        return Err(MeasurementError::NoFrames);
    }
    let sample_count = u32::try_from(run.frame_times_ms.len())
        .map_err(|_| MeasurementError::TooManyFrames(u32::MAX))?;
    for (index, value) in run.frame_times_ms.iter().copied().enumerate() {
        if !value.is_finite() || value <= 0.0 {
            return Err(MeasurementError::InvalidFrameTime { index, value });
        }
    }

    validate_positive_samples("render time", &run.render_times_ms)?;
    if !run.render_times_ms.is_empty() && run.render_times_ms.len() != run.frame_times_ms.len() {
        return Err(MeasurementError::MismatchedRenderCount {
            frames: run.frame_times_ms.len(),
            render: run.render_times_ms.len(),
        });
    }
    validate_positive_samples("presentation latency", &run.presentation_latencies_ms)?;
    validate_nonnegative_samples("present call time", &run.present_call_times_ms)?;
    if !run.present_call_times_ms.is_empty()
        && run.present_call_times_ms.len() != run.frame_times_ms.len()
    {
        return Err(MeasurementError::MismatchedPresentCallCount {
            frames: run.frame_times_ms.len(),
            present: run.present_call_times_ms.len(),
        });
    }

    for (index, sample) in run.resource_samples.iter().enumerate() {
        validate_resource_sample(index, sample)?;
    }
    Ok(sample_count)
}

fn validate_resource_sample(index: usize, sample: &ResourceSample) -> Result<(), MeasurementError> {
    validate_nonnegative(index, "offset_ms", sample.offset_ms)?;
    validate_nonnegative(index, "vmm_cpu_percent", sample.vmm_cpu_percent)?;
    validate_nonnegative(index, "renderer_cpu_percent", sample.renderer_cpu_percent)?;
    if let Some(value) = sample.memory_available_percent {
        validate_nonnegative(index, "memory_available_percent", value)?;
        if value > 100.0 {
            return Err(MeasurementError::InvalidResourceSample {
                index,
                field: "memory_available_percent",
                value,
            });
        }
    }
    if let Some(value) = sample.package_power_watts {
        validate_nonnegative(index, "package_power_watts", value)?;
    }
    Ok(())
}

type ResourceSummary = (Option<f64>, Option<u64>, Option<f64>);

fn summarize_resources(samples: &[ResourceSample]) -> Result<ResourceSummary, MeasurementError> {
    if samples.is_empty() {
        return Ok((None, None, None));
    }
    let sample_count = f64::from(
        u32::try_from(samples.len()).map_err(|_| MeasurementError::TooManyFrames(u32::MAX))?,
    );
    let average_host_cpu_percent = samples
        .iter()
        .map(|sample| sample.vmm_cpu_percent + sample.renderer_cpu_percent)
        .sum::<f64>()
        / sample_count;
    let peak_resident_memory_bytes = samples
        .iter()
        .map(|sample| sample.resident_memory_bytes)
        .max();

    let power_samples = samples
        .iter()
        .filter_map(|sample| sample.package_power_watts)
        .collect::<Vec<_>>();
    let average_package_power_watts = if power_samples.is_empty() {
        None
    } else {
        let power_count = f64::from(
            u32::try_from(power_samples.len())
                .map_err(|_| MeasurementError::TooManyFrames(u32::MAX))?,
        );
        Some(power_samples.iter().sum::<f64>() / power_count)
    };

    Ok((
        Some(average_host_cpu_percent),
        peak_resident_memory_bytes,
        average_package_power_watts,
    ))
}

fn validate_positive_samples(field: &'static str, samples: &[f64]) -> Result<(), MeasurementError> {
    for (index, value) in samples.iter().copied().enumerate() {
        if !value.is_finite() || value <= 0.0 {
            return Err(MeasurementError::InvalidPositiveSample {
                field,
                index,
                value,
            });
        }
    }
    Ok(())
}

fn validate_nonnegative_samples(
    field: &'static str,
    samples: &[f64],
) -> Result<(), MeasurementError> {
    for (index, value) in samples.iter().copied().enumerate() {
        if !value.is_finite() || value < 0.0 {
            return Err(MeasurementError::InvalidNonnegativeSample {
                field,
                index,
                value,
            });
        }
    }
    Ok(())
}

fn validate_nonnegative(
    index: usize,
    field: &'static str,
    value: f64,
) -> Result<(), MeasurementError> {
    if !value.is_finite() || value < 0.0 {
        return Err(MeasurementError::InvalidResourceSample {
            index,
            field,
            value,
        });
    }
    Ok(())
}

fn optional_percentile(samples: &[f64], percentage: usize) -> Option<f64> {
    if samples.is_empty() {
        return None;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    Some(percentile(&sorted, percentage))
}

fn percentile(sorted: &[f64], percentage: usize) -> f64 {
    let rank =
        (sorted.len() / 100) * percentage + ((sorted.len() % 100) * percentage).div_ceil(100);
    sorted[rank.saturating_sub(1).min(sorted.len() - 1)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarizes_known_frame_times() {
        let mut frames = vec![10.0; 99];
        frames.push(100.0);
        let run = MeasurementRun {
            schema_version: 1,
            run_id: "run-1".to_owned(),
            configuration_id: Some("sha256-test".to_owned()),
            profile_id: "game".to_owned(),
            runtime_bundle: "bundle".to_owned(),
            backend: GraphicsBackend::NeptuneDxmt,
            translator: Some(ApiTranslator::Dxmt),
            cache_state: CacheState::Warm,
            frame_times_ms: frames,
            render_times_ms: vec![4.0; 100],
            presentation_latencies_ms: vec![2.0, 3.0],
            present_call_times_ms: vec![8.0; 100],
            resource_samples: vec![ResourceSample {
                offset_ms: 1_000.0,
                vmm_cpu_percent: 150.0,
                renderer_cpu_percent: 50.0,
                resident_memory_bytes: 1_000,
                memory_available_percent: Some(75.0),
                package_power_watts: Some(20.0),
            }],
            failures: Vec::new(),
            execution_architectures: BTreeMap::new(),
            dropped_frames: 2,
            notes: Vec::new(),
        };

        let summary = run.summarize().unwrap();
        assert!((summary.average_fps - 91.743).abs() < 0.001);
        assert!((summary.one_percent_low_fps - 10.0).abs() < f64::EPSILON);
        assert!((summary.p99_frame_ms - 10.0).abs() < f64::EPSILON);
        assert_eq!(summary.p50_render_ms, Some(4.0));
        assert_eq!(summary.p95_presentation_latency_ms, Some(3.0));
        assert_eq!(summary.p50_present_call_ms, Some(8.0));
        assert_eq!(summary.p95_present_call_ms, Some(8.0));
        assert_eq!(summary.average_host_cpu_percent, Some(200.0));
        assert_eq!(summary.peak_resident_memory_bytes, Some(1_000));
        assert_eq!(summary.average_package_power_watts, Some(20.0));
        assert_eq!(summary.long_frames_over_50_ms, 1);
    }

    #[test]
    fn old_measurements_without_a_translator_still_deserialize() {
        let source = r#"
            {
              "schema_version": 1,
              "run_id": "old-run",
              "profile_id": "old-profile",
              "runtime_bundle": "old-bundle",
              "backend": "venus-molten-vk",
              "cache_state": "cold",
              "frame_times_ms": [16.0]
            }
        "#;
        let run: MeasurementRun = serde_json::from_str(source).unwrap();
        assert_eq!(run.translator, None);
        assert_eq!(run.configuration_id, None);
        assert_eq!(run.backend, GraphicsBackend::VenusMoltenVk);
    }
}
