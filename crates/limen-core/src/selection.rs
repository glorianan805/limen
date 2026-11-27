use crate::{
    BackendCandidate, BackendRequirements, CandidateStatus, CompatibilityFacet, GameProfile,
    GraphicsApiFamily, GraphicsBackend, GraphicsCatalogue, GraphicsStack, GraphicsStackStatus,
    ProcessBitness, QualificationEvidence, QualificationLevel, QualificationScope,
    QualificationStore, QualificationStoreError, RuntimeCapabilities, SelectionObjective,
};
use serde::Serialize;
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SelectionReport {
    pub profile_id: String,
    pub selected: Option<GraphicsBackend>,
    pub selected_status: Option<CandidateStatus>,
    pub decisions: Vec<CandidateDecision>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CandidateDecision {
    pub backend: GraphicsBackend,
    pub accepted: bool,
    pub reasons: Vec<String>,
}

/// Inputs needed to resolve a complete named graphics stack. Exact current
/// configuration IDs are supplied by launch identity construction; evidence
/// for an older runtime/patch/WSI/cache identity therefore cannot be reused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphicsSelectionRequest {
    pub title_id: String,
    pub game_build: String,
    pub api: GraphicsApiFamily,
    pub main_bitness: ProcessBitness,
    pub helper_bitness: BTreeSet<ProcessBitness>,
    pub installer_bitness: BTreeSet<ProcessBitness>,
    pub objective: SelectionObjective,
    pub explicit_stack: Option<String>,
    pub minimum_qualification: QualificationLevel,
    pub quality_profile: Option<String>,
    pub frame_target_fps: Option<u32>,
    pub requested_options: BTreeSet<String>,
    pub configuration_ids: BTreeMap<String, String>,
    pub blocked_stacks: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GraphicsResolutionReport {
    pub selected: Option<ResolvedGraphicsStack>,
    pub decisions: Vec<StackSelectionDecision>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResolvedGraphicsStack {
    pub stack_id: String,
    pub backend: GraphicsBackend,
    pub translator: crate::ApiTranslator,
    pub transport: String,
    pub host_target: String,
    pub host_vulkan_lane: String,
    pub launcher_contract: String,
    pub configuration_id: String,
    pub qualification: QualificationLevel,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StackSelectionDecision {
    pub stack_id: String,
    pub eligible: bool,
    pub qualified: bool,
    pub rankable: bool,
    pub reasons: Vec<String>,
}

type RankedCandidate<'a> = (
    &'a GraphicsStack,
    &'a QualificationEvidence,
    &'a QualificationEvidence,
);

struct EvaluatedStack<'a> {
    decision: StackSelectionDecision,
    ranked: Option<RankedCandidate<'a>>,
}

/// Resolve one exact stack from hard requirements, exact qualification
/// evidence, and a user objective. An explicit stack is never substituted.
#[must_use]
pub fn resolve_graphics_stack(
    catalogue: &GraphicsCatalogue,
    capabilities: &RuntimeCapabilities,
    request: &GraphicsSelectionRequest,
    evidence: &[QualificationEvidence],
) -> GraphicsResolutionReport {
    if let Some(explicit) = request.explicit_stack.as_deref()
        && !catalogue.stacks.iter().any(|stack| stack.id == explicit)
    {
        return unknown_explicit_stack(explicit);
    }

    let considered = catalogue.stacks.iter().filter(|stack| {
        request
            .explicit_stack
            .as_deref()
            .is_none_or(|explicit| explicit == stack.id)
    });
    let mut decisions = Vec::new();
    let mut rankable = Vec::new();
    for stack in considered {
        let evaluated = evaluate_stack(stack, capabilities, request, evidence);
        if let Some(candidate) = evaluated.ranked {
            rankable.push(candidate);
        }
        decisions.push(evaluated.decision);
    }

    let selected_pair = if request.explicit_stack.is_some() {
        rankable.first().copied()
    } else {
        choose_unique_best(&rankable, request)
    };
    let selected = selected_pair.map(|(stack, qualification, _objective)| ResolvedGraphicsStack {
        stack_id: stack.id.clone(),
        backend: stack.backend,
        translator: stack.translator,
        transport: stack.transport.clone(),
        host_target: stack.host_target.clone(),
        host_vulkan_lane: stack.host_vulkan_lane.clone(),
        launcher_contract: stack.launcher_contract.clone(),
        configuration_id: qualification.configuration_id.clone(),
        qualification: qualification.level,
    });
    annotate_objective_tie(selected.as_ref(), &rankable, request, &mut decisions);
    GraphicsResolutionReport {
        selected,
        decisions,
    }
}

/// Resolve one exact stack using qualification evidence loaded from the
/// authoritative store for every current configuration ID in the request.
///
/// This is the production bridge from persisted validation evidence to the
/// existing eligibility/objective resolver. Stale configuration records are
/// never enumerated because only the request's current IDs are loaded.
///
/// # Errors
///
/// Returns an error when any exact qualification record set cannot be loaded.
pub fn resolve_graphics_stack_from_store(
    catalogue: &GraphicsCatalogue,
    capabilities: &RuntimeCapabilities,
    request: &GraphicsSelectionRequest,
    store: &QualificationStore,
) -> Result<GraphicsResolutionReport, QualificationStoreError> {
    let mut evidence = Vec::new();
    let mut loaded = BTreeSet::new();
    for configuration_id in request.configuration_ids.values() {
        if loaded.insert(configuration_id) {
            evidence.extend(store.load(
                &request.title_id,
                &request.game_build,
                configuration_id,
            )?);
        }
    }
    Ok(resolve_graphics_stack(
        catalogue,
        capabilities,
        request,
        &evidence,
    ))
}

fn unknown_explicit_stack(explicit: &str) -> GraphicsResolutionReport {
    GraphicsResolutionReport {
        selected: None,
        decisions: vec![StackSelectionDecision {
            stack_id: explicit.to_owned(),
            eligible: false,
            qualified: false,
            rankable: false,
            reasons: vec!["explicit stack is not present in the catalogue".to_owned()],
        }],
    }
}

fn evaluate_stack<'a>(
    stack: &'a GraphicsStack,
    capabilities: &RuntimeCapabilities,
    request: &GraphicsSelectionRequest,
    evidence: &'a [QualificationEvidence],
) -> EvaluatedStack<'a> {
    let mut reasons = hard_requirement_rejections(stack, capabilities, request);
    let eligible = reasons.is_empty();
    let current_id = request.configuration_ids.get(&stack.id);
    if eligible && current_id.is_none() {
        reasons.push("current resolved configuration identity is unavailable".to_owned());
    }

    let exact_evidence = current_id
        .map(|configuration_id| matching_evidence(stack, configuration_id, request, evidence))
        .unwrap_or_default();
    let qualification = best_qualification_evidence(&exact_evidence);
    let exact_failure = exact_evidence
        .iter()
        .any(|item| item.outcome == crate::QualificationOutcome::Failed);
    let qualified = eligible
        && current_id.is_some()
        && !exact_failure
        && qualification.is_some_and(|item| item.level >= request.minimum_qualification);
    append_qualification_rejections(
        stack,
        request,
        evidence,
        current_id.is_some(),
        &exact_evidence,
        qualification,
        exact_failure,
        &mut reasons,
    );

    let objective = best_objective_evidence(&exact_evidence, request);
    append_objective_rejections(stack, request, qualification, objective, &mut reasons);
    let ranked = match (qualification, objective) {
        (Some(qualification), Some(objective))
            if qualified
                && qualification.rendering_correct
                && qualification.stable
                && reasons.is_empty() =>
        {
            Some((stack, qualification, objective))
        }
        _ => None,
    };
    let decision = StackSelectionDecision {
        stack_id: stack.id.clone(),
        eligible,
        qualified,
        rankable: ranked.is_some(),
        reasons: if reasons.is_empty() {
            vec!["eligible with exact qualification evidence".to_owned()]
        } else {
            reasons
        },
    };
    EvaluatedStack { decision, ranked }
}

// Qualification rejection policy deliberately receives the exact evidence views
// alongside the request and candidate so each refusal remains explicit.
#[allow(clippy::too_many_arguments)]
fn append_qualification_rejections(
    stack: &GraphicsStack,
    request: &GraphicsSelectionRequest,
    all_evidence: &[QualificationEvidence],
    has_configuration_id: bool,
    exact_evidence: &[&QualificationEvidence],
    qualification: Option<&QualificationEvidence>,
    exact_failure: bool,
    reasons: &mut Vec<String>,
) {
    if has_configuration_id && exact_evidence.is_empty() {
        reasons.push(
            if all_evidence.iter().any(|item| item.stack_id == stack.id) {
                "qualification evidence exists only for a different title/build/configuration"
                    .to_owned()
            } else {
                "no qualification evidence exists for this stack".to_owned()
            },
        );
        return;
    }
    if exact_failure {
        reasons.push(
            "exact qualification history contains a failed run; stability is not established"
                .to_owned(),
        );
    }
    let Some(item) = qualification else {
        return;
    };
    if item.level < request.minimum_qualification {
        reasons.push(format!(
            "qualification {:?} is below required {:?}",
            item.level, request.minimum_qualification
        ));
    }
    if !item.rendering_correct {
        reasons.push("qualification did not demonstrate correct rendering".to_owned());
    }
    if !item.stable {
        reasons.push("qualification did not demonstrate stability".to_owned());
    }
    if request
        .quality_profile
        .as_ref()
        .is_some_and(|quality| item.quality_profile.as_deref() != Some(quality.as_str()))
    {
        reasons.push("qualification used a different quality profile".to_owned());
    }
}

fn append_objective_rejections(
    stack: &GraphicsStack,
    request: &GraphicsSelectionRequest,
    qualification: Option<&QualificationEvidence>,
    objective: Option<&QualificationEvidence>,
    reasons: &mut Vec<String>,
) {
    if qualification.is_some() && objective.is_none() {
        reasons.push(match request.objective {
            SelectionObjective::Performance | SelectionObjective::Balanced => {
                "no exact sustained/gameplay measurement is available for this objective".to_owned()
            }
            SelectionObjective::Compatibility => {
                "no exact gameplay evidence is available for Compatibility".to_owned()
            }
        });
    } else if let Some(item) = objective {
        reasons.extend(objective_rejections(stack, request, item));
    }
}

fn annotate_objective_tie(
    selected: Option<&ResolvedGraphicsStack>,
    rankable: &[RankedCandidate<'_>],
    request: &GraphicsSelectionRequest,
    decisions: &mut [StackSelectionDecision],
) {
    if selected.is_some() || request.explicit_stack.is_some() || rankable.len() <= 1 {
        return;
    }
    let tied = top_tied_stack_ids(rankable, request);
    if tied.len() <= 1 {
        return;
    }
    let reason = format!(
        "objective evidence is tied across {}; explicit selection or more evidence is required",
        tied.join(", ")
    );
    for decision in decisions {
        if tied.contains(&decision.stack_id) {
            decision.reasons.push(reason.clone());
        }
    }
}

fn hard_requirement_rejections(
    stack: &GraphicsStack,
    capabilities: &RuntimeCapabilities,
    request: &GraphicsSelectionRequest,
) -> Vec<String> {
    let mut reasons = Vec::new();
    if !stack.launchable {
        reasons.push(
            stack
                .unavailable_reason
                .clone()
                .unwrap_or_else(|| "stack has no launchable implementation".to_owned()),
        );
    }
    if !stack.requirements.api_families.contains(&request.api) {
        reasons.push(format!(
            "stack does not support requested API {:?}",
            request.api
        ));
    }
    if let Some(reason) = stack.api_blockers.get(&request.api) {
        reasons.push(reason.clone());
    }
    if !stack
        .requirements
        .main_bitness
        .contains(&request.main_bitness)
    {
        reasons.push(format!(
            "stack does not support main-process bitness {:?}",
            request.main_bitness
        ));
    }
    for helper in &request.helper_bitness {
        if !stack.requirements.helper_bitness.contains(helper) {
            reasons.push(format!("stack does not support helper bitness {helper:?}"));
        }
    }
    for installer in &request.installer_bitness {
        if !stack.requirements.installer_bitness.contains(installer) {
            reasons.push(format!(
                "stack does not support installer bitness {installer:?}"
            ));
        }
    }
    if let Some(blocker) = request.blocked_stacks.get(&stack.id) {
        reasons.push(format!("title-specific blocker: {blocker}"));
    }
    for option in &request.requested_options {
        if !stack.options.contains(option) {
            reasons.push(format!("stack does not support requested option {option}"));
        }
    }
    if request.explicit_stack.is_none()
        && stack.status == GraphicsStackStatus::Diagnostic
        && request.objective != SelectionObjective::Compatibility
    {
        reasons
            .push("diagnostic stack is excluded from hardware performance objectives".to_owned());
    }
    reasons.extend(capability_rejection_reasons(
        stack.backend,
        Some(stack.translator),
        &stack.requirements.capability_requirements(),
        capabilities,
    ));
    reasons
}

fn matching_evidence<'a>(
    stack: &GraphicsStack,
    configuration_id: &str,
    request: &GraphicsSelectionRequest,
    evidence: &'a [QualificationEvidence],
) -> Vec<&'a QualificationEvidence> {
    evidence
        .iter()
        .filter(|item| {
            item.is_self_consistent()
                && item.stack_id == stack.id
                && item.configuration_id == configuration_id
                && item.title_id == request.title_id
                && item.game_build == request.game_build
                && item.api == request.api
                && item.main_bitness == request.main_bitness
                && item.helper_bitness == request.helper_bitness
                && item.installer_bitness == request.installer_bitness
        })
        .collect()
}

fn best_qualification_evidence<'a>(
    evidence: &[&'a QualificationEvidence],
) -> Option<&'a QualificationEvidence> {
    evidence
        .iter()
        .copied()
        .filter(|item| item.outcome == crate::QualificationOutcome::Passed)
        .max_by(|left, right| {
            left.level
                .cmp(&right.level)
                .then(left.recorded_at_utc.cmp(&right.recorded_at_utc))
        })
}

fn best_objective_evidence<'a>(
    evidence: &[&'a QualificationEvidence],
    request: &GraphicsSelectionRequest,
) -> Option<&'a QualificationEvidence> {
    let quality_matches = |item: &&QualificationEvidence| {
        request
            .quality_profile
            .as_ref()
            .is_none_or(|quality| item.quality_profile.as_deref() == Some(quality.as_str()))
    };
    match request.objective {
        SelectionObjective::Performance | SelectionObjective::Balanced => evidence
            .iter()
            .copied()
            .filter(|item| item.outcome == crate::QualificationOutcome::Passed)
            .filter(quality_matches)
            .filter(|item| item.rendering_correct && item.stable && item.metrics.is_some())
            .filter(|item| {
                matches!(
                    item.scope,
                    QualificationScope::SustainedSynthetic | QualificationScope::Gameplay
                )
            })
            .max_by(|left, right| {
                let left_preferred = left.scope == QualificationScope::SustainedSynthetic;
                let right_preferred = right.scope == QualificationScope::SustainedSynthetic;
                left_preferred
                    .cmp(&right_preferred)
                    .then(left.recorded_at_utc.cmp(&right.recorded_at_utc))
            }),
        SelectionObjective::Compatibility => evidence
            .iter()
            .copied()
            .filter(|item| item.outcome == crate::QualificationOutcome::Passed)
            .filter(quality_matches)
            .filter(|item| {
                item.scope == QualificationScope::Gameplay
                    && item.level == QualificationLevel::GameplayQualified
            })
            .max_by(|left, right| left.recorded_at_utc.cmp(&right.recorded_at_utc)),
    }
}

fn objective_rejections(
    stack: &GraphicsStack,
    request: &GraphicsSelectionRequest,
    evidence: &QualificationEvidence,
) -> Vec<String> {
    let mut reasons = Vec::new();
    match request.objective {
        SelectionObjective::Performance | SelectionObjective::Balanced => {
            if stack.status == GraphicsStackStatus::Diagnostic && request.explicit_stack.is_none() {
                reasons.push(
                    "diagnostic stack cannot enter a hardware performance ranking".to_owned(),
                );
            }
            if evidence.metrics.is_none() {
                reasons.push(
                    "objective requires measured performance/pacing/resource evidence".to_owned(),
                );
            }
        }
        SelectionObjective::Compatibility => {
            if request.explicit_stack.is_none()
                && (evidence.level != QualificationLevel::GameplayQualified
                    || evidence.scope != QualificationScope::Gameplay)
            {
                reasons.push(
                    "automatic Compatibility selection requires gameplay qualification".to_owned(),
                );
            }
            if !evidence
                .compatibility
                .contains(&CompatibilityFacet::Rendering)
            {
                reasons.push("compatibility evidence did not record rendering coverage".to_owned());
            }
        }
    }
    reasons
}

fn choose_unique_best<'a>(
    candidates: &[RankedCandidate<'a>],
    request: &GraphicsSelectionRequest,
) -> Option<RankedCandidate<'a>> {
    let first = *candidates.first()?;
    let mut best = first;
    let mut tied = false;
    for &candidate in &candidates[1..] {
        match compare_objective(candidate.2, best.2, request) {
            Ordering::Greater => {
                best = candidate;
                tied = false;
            }
            Ordering::Equal => tied = true,
            Ordering::Less => {}
        }
    }
    (!tied).then_some(best)
}

fn top_tied_stack_ids(
    candidates: &[RankedCandidate<'_>],
    request: &GraphicsSelectionRequest,
) -> Vec<String> {
    let Some((_, _, best_evidence)) = choose_best_allow_tie(candidates, request) else {
        return Vec::new();
    };
    candidates
        .iter()
        .filter(|(_, _, item)| compare_objective(item, best_evidence, request) == Ordering::Equal)
        .map(|(stack, _, _)| stack.id.clone())
        .collect()
}

fn choose_best_allow_tie<'a>(
    candidates: &[RankedCandidate<'a>],
    request: &GraphicsSelectionRequest,
) -> Option<RankedCandidate<'a>> {
    let mut best = *candidates.first()?;
    for &candidate in &candidates[1..] {
        if compare_objective(candidate.2, best.2, request) == Ordering::Greater {
            best = candidate;
        }
    }
    Some(best)
}

fn compare_objective(
    left: &QualificationEvidence,
    right: &QualificationEvidence,
    request: &GraphicsSelectionRequest,
) -> Ordering {
    match request.objective {
        SelectionObjective::Performance => {
            let left = left
                .metrics
                .as_ref()
                .expect("rankable performance evidence");
            let right = right
                .metrics
                .as_ref()
                .expect("rankable performance evidence");
            left.average_fps_milli
                .cmp(&right.average_fps_milli)
                .then(
                    left.one_percent_low_fps_milli
                        .cmp(&right.one_percent_low_fps_milli),
                )
                .then_with(|| right.p95_frame_time_us.cmp(&left.p95_frame_time_us))
        }
        SelectionObjective::Balanced => {
            let left = left.metrics.as_ref().expect("rankable balanced evidence");
            let right = right.metrics.as_ref().expect("rankable balanced evidence");
            let target = request
                .frame_target_fps
                .map(u64::from)
                .map(|fps| fps * 1000);
            let left_meets = target.is_none_or(|target| left.average_fps_milli >= target);
            let right_meets = target.is_none_or(|target| right.average_fps_milli >= target);
            left_meets
                .cmp(&right_meets)
                .then_with(|| right.p95_frame_time_us.cmp(&left.p95_frame_time_us))
                .then_with(|| right.input_latency_us.cmp(&left.input_latency_us))
                .then_with(|| {
                    right
                        .energy_millijoules_per_minute
                        .cmp(&left.energy_millijoules_per_minute)
                })
                .then_with(|| right.peak_memory_mib.cmp(&left.peak_memory_mib))
                .then(
                    left.one_percent_low_fps_milli
                        .cmp(&right.one_percent_low_fps_milli),
                )
                .then(left.average_fps_milli.cmp(&right.average_fps_milli))
        }
        SelectionObjective::Compatibility => left
            .compatibility
            .len()
            .cmp(&right.compatibility.len())
            .then_with(|| right.workarounds.len().cmp(&left.workarounds.len())),
    }
}

#[must_use]
pub fn select_backend(
    profile: &GameProfile,
    capabilities: &RuntimeCapabilities,
) -> SelectionReport {
    let mut decisions = Vec::new();
    let mut selected = None;
    let mut selected_status = None;

    if capabilities.schema_version != 1 {
        return SelectionReport {
            profile_id: profile.id.clone(),
            selected: None,
            selected_status: None,
            decisions: profile
                .graphics
                .iter()
                .map(|candidate| CandidateDecision {
                    backend: candidate.backend,
                    accepted: false,
                    reasons: vec![format!(
                        "capability schema {} is unsupported; expected 1",
                        capabilities.schema_version
                    )],
                })
                .collect(),
        };
    }

    if capabilities.runtime_bundle.as_deref() != Some(profile.runtime.bundle.as_str()) {
        let observed = capabilities
            .runtime_bundle
            .as_deref()
            .unwrap_or("<unknown>");
        return SelectionReport {
            profile_id: profile.id.clone(),
            selected: None,
            selected_status: None,
            decisions: profile
                .graphics
                .iter()
                .map(|candidate| CandidateDecision {
                    backend: candidate.backend,
                    accepted: false,
                    reasons: vec![format!(
                        "profile requires runtime bundle {:?}, but probe reported {observed:?}",
                        profile.runtime.bundle
                    )],
                })
                .collect(),
        };
    }

    for candidate in &profile.graphics {
        let decision = evaluate(candidate, capabilities);
        if selected.is_none() && decision.accepted {
            selected = Some(candidate.backend);
            selected_status = Some(candidate.status);
        }
        decisions.push(decision);
    }

    SelectionReport {
        profile_id: profile.id.clone(),
        selected,
        selected_status,
        decisions,
    }
}

fn evaluate(candidate: &BackendCandidate, capabilities: &RuntimeCapabilities) -> CandidateDecision {
    let reasons = capability_rejection_reasons(
        candidate.backend,
        candidate.translator,
        &candidate.requirements,
        capabilities,
    );

    CandidateDecision {
        backend: candidate.backend,
        accepted: reasons.is_empty(),
        reasons: if reasons.is_empty() {
            vec!["all declared requirements are available".to_owned()]
        } else {
            reasons
        },
    }
}

pub(crate) fn capability_rejection_reasons(
    backend: GraphicsBackend,
    translator: Option<crate::ApiTranslator>,
    requirements: &BackendRequirements,
    capabilities: &RuntimeCapabilities,
) -> Vec<String> {
    let Some(observed) = capabilities.backends.get(&backend) else {
        return vec!["backend was not reported by the capability probe".to_owned()];
    };
    if !observed.available {
        return vec!["backend is installed but unavailable".to_owned()];
    }

    if let Some(translator) = translator
        && !observed.translators.contains(&translator)
    {
        return vec![format!(
            "backend does not report API translator {translator}"
        )];
    }

    let needs_vulkan = requirements.minimum_vulkan_api.is_some()
        || !requirements.vulkan_features.is_empty()
        || !requirements.vulkan_extensions.is_empty()
        || !requirements.vulkan_properties.is_empty()
        || !requirements.minimum_vulkan_limits.is_empty();
    if needs_vulkan && observed.vulkan.is_none() {
        return vec!["profile requires Vulkan capabilities, but none were reported".to_owned()];
    }

    let mut reasons = Vec::new();
    if let Some(vulkan) = &observed.vulkan {
        if let Some(minimum) = requirements.minimum_vulkan_api
            && vulkan.api_version < minimum
        {
            reasons.push(format!(
                "requires Vulkan {minimum} or newer; observed {}",
                vulkan.api_version
            ));
        }
        reasons.extend(missing(
            "Vulkan feature",
            &requirements.vulkan_features,
            &vulkan.features,
        ));
        reasons.extend(missing(
            "Vulkan extension",
            &requirements.vulkan_extensions,
            &vulkan.extensions,
        ));
        reasons.extend(missing(
            "Vulkan property",
            &requirements.vulkan_properties,
            &vulkan.properties,
        ));
        reasons.extend(missing_or_insufficient_limits(
            &requirements.minimum_vulkan_limits,
            &vulkan.limits,
        ));
    }
    reasons.extend(missing(
        "backend feature",
        &requirements.backend_features,
        &observed.features,
    ));
    reasons
}

fn missing(kind: &str, required: &[String], observed: &[String]) -> Vec<String> {
    let observed = observed.iter().map(String::as_str).collect::<BTreeSet<_>>();
    required
        .iter()
        .filter(|item| !observed.contains(item.as_str()))
        .map(|item| format!("missing {kind} {item}"))
        .collect()
}

fn missing_or_insufficient_limits(
    required: &std::collections::BTreeMap<String, u64>,
    observed: &std::collections::BTreeMap<String, u64>,
) -> Vec<String> {
    required
        .iter()
        .filter_map(|(name, minimum)| match observed.get(name) {
            Some(observed) if observed >= minimum => None,
            Some(observed) => Some(format!(
                "Vulkan limit {name} requires at least {minimum}; observed {observed}"
            )),
            None => Some(format!(
                "missing Vulkan limit {name} (requires at least {minimum})"
            )),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ApiTranslator, BackendCapabilities, BackendRequirements, CompatibilityFacet,
        DisplayGeometry, GameIdentity, GraphicsCatalogue, LaunchConfiguration, PerformanceMetrics,
        QualificationCacheState, QualificationScope, RuntimeConfiguration, ValidationPlan,
        VulkanCapabilities, VulkanVersion,
    };
    use std::collections::{BTreeMap, BTreeSet};
    use tempfile::tempdir;

    fn profile() -> GameProfile {
        GameProfile {
            schema_version: 1,
            id: "test-game".to_owned(),
            game: GameIdentity {
                name: "Test Game".to_owned(),
                store: "test".to_owned(),
                app_id: None,
                executable: "game.exe".to_owned(),
                branch: None,
            },
            runtime: RuntimeConfiguration {
                bundle: "baseline-2026-09".to_owned(),
                proton: "test-proton".to_owned(),
                fex: "test-fex".to_owned(),
            },
            graphics: vec![
                BackendCandidate {
                    backend: GraphicsBackend::NeptuneDxmt,
                    status: CandidateStatus::Testing,
                    translator: Some(ApiTranslator::Dxmt),
                    requirements: BackendRequirements {
                        backend_features: vec!["d3d11".to_owned()],
                        ..BackendRequirements::default()
                    },
                },
                BackendCandidate {
                    backend: GraphicsBackend::VenusMoltenVk,
                    status: CandidateStatus::Supported,
                    translator: Some(ApiTranslator::Dxvk),
                    requirements: BackendRequirements {
                        minimum_vulkan_api: Some(VulkanVersion::new(1, 3, 0)),
                        vulkan_features: vec!["timelineSemaphore".to_owned()],
                        ..BackendRequirements::default()
                    },
                },
            ],
            launch: LaunchConfiguration::default(),
            validation: ValidationPlan {
                scenario: "fixed replay".to_owned(),
                duration_seconds: 60,
                resolution: "1920x1080".to_owned(),
                settings: "medium".to_owned(),
            },
        }
    }

    fn capabilities() -> RuntimeCapabilities {
        RuntimeCapabilities {
            schema_version: 1,
            runtime_bundle: Some("baseline-2026-09".to_owned()),
            guest: None,
            backends: BTreeMap::from([
                (
                    GraphicsBackend::NeptuneDxmt,
                    BackendCapabilities {
                        available: true,
                        implementation_version: None,
                        translators: vec![ApiTranslator::Dxmt],
                        vulkan: None,
                        features: vec!["d3d11".to_owned()],
                        diagnostics: Vec::new(),
                    },
                ),
                (
                    GraphicsBackend::VenusMoltenVk,
                    BackendCapabilities {
                        available: true,
                        implementation_version: None,
                        translators: vec![ApiTranslator::Dxvk],
                        vulkan: Some(VulkanCapabilities {
                            api_version: VulkanVersion::new(1, 3, 0),
                            device_name: None,
                            device_type: None,
                            driver_name: None,
                            driver_info: None,
                            features: vec!["timelineSemaphore".to_owned()],
                            extensions: Vec::new(),
                            properties: Vec::new(),
                            limits: BTreeMap::from([(
                                "maxPerStageDescriptorSamplers".to_owned(),
                                16,
                            )]),
                        }),
                        features: Vec::new(),
                        diagnostics: Vec::new(),
                    },
                ),
            ]),
        }
    }

    fn resolver_catalogue() -> GraphicsCatalogue {
        GraphicsCatalogue::from_toml(include_str!("../../../config/graphics-catalogue.toml"))
            .unwrap()
    }

    fn dxvk_vulkan() -> VulkanCapabilities {
        let catalogue = resolver_catalogue();
        let requirements = &catalogue
            .stacks
            .iter()
            .find(|stack| stack.id == "dxvk-moltenvk")
            .unwrap()
            .requirements;
        VulkanCapabilities {
            api_version: requirements.minimum_vulkan_api.unwrap(),
            device_name: Some("Virtio-GPU Venus".to_owned()),
            device_type: Some("VK_PHYSICAL_DEVICE_TYPE_VIRTUAL_GPU".to_owned()),
            driver_name: Some("Mesa Venus".to_owned()),
            driver_info: None,
            features: requirements.vulkan_features.clone(),
            extensions: requirements.vulkan_extensions.clone(),
            properties: requirements.vulkan_properties.clone(),
            limits: requirements.minimum_vulkan_limits.clone(),
        }
    }

    fn resolver_capabilities() -> RuntimeCapabilities {
        RuntimeCapabilities {
            schema_version: 1,
            runtime_bundle: Some("runtime-a".to_owned()),
            guest: None,
            backends: BTreeMap::from([
                (
                    GraphicsBackend::VenusMoltenVk,
                    BackendCapabilities {
                        available: true,
                        implementation_version: Some("venus-a".to_owned()),
                        translators: vec![ApiTranslator::Dxvk],
                        vulkan: Some(dxvk_vulkan()),
                        features: vec!["vulkan".to_owned(), "virtio-gpu".to_owned()],
                        diagnostics: Vec::new(),
                    },
                ),
                (
                    GraphicsBackend::VenusKosmicKrisp,
                    BackendCapabilities {
                        available: true,
                        implementation_version: Some("venus-a".to_owned()),
                        translators: vec![ApiTranslator::Dxvk],
                        vulkan: Some(dxvk_vulkan()),
                        features: vec!["vulkan".to_owned(), "virtio-gpu".to_owned()],
                        diagnostics: Vec::new(),
                    },
                ),
                (
                    GraphicsBackend::NeptuneDxmt,
                    BackendCapabilities {
                        available: true,
                        implementation_version: Some("neptune-a".to_owned()),
                        translators: vec![ApiTranslator::Dxmt],
                        vulkan: None,
                        features: vec!["d3d11".to_owned(), "arm64ec".to_owned()],
                        diagnostics: Vec::new(),
                    },
                ),
                (
                    GraphicsBackend::LlvmPipe,
                    BackendCapabilities {
                        available: true,
                        implementation_version: Some("mesa-software".to_owned()),
                        translators: vec![ApiTranslator::WineD3d],
                        vulkan: None,
                        features: vec![
                            "opengl".to_owned(),
                            "software".to_owned(),
                            "diagnostic".to_owned(),
                        ],
                        diagnostics: Vec::new(),
                    },
                ),
            ]),
        }
    }

    fn resolver_request(objective: SelectionObjective) -> GraphicsSelectionRequest {
        GraphicsSelectionRequest {
            title_id: "game".to_owned(),
            game_build: "build-1".to_owned(),
            api: GraphicsApiFamily::D3d11,
            main_bitness: ProcessBitness::X86_64,
            helper_bitness: BTreeSet::from([ProcessBitness::X86_64]),
            installer_bitness: BTreeSet::new(),
            objective,
            explicit_stack: None,
            minimum_qualification: QualificationLevel::GameplayQualified,
            quality_profile: Some("medium".to_owned()),
            frame_target_fps: Some(60),
            requested_options: BTreeSet::new(),
            configuration_ids: BTreeMap::from([
                ("dxvk-moltenvk".to_owned(), "gfx-mvk".to_owned()),
                ("dxvk-kosmickrisp".to_owned(), "gfx-kk".to_owned()),
            ]),
            blocked_stacks: BTreeMap::new(),
        }
    }

    // Keeping the full typed fixture visible makes promotion-policy tests easier to audit.
    #[allow(clippy::too_many_lines)]
    fn evidence(
        stack: &str,
        configuration_id: &str,
        scope: QualificationScope,
        metrics: Option<PerformanceMetrics>,
        compatibility: BTreeSet<CompatibilityFacet>,
    ) -> QualificationEvidence {
        QualificationEvidence {
            schema_version: 1,
            title_id: "game".to_owned(),
            game_build: "build-1".to_owned(),
            api: GraphicsApiFamily::D3d11,
            main_bitness: ProcessBitness::X86_64,
            helper_bitness: BTreeSet::from([ProcessBitness::X86_64]),
            installer_bitness: BTreeSet::new(),
            stack_id: stack.to_owned(),
            configuration_id: configuration_id.to_owned(),
            requested_stack_id: stack.to_owned(),
            actual_stack_id: stack.to_owned(),
            runtime_manifest_id: "runtime-a".to_owned(),
            guest_capability_report_sha256:
                "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_owned(),
            component_revisions: BTreeMap::from([
                ("proton".to_owned(), "proton-a".to_owned()),
                ("fex".to_owned(), "fex-a".to_owned()),
                ("venus".to_owned(), "mesa-a".to_owned()),
            ]),
            local_patch_hashes: BTreeMap::new(),
            display_geometry: DisplayGeometry {
                width_px: 1920,
                height_px: 1080,
                scale_milli: 1000,
                fullscreen: false,
            },
            frame_pacing_policy: "target-60".to_owned(),
            cache_state: QualificationCacheState {
                prefix: "isolated-clone".to_owned(),
                shader: "cold".to_owned(),
                jit: "cold".to_owned(),
            },
            outcome: crate::QualificationOutcome::Passed,
            level: if scope == QualificationScope::Gameplay {
                QualificationLevel::GameplayQualified
            } else {
                QualificationLevel::SmokeTested
            },
            scope,
            recorded_at_utc: if scope == QualificationScope::Gameplay {
                "2026-09-21T22:00:00Z".to_owned()
            } else {
                "2026-09-21T21:00:00Z".to_owned()
            },
            rendering_correct: true,
            stable: true,
            quality_profile: Some("medium".to_owned()),
            compatibility,
            workarounds: Vec::new(),
            runtime_execution: crate::RuntimeExecutionEvidence::default(),
            lifecycle: if scope == QualificationScope::Gameplay {
                crate::LifecycleEvidence {
                    process_started: true,
                    window_mapped: true,
                    configuration_completed: true,
                    gameplay_scene_reached: true,
                    state_transition_observed: true,
                    sustained_presentation_ms: 90_000,
                    controlled_exit: true,
                    restart_completed: true,
                }
            } else {
                crate::LifecycleEvidence::default()
            },
            input: if scope == QualificationScope::Gameplay {
                crate::InputEvidence {
                    stages: BTreeSet::from([crate::InputStage::ApplicationStateChanged]),
                    actions_attempted: 1,
                    actions_completed: 1,
                    diagnostic_direct_injection: false,
                }
            } else {
                crate::InputEvidence::default()
            },
            resize: crate::ResizeEvidence::default(),
            shutdown: if scope == QualificationScope::Gameplay {
                crate::ShutdownEvidence {
                    result: crate::EvidenceResult::Passed,
                    guest_powered_off: true,
                    runtime_root_readonly: true,
                }
            } else {
                crate::ShutdownEvidence::default()
            },
            disk_health: if scope == QualificationScope::Gameplay {
                crate::DiskHealthEvidence {
                    result: crate::EvidenceResult::Passed,
                    checked_read_only: true,
                    repair_required: false,
                    ..crate::DiskHealthEvidence::default()
                }
            } else {
                crate::DiskHealthEvidence::default()
            },
            metrics_comparability: metrics.as_ref().map(|_| crate::MetricsComparability {
                scenario_id: "scene-a".to_owned(),
                resolution_quality_match: true,
                cache_conditions_match: true,
                diagnostic_control: false,
            }),
            metrics,
        }
    }

    fn metrics(
        fps: u64,
        p95_us: u64,
        latency_us: u64,
        memory: u64,
        energy: u64,
    ) -> PerformanceMetrics {
        PerformanceMetrics {
            average_fps_milli: fps * 1000,
            one_percent_low_fps_milli: (fps.saturating_sub(5)) * 1000,
            p95_frame_time_us: p95_us,
            input_latency_us: latency_us,
            peak_memory_mib: memory,
            energy_millijoules_per_minute: energy,
        }
    }

    fn qualified_pair() -> Vec<QualificationEvidence> {
        let facets = BTreeSet::from([
            CompatibilityFacet::Rendering,
            CompatibilityFacet::GameLifecycle,
            CompatibilityFacet::Input,
            CompatibilityFacet::ShutdownRestart,
        ]);
        vec![
            evidence(
                "dxvk-moltenvk",
                "gfx-mvk",
                QualificationScope::Gameplay,
                None,
                facets.clone(),
            ),
            evidence(
                "dxvk-moltenvk",
                "gfx-mvk",
                QualificationScope::SustainedSynthetic,
                Some(metrics(90, 14_000, 20_000, 2_000, 80_000)),
                BTreeSet::new(),
            ),
            evidence(
                "dxvk-kosmickrisp",
                "gfx-kk",
                QualificationScope::Gameplay,
                None,
                BTreeSet::from([
                    CompatibilityFacet::Rendering,
                    CompatibilityFacet::GameLifecycle,
                ]),
            ),
            evidence(
                "dxvk-kosmickrisp",
                "gfx-kk",
                QualificationScope::SustainedSynthetic,
                Some(metrics(80, 12_000, 18_000, 1_800, 70_000)),
                BTreeSet::new(),
            ),
        ]
    }

    #[test]
    fn selects_first_compatible_candidate() {
        let report = select_backend(&profile(), &capabilities());
        assert_eq!(report.selected, Some(GraphicsBackend::NeptuneDxmt));
    }

    #[test]
    fn falls_back_and_explains_rejection() {
        let mut capabilities = capabilities();
        capabilities
            .backends
            .get_mut(&GraphicsBackend::NeptuneDxmt)
            .unwrap()
            .features
            .clear();

        let report = select_backend(&profile(), &capabilities);
        assert_eq!(report.selected, Some(GraphicsBackend::VenusMoltenVk));
        assert_eq!(
            report.decisions[0].reasons,
            ["missing backend feature d3d11"]
        );
    }

    #[test]
    fn refuses_a_different_runtime_bundle() {
        let mut capabilities = capabilities();
        capabilities.runtime_bundle = Some("unreviewed-latest".to_owned());
        let report = select_backend(&profile(), &capabilities);
        assert_eq!(report.selected, None);
        assert!(report.decisions[0].reasons[0].contains("runtime bundle"));
    }

    #[test]
    fn refuses_an_unreported_planned_backend() {
        let mut profile = profile();
        profile.graphics = vec![BackendCandidate {
            backend: GraphicsBackend::VenusKosmicKrisp,
            status: CandidateStatus::Experimental,
            translator: Some(ApiTranslator::Dxvk),
            requirements: BackendRequirements::default(),
        }];

        let report = select_backend(&profile, &capabilities());
        assert_eq!(report.selected, None);
        assert_eq!(
            report.decisions[0].reasons,
            ["backend was not reported by the capability probe"]
        );
    }

    #[test]
    fn refuses_an_unavailable_planned_backend_before_selecting_a_fallback() {
        let mut profile = profile();
        profile.graphics = vec![BackendCandidate {
            backend: GraphicsBackend::VenusKosmicKrisp,
            status: CandidateStatus::Experimental,
            translator: Some(ApiTranslator::Dxvk),
            requirements: BackendRequirements::default(),
        }];
        let mut capabilities = capabilities();
        capabilities.backends.insert(
            GraphicsBackend::VenusKosmicKrisp,
            BackendCapabilities {
                available: false,
                implementation_version: Some("not-installed".to_owned()),
                translators: vec![ApiTranslator::Dxvk],
                vulkan: None,
                features: Vec::new(),
                diagnostics: vec!["KosmicKrisp is not installed".to_owned()],
            },
        );

        let report = select_backend(&profile, &capabilities);
        assert_eq!(report.selected, None);
        assert_eq!(
            report.decisions[0].reasons,
            ["backend is installed but unavailable"]
        );
    }

    #[test]
    fn refuses_a_translator_not_verified_for_the_backend() {
        let mut profile = profile();
        profile.graphics = vec![BackendCandidate {
            backend: GraphicsBackend::VenusMoltenVk,
            status: CandidateStatus::Testing,
            translator: Some(ApiTranslator::Vkd3dProton),
            requirements: BackendRequirements::default(),
        }];

        let report = select_backend(&profile, &capabilities());
        assert_eq!(report.selected, None);
        assert_eq!(
            report.decisions[0].reasons,
            ["backend does not report API translator vkd3d-proton"]
        );
    }

    #[test]
    fn rejects_a_vulkan_lane_below_a_title_limit() {
        let mut profile = profile();
        profile.graphics = vec![BackendCandidate {
            backend: GraphicsBackend::VenusMoltenVk,
            status: CandidateStatus::Testing,
            translator: Some(ApiTranslator::Dxvk),
            requirements: BackendRequirements {
                minimum_vulkan_limits: BTreeMap::from([(
                    "maxPerStageDescriptorSamplers".to_owned(),
                    17,
                )]),
                ..BackendRequirements::default()
            },
        }];

        let report = select_backend(&profile, &capabilities());
        assert_eq!(report.selected, None);
        assert_eq!(
            report.decisions[0].reasons,
            ["Vulkan limit maxPerStageDescriptorSamplers requires at least 17; observed 16"]
        );
    }

    #[test]
    fn rejects_a_vulkan_lane_when_a_declared_limit_was_not_probed() {
        let mut profile = profile();
        profile.graphics = vec![BackendCandidate {
            backend: GraphicsBackend::VenusMoltenVk,
            status: CandidateStatus::Testing,
            translator: Some(ApiTranslator::Dxvk),
            requirements: BackendRequirements {
                minimum_vulkan_limits: BTreeMap::from([(
                    "maxDescriptorSetStorageBuffers".to_owned(),
                    1,
                )]),
                ..BackendRequirements::default()
            },
        }];

        let report = select_backend(&profile, &capabilities());
        assert_eq!(report.selected, None);
        assert_eq!(
            report.decisions[0].reasons,
            ["missing Vulkan limit maxDescriptorSetStorageBuffers (requires at least 1)"]
        );
    }

    #[test]
    fn rejects_a_vulkan_lane_when_a_required_property_is_missing() {
        let mut profile = profile();
        profile.graphics = vec![BackendCandidate {
            backend: GraphicsBackend::VenusMoltenVk,
            status: CandidateStatus::Testing,
            translator: Some(ApiTranslator::Vkd3dProton),
            requirements: BackendRequirements {
                vulkan_properties: vec!["robustBufferAccessUpdateAfterBind".to_owned()],
                ..BackendRequirements::default()
            },
        }];
        let mut capabilities = capabilities();
        capabilities
            .backends
            .get_mut(&GraphicsBackend::VenusMoltenVk)
            .expect("MoltenVK backend")
            .translators
            .push(ApiTranslator::Vkd3dProton);

        let report = select_backend(&profile, &capabilities);
        assert_eq!(report.selected, None);
        assert_eq!(
            report.decisions[0].reasons,
            ["missing Vulkan property robustBufferAccessUpdateAfterBind"]
        );
    }

    #[test]
    fn automatic_performance_uses_metrics_only_after_qualification() {
        let report = resolve_graphics_stack(
            &resolver_catalogue(),
            &resolver_capabilities(),
            &resolver_request(SelectionObjective::Performance),
            &qualified_pair(),
        );
        assert_eq!(report.selected.unwrap().stack_id, "dxvk-moltenvk");
    }

    #[test]
    fn automatic_selection_can_use_a_qualified_alternative_but_explicit_selection_cannot() {
        let mut evidence = qualified_pair();
        evidence.retain(|item| item.stack_id == "dxvk-kosmickrisp");
        let catalogue = resolver_catalogue();
        let capabilities = resolver_capabilities();

        let automatic = resolve_graphics_stack(
            &catalogue,
            &capabilities,
            &resolver_request(SelectionObjective::Performance),
            &evidence,
        );
        assert_eq!(automatic.selected.unwrap().stack_id, "dxvk-kosmickrisp");

        let mut explicit = resolver_request(SelectionObjective::Performance);
        explicit.explicit_stack = Some("dxvk-moltenvk".to_owned());
        let report = resolve_graphics_stack(&catalogue, &capabilities, &explicit, &evidence);
        assert!(report.selected.is_none());
        assert_eq!(report.decisions.len(), 1);
        assert_eq!(report.decisions[0].stack_id, "dxvk-moltenvk");
    }

    #[test]
    fn balanced_considers_frame_target_pacing_latency_memory_and_energy() {
        let report = resolve_graphics_stack(
            &resolver_catalogue(),
            &resolver_capabilities(),
            &resolver_request(SelectionObjective::Balanced),
            &qualified_pair(),
        );
        assert_eq!(report.selected.unwrap().stack_id, "dxvk-kosmickrisp");
    }

    #[test]
    fn same_stack_can_win_performance_and_compatibility_from_evidence() {
        let catalogue = resolver_catalogue();
        let capabilities = resolver_capabilities();
        let evidence = qualified_pair();
        let performance = resolve_graphics_stack(
            &catalogue,
            &capabilities,
            &resolver_request(SelectionObjective::Performance),
            &evidence,
        );
        let compatibility = resolve_graphics_stack(
            &catalogue,
            &capabilities,
            &resolver_request(SelectionObjective::Compatibility),
            &evidence,
        );
        assert_eq!(performance.selected.unwrap().stack_id, "dxvk-moltenvk");
        assert_eq!(compatibility.selected.unwrap().stack_id, "dxvk-moltenvk");
    }

    #[test]
    fn explicit_stack_override_never_silently_substitutes() {
        let mut request = resolver_request(SelectionObjective::Performance);
        request.explicit_stack = Some("dxvk-kosmickrisp".to_owned());
        let report = resolve_graphics_stack(
            &resolver_catalogue(),
            &resolver_capabilities(),
            &request,
            &qualified_pair(),
        );
        assert_eq!(report.selected.unwrap().stack_id, "dxvk-kosmickrisp");

        request.explicit_stack = Some("does-not-exist".to_owned());
        let report = resolve_graphics_stack(
            &resolver_catalogue(),
            &resolver_capabilities(),
            &request,
            &qualified_pair(),
        );
        assert!(report.selected.is_none());
        assert_eq!(report.decisions.len(), 1);
    }

    #[test]
    fn stale_configuration_evidence_is_not_reused() {
        let mut request = resolver_request(SelectionObjective::Performance);
        request.explicit_stack = Some("dxvk-moltenvk".to_owned());
        request
            .configuration_ids
            .insert("dxvk-moltenvk".to_owned(), "gfx-new".to_owned());
        let report = resolve_graphics_stack(
            &resolver_catalogue(),
            &resolver_capabilities(),
            &request,
            &qualified_pair(),
        );
        assert!(report.selected.is_none());
        assert!(report.decisions[0].reasons[0].contains("different title/build/configuration"));
    }

    #[test]
    fn unsupported_api_wrong_bitness_and_missing_capability_are_hard_rejections() {
        let catalogue = resolver_catalogue();
        let evidence = qualified_pair();

        let mut request = resolver_request(SelectionObjective::Performance);
        request.api = GraphicsApiFamily::D3d12;
        assert!(
            resolve_graphics_stack(&catalogue, &resolver_capabilities(), &request, &evidence)
                .selected
                .is_none()
        );

        let mut request = resolver_request(SelectionObjective::Performance);
        request.main_bitness = ProcessBitness::X86;
        assert!(
            resolve_graphics_stack(&catalogue, &resolver_capabilities(), &request, &evidence)
                .selected
                .is_none()
        );

        let mut request = resolver_request(SelectionObjective::Performance);
        request.installer_bitness = BTreeSet::from([ProcessBitness::X86]);
        let report =
            resolve_graphics_stack(&catalogue, &resolver_capabilities(), &request, &evidence);
        // Existing qualification evidence did not include an x86 installer, so
        // it must not be reused merely because the DXVK runtime now has a
        // matching i386 helper/installer path.
        assert!(report.selected.is_none());
        let dxvk = catalogue
            .stacks
            .iter()
            .find(|stack| stack.id == "dxvk-moltenvk")
            .expect("DXVK/MoltenVK stack");
        assert!(
            !hard_requirement_rejections(dxvk, &resolver_capabilities(), &request)
                .iter()
                .any(|reason| reason.contains("installer bitness"))
        );
        let dxmt = catalogue
            .stacks
            .iter()
            .find(|stack| stack.id == "dxmt")
            .expect("DXMT stack");
        assert!(
            hard_requirement_rejections(dxmt, &resolver_capabilities(), &request)
                .iter()
                .any(|reason| reason.contains("installer bitness"))
        );

        let mut capabilities = resolver_capabilities();
        capabilities
            .backends
            .get_mut(&GraphicsBackend::VenusMoltenVk)
            .unwrap()
            .vulkan
            .as_mut()
            .unwrap()
            .extensions
            .retain(|value| value != "VK_EXT_depth_clip_enable");
        let mut request = resolver_request(SelectionObjective::Performance);
        request.explicit_stack = Some("dxvk-moltenvk".to_owned());
        let report = resolve_graphics_stack(&catalogue, &capabilities, &request, &evidence);
        assert!(report.selected.is_none());
        assert!(
            report.decisions[0]
                .reasons
                .iter()
                .any(|reason| reason.contains("VK_EXT_depth_clip_enable"))
        );
    }

    #[test]
    fn diagnostic_cpu_stack_never_enters_automatic_performance_ranking() {
        let mut request = resolver_request(SelectionObjective::Performance);
        request
            .configuration_ids
            .insert("wined3d-llvmpipe".to_owned(), "gfx-cpu".to_owned());
        let diagnostic_evidence = vec![
            evidence(
                "wined3d-llvmpipe",
                "gfx-cpu",
                QualificationScope::Gameplay,
                None,
                BTreeSet::from([CompatibilityFacet::Rendering]),
            ),
            evidence(
                "wined3d-llvmpipe",
                "gfx-cpu",
                QualificationScope::SustainedSynthetic,
                Some(metrics(999, 1, 1, 1, 1)),
                BTreeSet::new(),
            ),
        ];
        let report = resolve_graphics_stack(
            &resolver_catalogue(),
            &resolver_capabilities(),
            &request,
            &diagnostic_evidence,
        );
        let diagnostic = report
            .decisions
            .iter()
            .find(|decision| decision.stack_id == "wined3d-llvmpipe")
            .unwrap();
        assert!(!diagnostic.eligible);
        assert!(
            diagnostic
                .reasons
                .iter()
                .any(|reason| reason.contains("diagnostic"))
        );
    }

    #[test]
    fn requested_actual_mismatch_and_objective_tie_do_not_pick_a_default() {
        let mut mismatch = qualified_pair();
        mismatch[0].actual_stack_id = "dxvk-kosmickrisp".to_owned();
        let mut request = resolver_request(SelectionObjective::Compatibility);
        request.explicit_stack = Some("dxvk-moltenvk".to_owned());
        let report = resolve_graphics_stack(
            &resolver_catalogue(),
            &resolver_capabilities(),
            &request,
            &mismatch,
        );
        assert!(report.selected.is_none());

        let mut tied = qualified_pair();
        tied[3].metrics = tied[1].metrics.clone();
        let report = resolve_graphics_stack(
            &resolver_catalogue(),
            &resolver_capabilities(),
            &resolver_request(SelectionObjective::Performance),
            &tied,
        );
        assert!(report.selected.is_none());
        assert!(report.decisions.iter().any(|decision| {
            decision
                .reasons
                .iter()
                .any(|reason| reason.contains("tied"))
        }));
    }

    #[test]
    fn exact_failed_run_blocks_a_later_success_from_becoming_rankable() {
        let mut history = qualified_pair();
        let mut failure = history[0].clone();
        failure.outcome = crate::QualificationOutcome::Failed;
        failure.level = QualificationLevel::SmokeTested;
        failure.rendering_correct = false;
        failure.stable = false;
        failure.recorded_at_utc = "2026-09-22T01:00:00Z".to_owned();
        history.push(failure);

        let mut request = resolver_request(SelectionObjective::Compatibility);
        request.explicit_stack = Some("dxvk-moltenvk".to_owned());
        let report = resolve_graphics_stack(
            &resolver_catalogue(),
            &resolver_capabilities(),
            &request,
            &history,
        );
        assert!(report.selected.is_none());
        assert!(!report.decisions[0].qualified);
        assert!(!report.decisions[0].rankable);
        assert!(
            report.decisions[0]
                .reasons
                .iter()
                .any(|reason| reason.contains("failed run"))
        );
    }

    #[test]
    fn qualification_store_feeds_exact_evidence_into_resolver() {
        let temporary = tempdir().unwrap();
        let store = QualificationStore::new(temporary.path().to_path_buf()).unwrap();
        let history = qualified_pair();
        for item in history
            .iter()
            .filter(|item| item.stack_id == "dxvk-moltenvk")
        {
            store.save(item).unwrap();
        }

        let mut request = resolver_request(SelectionObjective::Compatibility);
        request.explicit_stack = Some("dxvk-moltenvk".to_owned());
        let report = resolve_graphics_stack_from_store(
            &resolver_catalogue(),
            &resolver_capabilities(),
            &request,
            &store,
        )
        .unwrap();
        assert_eq!(
            report
                .selected
                .as_ref()
                .map(|selected| selected.stack_id.as_str()),
            Some("dxvk-moltenvk")
        );

        let mut failure = history[0].clone();
        failure.outcome = crate::QualificationOutcome::Failed;
        failure.level = QualificationLevel::SmokeTested;
        failure.rendering_correct = false;
        failure.stable = false;
        failure.recorded_at_utc = "2026-09-22T23:00:00Z".to_owned();
        store.save(&failure).unwrap();
        let blocked = resolve_graphics_stack_from_store(
            &resolver_catalogue(),
            &resolver_capabilities(),
            &request,
            &store,
        )
        .unwrap();
        assert!(blocked.selected.is_none());
        assert!(
            blocked.decisions[0]
                .reasons
                .iter()
                .any(|reason| reason.contains("failed run"))
        );
    }

    #[test]
    fn gameplay_scope_without_gameplay_qualification_cannot_drive_compatibility() {
        let mut history = qualified_pair();
        history.retain(|item| item.stack_id == "dxvk-moltenvk");
        for item in &mut history {
            if item.scope == QualificationScope::Gameplay {
                item.level = QualificationLevel::SmokeTested;
                item.lifecycle.gameplay_scene_reached = false;
                item.lifecycle.state_transition_observed = true;
                item.input.stages = BTreeSet::new();
            }
        }

        let mut request = resolver_request(SelectionObjective::Compatibility);
        request.minimum_qualification = QualificationLevel::SmokeTested;
        request.explicit_stack = Some("dxvk-moltenvk".to_owned());
        let report = resolve_graphics_stack(
            &resolver_catalogue(),
            &resolver_capabilities(),
            &request,
            &history,
        );
        assert!(report.selected.is_none());
        assert!(!report.decisions[0].rankable);
        assert!(
            report.decisions[0]
                .reasons
                .iter()
                .any(|reason| reason.contains("no exact gameplay evidence"))
        );
    }

    #[test]
    fn option_override_is_a_hard_candidate_requirement() {
        let mut catalogue = resolver_catalogue();
        catalogue
            .stacks
            .iter_mut()
            .find(|stack| stack.id == "dxvk-kosmickrisp")
            .unwrap()
            .options
            .retain(|option| option != "drawable-count");
        let mut request = resolver_request(SelectionObjective::Performance);
        request
            .requested_options
            .insert("drawable-count".to_owned());
        request.explicit_stack = Some("dxvk-kosmickrisp".to_owned());
        let report = resolve_graphics_stack(
            &catalogue,
            &resolver_capabilities(),
            &request,
            &qualified_pair(),
        );
        assert!(report.selected.is_none());
        assert!(
            report.decisions[0]
                .reasons
                .iter()
                .any(|reason| reason.contains("requested option drawable-count"))
        );
    }
}
