//! Host renderer observations; these never change guest Vulkan results.
use serde::{Deserialize, Serialize};

pub const PIPELINE_EVENT_PREFIX: &str = "LIMEN_PIPELINE_EVENT:";
pub const RENDERER_ACTIVITY_PREFIX: &str = "LIMEN_RENDERER_ACTIVITY:";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PipelineEvent {
    pub context: u32,
    pub worker: u32,
    pub operation: u64,
    pub count: u32,
    pub begin: bool,
    pub host_ns: u64,
    pub result: i32,
    #[serde(default)]
    pub thread: Option<u64>,
    #[serde(default)]
    pub ring: Option<u64>,
    #[serde(default)]
    pub timestamp_ns: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CompilerPath {
    Msc,
    Msl,
    MetaMsl,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CompilerReason {
    None,
    Worker,
    TransformFeedback,
    Unsupported,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShaderCompileEvent {
    pub worker: u32,
    pub thread: u64,
    pub path: CompilerPath,
    pub stages: u32,
    pub reason: CompilerReason,
    #[serde(default)]
    pub future: Option<u64>,
}

impl ShaderCompileEvent {
    #[must_use]
    pub fn from_log_line(line: &str) -> Option<Self> {
        let (_, payload) = line.split_once("LIMEN_SHADER_COMPILE:")?;
        let mut event: Self = serde_json::from_str(payload).ok()?;
        event.future = event.future.filter(|id| *id != 0);
        (event.worker > 0 && event.thread > 0 && event.stages > 0).then_some(event)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PipelineFuturePhase {
    Enqueue,
    Begin,
    End,
    Wait,
    Ready,
    FirstSkip,
    Discard,
    Retire,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PipelineFutureEvent {
    pub worker: u32,
    pub id: u64,
    pub creator_thread: u64,
    pub thread: u64,
    pub phase: PipelineFuturePhase,
    pub count: u32,
    pub result: i32,
    pub elapsed_ns: u64,
    pub timestamp_ns: u64,
    #[serde(default, rename = "use", skip_serializing_if = "Option::is_none")]
    pub usage: Option<PipelineUse>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PipelineWaitReason {
    Ready,
    Compute,
    Meta,
    OcclusionPrecise,
    OcclusionBoolean,
    PipelineStatistics,
    Xfb,
    BoundedTimeout,
    SkipDisabled,
    TargetNotRepeated,
    SkipPending,
    OtherCaller,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PipelineUse {
    pub reason: PipelineWaitReason,
    pub command_buffer: u64,
    pub recording: u64,
    pub draw: u64,
    /// Meta, precise occlusion, boolean occlusion, statistics, XFB bits.
    pub queries: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PipelineWaitCounts {
    pub count: u64,
    pub total_ns: u64,
    pub max_ns: u64,
    pub over_50_ms: u64,
    pub over_100_ms: u64,
}

impl PipelineFutureEvent {
    #[must_use]
    pub fn from_log_line(line: &str) -> Option<Self> {
        let (_, payload) = line.split_once("LIMEN_PIPELINE_FUTURE:")?;
        let event: Self = serde_json::from_str(payload).ok()?;
        (event.worker > 0
            && event.id > 0
            && event.creator_thread > 0
            && event.thread > 0
            && event.count > 0)
            .then_some(event)
    }
}

/// Stage selections, including cache hits. These are not compiler invocations.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompileCounts {
    pub msc: u64,
    pub msl: u64,
    pub meta_msl: u64,
    pub failed: u64,
    pub worker_fallback: u64,
    pub transform_feedback_fallback: u64,
    pub unsupported_fallback: u64,
    pub other_fallback: u64,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub first_use_waits: std::collections::BTreeMap<PipelineWaitReason, PipelineWaitCounts>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub first_uses_ready: u64,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // Serde skip hooks require a reference.
fn is_zero(value: &u64) -> bool {
    *value == 0
}

impl CompileCounts {
    pub fn add_delta(&mut self, current: &Self, previous: &Self) {
        macro_rules! add {
            ($($field:ident),+) => { $(self.$field = self.$field.saturating_add(current.$field.saturating_sub(previous.$field));)+ };
        }
        add!(
            msc,
            msl,
            meta_msl,
            failed,
            worker_fallback,
            transform_feedback_fallback,
            unsupported_fallback,
            other_fallback
        );
        self.first_uses_ready = self.first_uses_ready.saturating_add(
            current
                .first_uses_ready
                .saturating_sub(previous.first_uses_ready),
        );
        for (reason, current) in &current.first_use_waits {
            let old = previous
                .first_use_waits
                .get(reason)
                .cloned()
                .unwrap_or_default();
            let total = self.first_use_waits.entry(*reason).or_default();
            total.count = total
                .count
                .saturating_add(current.count.saturating_sub(old.count));
            total.total_ns = total
                .total_ns
                .saturating_add(current.total_ns.saturating_sub(old.total_ns));
            total.max_ns = total.max_ns.max(current.max_ns);
            total.over_50_ms = total
                .over_50_ms
                .saturating_add(current.over_50_ms.saturating_sub(old.over_50_ms));
            total.over_100_ms = total
                .over_100_ms
                .saturating_add(current.over_100_ms.saturating_sub(old.over_100_ms));
        }
    }

    pub fn observe_first_use(&mut self, event: PipelineFutureEvent) {
        if event.phase == PipelineFuturePhase::Ready {
            self.first_uses_ready = self.first_uses_ready.saturating_add(1);
        } else if event.phase == PipelineFuturePhase::Wait {
            let reason = event
                .usage
                .map_or(PipelineWaitReason::Unknown, |usage| usage.reason);
            let value = self.first_use_waits.entry(reason).or_default();
            value.count = value.count.saturating_add(1);
            value.total_ns = value.total_ns.saturating_add(event.elapsed_ns);
            value.max_ns = value.max_ns.max(event.elapsed_ns);
            value.over_50_ms = value
                .over_50_ms
                .saturating_add(u64::from(event.elapsed_ns > 50_000_000));
            value.over_100_ms = value
                .over_100_ms
                .saturating_add(u64::from(event.elapsed_ns > 100_000_000));
        }
    }

    pub fn observe(&mut self, event: ShaderCompileEvent) {
        let n = u64::from(event.stages);
        let count = match event.path {
            CompilerPath::Msc => &mut self.msc,
            CompilerPath::Msl => &mut self.msl,
            CompilerPath::MetaMsl => &mut self.meta_msl,
            CompilerPath::Failed => &mut self.failed,
        };
        *count = count.saturating_add(n);
        let reason = match event.reason {
            CompilerReason::None => return,
            CompilerReason::Worker => &mut self.worker_fallback,
            CompilerReason::TransformFeedback => &mut self.transform_feedback_fallback,
            CompilerReason::Unsupported => &mut self.unsupported_fallback,
            CompilerReason::Other => &mut self.other_fallback,
        };
        *reason = reason.saturating_add(n);
    }
}

impl PipelineEvent {
    #[must_use]
    pub fn from_log_line(line: &str) -> Option<Self> {
        let (_, payload) = line.split_once(PIPELINE_EVENT_PREFIX)?;
        let event: Self = serde_json::from_str(payload).ok()?;
        (event.context > 0 && event.worker > 0 && event.operation > 0).then_some(event)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RendererActivityKind {
    Created,
    Destroyed,
    Waiting,
    Resumed,
    Frame,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RendererActivity {
    pub context: u32,
    pub kind: RendererActivityKind,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub ring: u8,
    #[serde(default)]
    pub fence: u64,
    #[serde(default)]
    pub command: u32,
}

impl RendererActivity {
    #[must_use]
    pub fn from_log_line(line: &str) -> Option<Self> {
        let (_, payload) = line.split_once(RENDERER_ACTIVITY_PREFIX)?;
        let event: Self = serde_json::from_str(payload).ok()?;
        (event.name.len() <= 512 && !event.name.chars().any(char::is_control)).then_some(event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_use_reasons_round_trip_and_history_deltas_do_not_recount() {
        let line = "LIMEN_PIPELINE_FUTURE:".to_owned()
            + &serde_json::json!({
                "worker":42,"id":7,"creator_thread":1,"thread":1,
                "phase":"wait","count":2,"result":0,"elapsed_ns":120_000_000,
                "timestamp_ns":200_000_000,
                "use":{"reason":"occlusion-precise","command_buffer":123,
                       "recording":9,"draw":2,"queries":10}
            })
            .to_string();
        let event = PipelineFutureEvent::from_log_line(&line).unwrap();
        assert_eq!(
            event.usage.unwrap().reason,
            PipelineWaitReason::OcclusionPrecise
        );
        assert_eq!(event.usage.unwrap().queries, 10);
        let mut current = CompileCounts::default();
        current.observe_first_use(event);
        let mut recorded = CompileCounts::default();
        recorded.add_delta(&current, &CompileCounts::default());
        recorded.add_delta(&current, &current);
        let waits = &recorded.first_use_waits[&PipelineWaitReason::OcclusionPrecise];
        assert_eq!(waits.count, 1);
        assert_eq!(waits.total_ns, 120_000_000);
        assert_eq!(waits.max_ns, 120_000_000);
        assert_eq!((waits.over_50_ms, waits.over_100_ms), (1, 1));
        current.observe_first_use(PipelineFutureEvent {
            phase: PipelineFuturePhase::Ready,
            elapsed_ns: 0,
            ..event
        });
        recorded.add_delta(&current, &recorded.clone());
        assert_eq!(recorded.first_uses_ready, 1);
        assert_eq!(
            recorded.first_use_waits[&PipelineWaitReason::OcclusionPrecise].count,
            1
        );
        // Removing optional metadata must retain an explicitly unknown reason.
        let mut json: serde_json::Value =
            serde_json::from_str(line.split_once(':').unwrap().1).unwrap();
        json.as_object_mut().unwrap().remove("use");
        let old =
            PipelineFutureEvent::from_log_line(&format!("LIMEN_PIPELINE_FUTURE:{json}")).unwrap();
        assert!(old.usage.is_none());
        let mut legacy_counts = CompileCounts::default();
        legacy_counts.observe_first_use(old);
        assert_eq!(
            legacy_counts.first_use_waits[&PipelineWaitReason::Unknown].count,
            1
        );
    }

    #[test]
    fn atomic_worker_record_survives_an_interleaved_parent_diagnostic() {
        let event = PipelineEvent {
            context: 2,
            worker: 42,
            operation: 10,
            count: 1,
            begin: true,
            host_ns: 0,
            result: 0,
            thread: None,
            ring: None,
            timestamp_ns: None,
        };
        let line = format!(
            "LIMEN_FENCE_TRACE context=2 ring={PIPELINE_EVENT_PREFIX}{}",
            serde_json::to_string(&event).unwrap()
        );
        assert_eq!(PipelineEvent::from_log_line(&line), Some(event));
    }

    #[test]
    fn host_events_reject_malformed_or_ambiguous_records() {
        assert!(PipelineEvent::from_log_line("LIMEN_PIPELINE_EVENT:{}").is_none());
        assert!(
            RendererActivity::from_log_line(
                "LIMEN_RENDERER_ACTIVITY:{\"context\":21,\"kind\":\"hung\"}"
            )
            .is_none()
        );
        assert!(
            RendererActivity::from_log_line(
                "LIMEN_RENDERER_ACTIVITY:{\"context\":21,\"kind\":\"waiting\"}"
            )
            .is_some()
        );
    }
}
