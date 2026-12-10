use crate::core::{
    error::{ErrorCode, RehomeError},
    models::{
        BridgeVerificationRequirements, ChangeKind, FileConflictResolution, PackagePreview,
        PlannedOperation, PlannedSession, ProjectEntry, ReferenceRewrite, ReferenceRewriteKind,
        RestorePlan, SessionAction, SourceOs, TargetInventory,
    },
    package::{inspect_package_for_planning, VerifiedPayload},
    paths::normalize_entry,
    session::{parse_session_metadata, session_history_mode},
    session_stream::SessionPayload,
};
use rusqlite::{types::ValueRef, Connection, OpenFlags};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

const SESSION_INDEX_SOURCE: &str = "codex/session_index.jsonl";
const THREAD_METADATA_SOURCE: &str = "codex/metadata/threads.json";
const PLUGIN_CACHE_PREFIX: &str = "codex/plugins/cache/";
const MODERN_PLUGIN_MARKER_SUFFIX: &str = "/.codex-plugin/plugin.json";

#[derive(Debug)]
enum TargetState {
    Missing,
    File(String),
    Other,
}

#[derive(Debug, Clone, Copy)]
enum PluginRootDisposition {
    Preserve,
    Conflict,
}

#[derive(Debug)]
struct PluginRootDecision {
    archive_root: String,
    disposition: PluginRootDisposition,
}

type SessionDecision = (
    SessionAction,
    Uuid,
    String,
    PathBuf,
    Option<String>,
    ChangeKind,
    String,
    Vec<ReferenceRewrite>,
);

type RewriteMap = BTreeMap<(Uuid, String, ReferenceRewriteKind, String, String), ReferenceRewrite>;

pub fn build_restore_plan(
    package: &PackagePreview,
    target: &TargetInventory,
    projects_root: &Path,
) -> Result<RestorePlan, RehomeError> {
    build_restore_plan_with_conflict_resolution(package, target, projects_root, None)
}

pub fn build_restore_plan_with_conflict_resolution(
    package: &PackagePreview,
    target: &TargetInventory,
    projects_root: &Path,
    conflict_resolution: Option<FileConflictResolution>,
) -> Result<RestorePlan, RehomeError> {
    validate_plan_inputs(package, target, projects_root)?;
    validate_root_ancestry(&target.codex_home, target.target_os)?;
    validate_root_ancestry(projects_root, target.target_os)?;
    validate_root_separation(&target.codex_home, projects_root, target.target_os)?;
    let verified = inspect_package_for_planning(&package.package_path)?;
    if verified.preview != *package {
        return Err(package_invalid(
            "package changed after it was inspected or the preview was altered",
        ));
    }
    let payloads = &verified.payloads;
    if payloads
        .keys()
        .any(|source| source.starts_with("agents/skills/"))
    {
        let skills_root = join_target(
            &target_parent(&target.codex_home, target.target_os)?,
            ".agents/skills",
            target.target_os,
        )?;
        validate_root_ancestry(&skills_root, target.target_os)?;
        validate_root_separation(&skills_root, projects_root, target.target_os)?;
        validate_root_separation(&skills_root, &target.codex_home, target.target_os)?;
    }
    let plugin_root_decisions =
        plugin_root_decisions(payloads, &target.codex_home, target.target_os)?;

    let mut operations = Vec::new();
    let mut sessions = Vec::new();
    let mut rewrites = BTreeMap::new();
    let mut consumed = HashSet::new();
    let mut project_targets = HashMap::new();
    let directory_names = project_directory_names(&package.manifest.projects, target.target_os);

    for project in &package.manifest.projects {
        let target_root = join_target(
            projects_root,
            &directory_names[&project.project_id],
            target.target_os,
        )?;
        project_targets.insert(project.project_id, target_root.clone());
        let prefix = format!("{}/", project.archive_path);
        for (source, payload) in payloads
            .iter()
            .filter(|(source, _)| source.starts_with(&prefix))
        {
            let relative = source
                .strip_prefix(&prefix)
                .ok_or_else(|| package_invalid("project payload path is malformed"))?;
            let target_path = join_target(&target_root, relative, target.target_os)?;
            operations.push(classify_file(
                source,
                target_path,
                payload,
                target.target_os,
                conflict_resolution,
            )?);
            consumed.insert(source.clone());
        }
    }

    let mut target_conversations = HashMap::new();
    for conversation in &target.conversations {
        let id = conversation.task_id;
        if target_conversations.insert(id, conversation).is_some() {
            let mut paths = target
                .conversations
                .iter()
                .filter(|candidate| candidate.task_id == id)
                .map(|candidate| {
                    candidate
                        .archive_path
                        .strip_prefix("codex/")
                        .unwrap_or(&candidate.archive_path)
                })
                .collect::<Vec<_>>();
            paths.sort_unstable();
            let count = paths.len();
            paths.truncate(6);
            return Err(restore_failed(format!(
                "target inventory contains duplicate conversation IDs: {id} has {count} candidate rollout records under the destination Codex data directory (showing {}): {}",
                paths.len(),
                paths.join(", ")
            )));
        }
    }
    let source_ids = package
        .manifest
        .conversations
        .iter()
        .map(|conversation| conversation.task_id)
        .collect::<HashSet<_>>();
    let mut planned_ids = HashSet::new();
    let mut mapped_ids = HashMap::<Uuid, Uuid>::new();
    let linked = package
        .manifest
        .history_segments
        .iter()
        .map(|segment| (segment.task_id, segment))
        .collect::<HashMap<_, _>>();
    let mut history_segments = Vec::new();
    let lineage = package
        .manifest
        .conversations
        .iter()
        .map(|conversation| {
            let bytes = verified
                .planning_payloads
                .get(&conversation.archive_path)
                .ok_or_else(|| package_invalid("verified session summary is missing"))?;
            let dependency = parse_session_metadata(bytes)
                .map(|metadata| crate::core::lineage::required_source(&metadata.fields))
                .transpose()?
                .flatten();
            if linked.contains_key(&conversation.task_id) {
                if dependency != Some(conversation.task_id) {
                    return Err(package_invalid(
                        "linked history does not reference its own source segment",
                    ));
                }
                return Ok((conversation.task_id, None));
            }
            Ok((conversation.task_id, dependency))
        })
        .collect::<Result<BTreeMap<_, _>, RehomeError>>()?;
    let order = crate::core::lineage::ordered(&lineage)?;
    let by_id = package
        .manifest
        .conversations
        .iter()
        .map(|item| (item.task_id, item))
        .collect::<HashMap<_, _>>();
    for parent in lineage.values().flatten() {
        if session_history_mode(&verified.planning_payloads[&by_id[parent].archive_path])
            != Some("paginated")
        {
            return Err(package_invalid("required source rollout is not paginated"));
        }
    }

    for id in order {
        let conversation = by_id[&id];
        let payload = payloads.get(&conversation.archive_path).ok_or_else(|| {
            package_invalid("manifest conversation references a missing package payload")
        })?;
        if !payload
            .content_hash
            .eq_ignore_ascii_case(&conversation.content_hash)
        {
            return Err(package_invalid(
                "manifest conversation content hash does not match its package payload",
            ));
        }

        let source_bytes = verified.session_payload(&conversation.archive_path)?;
        let source_task_id = conversation.task_id;
        let original_target = codex_target_path(
            &target.codex_home,
            &conversation.archive_path,
            target.target_os,
        )?;
        let existing_target = target_conversations
            .get(&source_task_id)
            .map(|existing| {
                codex_target_path(&target.codex_home, &existing.archive_path, target.target_os)
            })
            .transpose()?
            .unwrap_or_else(|| original_target.clone());
        let metadata =
            parse_session_metadata(&verified.planning_payloads[&conversation.archive_path])
                .unwrap_or(crate::core::session::SessionMetadata {
                    task_id: source_task_id,
                    fields: serde_json::Value::Null,
                });
        let mut lineage_rewrites = Vec::new();
        if let Some(segment) = linked.get(&id) {
            let source = &segment.archive_path;
            let summary = &verified.planning_payloads[source];
            let parent = parse_session_metadata(summary)
                .ok_or_else(|| package_invalid("linked history metadata is missing"))?;
            if metadata.task_id != id
                || parent.task_id != id
                || session_history_mode(summary) != Some("paginated")
                || crate::core::lineage::required_source(&parent.fields)?.is_some()
            {
                return Err(package_invalid(
                    "linked history source identity or dependency is invalid",
                ));
            }
            let base = metadata
                .fields
                .get("history_base")
                .filter(|v| !v.is_null())
                .ok_or_else(|| package_invalid("linked history cutoff is missing"))?;
            if existing_target != original_target {
                return Err(restore_failed(
                    "linked conversation conflicts with an existing rollout path",
                ));
            }
            let segment_target = codex_target_path(&target.codex_home, source, target.target_os)?;
            let mut segment_chat = conversation.clone();
            segment_chat.archive_path = source.clone();
            let segment_rewrites = conversation_rewrites(
                payloads,
                &verified.planning_payloads,
                &segment_chat,
                &package.manifest.projects,
                &project_targets,
                None,
                &segment_target,
            )?;
            let segment_payload = verified.session_payload(source)?;
            let hash = rewritten_content_hash(segment_payload, &segment_rewrites, source)?;
            let (action, change, previous) = match target_state(&segment_target, target.target_os)?
            {
                TargetState::Missing => (SessionAction::Import, ChangeKind::Add, None),
                TargetState::File(previous) if previous.eq_ignore_ascii_case(&hash) => {
                    (SessionAction::Skip, ChangeKind::Unchanged, Some(previous))
                }
                _ => {
                    return Err(restore_failed(
                        "linked history source conflicts with an existing file",
                    ))
                }
            };
            let from = base["end_byte_offset"].as_u64().expect("validated offset");
            let to = segment_payload.rewritten_prefix_offset(
                &segment_rewrites,
                source,
                base["end_ordinal_exclusive"]
                    .as_u64()
                    .expect("validated ordinal"),
                from,
            )?;
            lineage_rewrites.push(ReferenceRewrite {
                source_task_id,
                package_source: conversation.archive_path.clone(),
                kind: ReferenceRewriteKind::LineageOffset,
                from: from.to_string(),
                to: to.to_string(),
            });
            for rewrite in segment_rewrites {
                insert_rewrite(
                    &mut rewrites,
                    rewrite.source_task_id,
                    rewrite.package_source,
                    rewrite.kind,
                    rewrite.from,
                    rewrite.to,
                );
            }
            operations.push(PlannedOperation {
                package_source: source.clone(),
                target: segment_target.clone(),
                expected_previous_hash: previous,
                action: change,
                rollback_required: action != SessionAction::Skip,
            });
            history_segments.push(PlannedSession {
                package_source: source.clone(),
                target: segment_target,
                source_task_id,
                target_task_id: id,
                title: conversation.title.clone(),
                source_content_hash: segment.content_hash.clone(),
                expected_final_content_hash: hash,
                action,
            });
            consumed.insert(source.clone());
        }
        for field in ["forked_from_id", "session_id"] {
            if let Some(from) = metadata
                .fields
                .get(field)
                .and_then(serde_json::Value::as_str)
                .and_then(|id| id.parse::<Uuid>().ok())
            {
                if let Some(to) = mapped_ids.get(&from).filter(|to| **to != from) {
                    let rewrite = ReferenceRewrite {
                        source_task_id,
                        package_source: conversation.archive_path.clone(),
                        kind: ReferenceRewriteKind::LineageId,
                        from: from.to_string(),
                        to: to.to_string(),
                    };
                    if !lineage_rewrites.contains(&rewrite) {
                        lineage_rewrites.push(rewrite);
                    }
                }
            }
        }
        if let Some(base) = metadata
            .fields
            .get("history_base")
            .filter(|v| !v.is_null() && !linked.contains_key(&id))
        {
            let parent = lineage[&source_task_id].expect("validated history base ID");
            let parent_conversation = by_id[&parent];
            let to = mapped_ids[&parent];
            lineage_rewrites.push(ReferenceRewrite {
                source_task_id,
                package_source: conversation.archive_path.clone(),
                kind: ReferenceRewriteKind::LineageId,
                from: parent.to_string(),
                to: to.to_string(),
            });
            let parent_rewrites = rewrites.values().cloned().collect::<Vec<_>>();
            let ordinal = base["end_ordinal_exclusive"]
                .as_u64()
                .expect("validated cutoff");
            let from = base["end_byte_offset"].as_u64().expect("validated offset");
            let offset = verified
                .session_payload(&parent_conversation.archive_path)?
                .rewritten_prefix_offset(
                    &parent_rewrites,
                    &parent_conversation.archive_path,
                    ordinal,
                    from,
                )?;
            lineage_rewrites.push(ReferenceRewrite {
                source_task_id,
                package_source: conversation.archive_path.clone(),
                kind: ReferenceRewriteKind::LineageOffset,
                from: from.to_string(),
                to: offset.to_string(),
            });
        }
        let mut base_rewrites = conversation_rewrites(
            payloads,
            &verified.planning_payloads,
            conversation,
            &package.manifest.projects,
            &project_targets,
            None,
            &existing_target,
        )?;
        base_rewrites.extend(lineage_rewrites.iter().cloned());
        let base_hash =
            rewritten_content_hash(source_bytes, &base_rewrites, &conversation.archive_path)?;
        let existing_state = target_state(&existing_target, target.target_os)?;
        let (
            action,
            target_task_id,
            title,
            target_path,
            expected_previous_hash,
            change,
            expected_final_content_hash,
            selected_rewrites,
        ) = match existing_state {
            TargetState::File(hash) if hash.eq_ignore_ascii_case(&base_hash) => (
                SessionAction::Skip,
                source_task_id,
                conversation.title.clone(),
                existing_target,
                Some(hash),
                ChangeKind::Unchanged,
                base_hash,
                base_rewrites,
            ),
            TargetState::Missing => (
                SessionAction::Import,
                source_task_id,
                conversation.title.clone(),
                existing_target,
                None,
                ChangeKind::Add,
                base_hash,
                base_rewrites,
            ),
            TargetState::File(_) | TargetState::Other if linked.contains_key(&id) => {
                return Err(restore_failed(
                    "linked conversation conflicts with an existing file",
                ));
            }
            TargetState::File(_) | TargetState::Other => plan_branch_session(
                package.manifest.package_id,
                conversation,
                source_bytes,
                &original_target,
                payloads,
                &verified.planning_payloads,
                &package.manifest.projects,
                &project_targets,
                &target_conversations,
                &source_ids,
                &planned_ids,
                &target.codex_home,
                target.target_os,
                &lineage_rewrites,
            )?,
        };
        mapped_ids.insert(source_task_id, target_task_id);
        if !planned_ids.insert(target_task_id) {
            return Err(restore_failed(
                "restore plan contains duplicate conversation IDs",
            ));
        }
        for rewrite in selected_rewrites {
            insert_rewrite(
                &mut rewrites,
                rewrite.source_task_id,
                rewrite.package_source,
                rewrite.kind,
                rewrite.from,
                rewrite.to,
            );
        }

        let rollback_required = matches!(change, ChangeKind::Add | ChangeKind::Update);
        operations.push(PlannedOperation {
            package_source: conversation.archive_path.clone(),
            target: target_path.clone(),
            expected_previous_hash,
            action: change,
            rollback_required,
        });
        sessions.push(PlannedSession {
            package_source: conversation.archive_path.clone(),
            target: target_path,
            source_task_id,
            target_task_id,
            title,
            source_content_hash: conversation.content_hash.clone(),
            expected_final_content_hash,
            action,
        });
        consumed.insert(conversation.archive_path.clone());
    }

    for source in [SESSION_INDEX_SOURCE, THREAD_METADATA_SOURCE] {
        if payloads.contains_key(source) {
            consumed.insert(source.to_owned());
        }
    }
    let mut bridge_verification = BridgeVerificationRequirements::default();
    if !sessions.is_empty() {
        let planned_rewrites = rewrites.values().cloned().collect::<Vec<_>>();
        let desired_thread_rollout_paths = sessions
            .iter()
            .map(|session| {
                Ok((
                    session.target_task_id.to_string(),
                    target_path_text(&session.target)?.to_owned(),
                ))
            })
            .collect::<Result<BTreeMap<_, _>, RehomeError>>()?;
        let all_sessions_skipped = sessions
            .iter()
            .all(|session| session.action == SessionAction::Skip);
        if payloads.contains_key(SESSION_INDEX_SOURCE) {
            let target_path =
                join_target(&target.codex_home, "session_index.jsonl", target.target_os)?;
            bridge_verification.session_index = Some(target_path.clone());
            let bytes = verified
                .planning_payloads
                .get(SESSION_INDEX_SOURCE)
                .ok_or_else(|| package_invalid("verified session index bytes are missing"))?;
            if let Some(operation) = plan_index_merge(
                SESSION_INDEX_SOURCE,
                target_path,
                bytes,
                &planned_rewrites,
                all_sessions_skipped,
                target.target_os,
            )? {
                operations.push(operation);
            }
        }
        if payloads.contains_key(THREAD_METADATA_SOURCE) {
            let target_path = find_state_database(&target.codex_home)?.ok_or_else(|| {
                RehomeError::new(
                    ErrorCode::CodexNotFound,
                    "target Codex state database was not found",
                )
            })?;
            bridge_verification.sqlite_database = Some(target_path.clone());
            let bytes = verified
                .planning_payloads
                .get(THREAD_METADATA_SOURCE)
                .ok_or_else(|| package_invalid("verified thread metadata bytes are missing"))?;
            let history_modes = sessions
                .iter()
                .filter_map(|session| {
                    verified
                        .planning_payloads
                        .get(&session.package_source)
                        .and_then(|bytes| session_history_mode(bytes))
                        .map(|mode| (session.target_task_id.to_string(), mode.to_owned()))
                })
                .collect::<BTreeMap<_, _>>();
            if let Some(operation) = plan_thread_metadata_merge(
                THREAD_METADATA_SOURCE,
                target_path,
                bytes,
                &planned_rewrites,
                &desired_thread_rollout_paths,
                &history_modes,
                all_sessions_skipped,
                target.target_os,
            )? {
                operations.push(operation);
            }
        }
    }

    if history_segments
        .iter()
        .any(|segment| segment.action != SessionAction::Skip)
    {
        let target_path = join_target(
            &target.codex_home,
            crate::core::history_projection::DATABASE,
            target.target_os,
        )?;
        let state = target_state(&target_path, target.target_os)?;
        operations.push(classify_bridge_change(
            crate::core::history_projection::OPERATION,
            target_path,
            state,
        ));
    }

    for (source, payload) in payloads {
        if consumed.contains(source) || is_package_only_metadata(source) {
            continue;
        }
        let target_path = codex_target_path(&target.codex_home, source, target.target_os)?;
        let operation = match plugin_decision_for_source(source, &plugin_root_decisions) {
            Some(disposition) => {
                classify_plugin_file(source, target_path, disposition, target.target_os)?
            }
            None => classify_file(
                source,
                target_path,
                payload,
                target.target_os,
                conflict_resolution,
            )?,
        };
        operations.push(operation);
    }

    operations.sort_by(|left, right| left.package_source.cmp(&right.package_source));
    sessions.sort_by_key(|session| session.source_task_id);
    validate_final_targets(
        &operations,
        &target.codex_home,
        projects_root,
        target.target_os,
    )?;
    let reference_rewrites = rewrites.into_values().collect::<Vec<_>>();
    let conflict_count = operations
        .iter()
        .filter(|operation| operation.action == ChangeKind::Conflict)
        .count() as u64;
    let required_bytes = operations
        .iter()
        .filter(|operation| matches!(operation.action, ChangeKind::Add | ChangeKind::Update))
        .filter_map(|operation| payloads.get(&operation.package_source))
        .try_fold(0_u64, |total, payload| {
            total
                .checked_add(payload.size_bytes)
                .ok_or_else(|| restore_failed("restore plan size exceeds the supported range"))
        })?;

    let mut plan = RestorePlan {
        plan_id: Uuid::nil(),
        package_path: package.package_path.clone(),
        package_id: package.manifest.package_id,
        archive_hash: package.archive_hash.clone(),
        target_codex_home: target.codex_home.clone(),
        projects_root: projects_root.to_path_buf(),
        operations,
        sessions,
        history_segments,
        reference_rewrites,
        bridge_verification,
        conflict_count,
        required_bytes,
    };
    let canonical = serde_json::to_vec(&plan)
        .map_err(|error| restore_failed(format!("could not seal restore plan: {error}")))?;
    plan.plan_id = Uuid::new_v5(&Uuid::NAMESPACE_OID, &canonical);
    crate::core::plan_store::store(&plan)?;
    Ok(plan)
}

fn validate_plan_inputs(
    package: &PackagePreview,
    target: &TargetInventory,
    projects_root: &Path,
) -> Result<(), RehomeError> {
    if !package.checksum_valid {
        return Err(RehomeError::new(
            ErrorCode::ChecksumMismatch,
            "package checksum validation did not pass",
        ));
    }
    if !is_target_absolute(&target.codex_home, target.target_os)?
        || !is_target_absolute(projects_root, target.target_os)?
    {
        return Err(restore_failed("restore target paths must be absolute"));
    }

    let mut project_ids = HashSet::new();
    for project in &package.manifest.projects {
        if !project_ids.insert(project.project_id) {
            return Err(package_invalid("manifest contains duplicate project IDs"));
        }
        validate_manifest_path(&project.archive_path)?;
        let expected = format!("projects/{}/files", project.project_id);
        if project.archive_path != expected {
            return Err(package_invalid(
                "manifest project path does not match its expected package prefix",
            ));
        }
        let normalized_name = normalize_entry(Path::new(&project.name))?;
        if normalized_name != project.name || normalized_name.contains('/') {
            return Err(package_invalid(
                "manifest project name is not a portable path component",
            ));
        }
    }

    let mut conversation_ids = HashSet::new();
    for conversation in &package.manifest.conversations {
        validate_manifest_path(&conversation.archive_path)?;
        if !conversation.archive_path.starts_with("codex/sessions/")
            && !conversation
                .archive_path
                .starts_with("codex/archived_sessions/")
        {
            return Err(package_invalid(
                "manifest conversation path is outside the expected Codex session prefixes",
            ));
        }
        if !conversation_ids.insert(conversation.task_id) {
            return Err(package_invalid(
                "manifest contains duplicate conversation IDs",
            ));
        }
    }
    Ok(())
}

fn validate_manifest_path(path: &str) -> Result<(), RehomeError> {
    let normalized = normalize_entry(Path::new(path))?;
    if normalized != path {
        return Err(package_invalid("manifest archive path is not normalized"));
    }
    Ok(())
}

fn classify_file(
    source: &str,
    target: PathBuf,
    payload: &VerifiedPayload,
    target_os: SourceOs,
    conflict_resolution: Option<FileConflictResolution>,
) -> Result<PlannedOperation, RehomeError> {
    let state = target_state(&target, target_os)?;
    let (action, expected_previous_hash) =
        classify_target_state(&state, &payload.content_hash, conflict_resolution);
    Ok(PlannedOperation {
        package_source: source.to_owned(),
        target,
        expected_previous_hash,
        action,
        rollback_required: matches!(action, ChangeKind::Add | ChangeKind::Update),
    })
}

fn plugin_root_decisions(
    payloads: &BTreeMap<String, VerifiedPayload>,
    codex_home: &Path,
    target_os: SourceOs,
) -> Result<Vec<PluginRootDecision>, RehomeError> {
    let mut candidates = BTreeMap::new();
    for source in payloads.keys() {
        let root = if let Some(root) = source.strip_suffix(MODERN_PLUGIN_MARKER_SUFFIX) {
            Some(root)
        } else if source.starts_with(PLUGIN_CACHE_PREFIX) && source.ends_with("/manifest.json") {
            source.rsplit_once('/').map(|(parent, _)| parent)
        } else {
            None
        };
        let Some(root) = root.filter(|root| {
            root.strip_prefix(PLUGIN_CACHE_PREFIX)
                .is_some_and(|relative| !relative.is_empty())
        }) else {
            continue;
        };
        candidates
            .entry(root.to_owned())
            .or_insert_with(|| source.clone());
    }

    let mut candidates = candidates.into_iter().collect::<Vec<_>>();
    candidates.sort_by(|left, right| {
        left.0
            .split('/')
            .count()
            .cmp(&right.0.split('/').count())
            .then(left.0.cmp(&right.0))
    });
    let mut selected: Vec<(String, String)> = Vec::new();
    for candidate in candidates {
        if selected.iter().any(|(root, _)| {
            candidate.0 == *root
                || candidate
                    .0
                    .strip_prefix(root)
                    .is_some_and(|suffix| suffix.starts_with('/'))
        }) {
            continue;
        }
        selected.push(candidate);
    }

    let mut decisions = Vec::new();
    for (archive_root, marker_source) in selected {
        let target_marker = codex_target_path(codex_home, &marker_source, target_os)?;
        let disposition = match target_state(&target_marker, target_os)? {
            TargetState::File(_) => PluginRootDisposition::Preserve,
            TargetState::Other => PluginRootDisposition::Conflict,
            TargetState::Missing => {
                let target_root = codex_target_path(codex_home, &archive_root, target_os)?;
                match fs::symlink_metadata(&target_root) {
                    Ok(_) => PluginRootDisposition::Conflict,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                    Err(error) => {
                        return Err(restore_failed(format!(
                            "could not inspect target plugin root {}: {error}",
                            target_root.display()
                        )))
                    }
                }
            }
        };
        decisions.push(PluginRootDecision {
            archive_root,
            disposition,
        });
    }
    Ok(decisions)
}

fn plugin_decision_for_source(
    source: &str,
    decisions: &[PluginRootDecision],
) -> Option<PluginRootDisposition> {
    decisions
        .iter()
        .find(|decision| {
            source
                .strip_prefix(&decision.archive_root)
                .is_some_and(|suffix| suffix.starts_with('/'))
        })
        .map(|decision| decision.disposition)
}

fn classify_plugin_file(
    source: &str,
    target: PathBuf,
    disposition: PluginRootDisposition,
    target_os: SourceOs,
) -> Result<PlannedOperation, RehomeError> {
    let state = target_state(&target, target_os)?;
    let (action, expected_previous_hash) = match (disposition, state) {
        (PluginRootDisposition::Preserve, TargetState::File(hash)) => {
            (ChangeKind::Preserve, Some(hash))
        }
        (PluginRootDisposition::Preserve, TargetState::Missing) => (ChangeKind::Preserve, None),
        (PluginRootDisposition::Preserve, TargetState::Other)
        | (PluginRootDisposition::Conflict, TargetState::Other)
        | (PluginRootDisposition::Conflict, TargetState::Missing) => (ChangeKind::Conflict, None),
        (PluginRootDisposition::Conflict, TargetState::File(hash)) => {
            (ChangeKind::Conflict, Some(hash))
        }
    };
    Ok(PlannedOperation {
        package_source: source.to_owned(),
        target,
        expected_previous_hash,
        action,
        rollback_required: false,
    })
}

fn plan_index_merge(
    source: &str,
    target: PathBuf,
    bytes: &[u8],
    rewrites: &[ReferenceRewrite],
    all_sessions_skipped: bool,
    target_os: SourceOs,
) -> Result<Option<PlannedOperation>, RehomeError> {
    let state = target_state(&target, target_os)?;
    if let TargetState::File(hash) = &state {
        let desired = rewrite_jsonl_payload(bytes, rewrites, source)?;
        let current = read_hashed_target(&target, hash)?;
        if all_sessions_skipped && jsonl_metadata_contains(&current, &desired)? {
            return Ok(None);
        }
    }
    Ok(Some(classify_bridge_change(source, target, state)))
}

#[allow(clippy::too_many_arguments)]
fn plan_thread_metadata_merge(
    source: &str,
    target: PathBuf,
    bytes: &[u8],
    rewrites: &[ReferenceRewrite],
    desired_rollout_paths: &BTreeMap<String, String>,
    history_modes: &BTreeMap<String, String>,
    all_sessions_skipped: bool,
    target_os: SourceOs,
) -> Result<Option<PlannedOperation>, RehomeError> {
    let state = target_state(&target, target_os)?;
    if let TargetState::File(hash) = &state {
        let desired = rewrite_metadata_document(
            bytes,
            rewrites,
            source,
            desired_rollout_paths,
            history_modes,
        )?;
        let metadata_ready = sqlite_threads_contain(&target, &desired)?;
        ensure_target_hash(&target, hash)?;
        if all_sessions_skipped && metadata_ready {
            return Ok(None);
        }
    }
    Ok(Some(classify_bridge_change(source, target, state)))
}

fn classify_bridge_change(source: &str, target: PathBuf, state: TargetState) -> PlannedOperation {
    let (action, expected_previous_hash) = match state {
        TargetState::Missing => (ChangeKind::Add, None),
        TargetState::File(hash) => (ChangeKind::Update, Some(hash)),
        TargetState::Other => (ChangeKind::Conflict, None),
    };
    PlannedOperation {
        package_source: source.to_owned(),
        target,
        expected_previous_hash,
        action,
        rollback_required: matches!(action, ChangeKind::Add | ChangeKind::Update),
    }
}

fn classify_target_state(
    state: &TargetState,
    incoming_hash: &str,
    conflict_resolution: Option<FileConflictResolution>,
) -> (ChangeKind, Option<String>) {
    match state {
        TargetState::Missing => (ChangeKind::Add, None),
        TargetState::File(hash) if hash.eq_ignore_ascii_case(incoming_hash) => {
            (ChangeKind::Unchanged, Some(hash.clone()))
        }
        TargetState::File(hash) => (
            match conflict_resolution {
                Some(FileConflictResolution::KeepExisting) => ChangeKind::Preserve,
                Some(FileConflictResolution::UsePackage) => ChangeKind::Update,
                None => ChangeKind::Conflict,
            },
            Some(hash.clone()),
        ),
        TargetState::Other => (ChangeKind::Conflict, None),
    }
}

fn target_state(path: &Path, target_os: SourceOs) -> Result<TargetState, RehomeError> {
    if let Some(parent) = path.parent() {
        validate_root_ancestry(parent, target_os)?;
    }
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            Ok(TargetState::Other)
        }
        Ok(_) => Ok(TargetState::File(hash_file(path)?)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(TargetState::Missing),
        Err(error) => Err(restore_failed(format!(
            "could not inspect restore target {}: {error}",
            path.display()
        ))),
    }
}

fn hash_file(path: &Path) -> Result<String, RehomeError> {
    let mut file = fs::File::open(path).map_err(|error| {
        restore_failed(format!(
            "could not read restore target {}: {error}",
            path.display()
        ))
    })?;
    let mut hasher = Sha256::new();
    io::copy(&mut file, &mut hasher).map_err(|error| {
        restore_failed(format!(
            "could not hash restore target {}: {error}",
            path.display()
        ))
    })?;
    Ok(format!("{:x}", hasher.finalize()))
}

fn codex_target_path(
    codex_home: &Path,
    source: &str,
    target_os: SourceOs,
) -> Result<PathBuf, RehomeError> {
    if let Some(relative) = source.strip_prefix("codex/") {
        return join_target(codex_home, relative, target_os);
    }
    if let Some(relative) = source.strip_prefix("agents/skills/") {
        let user_home = target_parent(codex_home, target_os)?;
        return join_target(&user_home, &format!(".agents/skills/{relative}"), target_os);
    }
    Err(package_invalid(
        "payload is outside the supported Codex and global agent package prefixes",
    ))
}

fn target_parent(path: &Path, target_os: SourceOs) -> Result<PathBuf, RehomeError> {
    let raw = target_path_text(path)?.trim_end_matches(['/', '\\']);
    let separator = match target_os {
        SourceOs::Windows => '\\',
        SourceOs::Macos => '/',
    };
    let parent = raw
        .rfind(separator)
        .map(|index| &raw[..index])
        .filter(|parent| !parent.is_empty())
        .ok_or_else(|| restore_failed("target Codex home has no user-home parent"))?;
    Ok(PathBuf::from(parent))
}

fn join_target(root: &Path, relative: &str, target_os: SourceOs) -> Result<PathBuf, RehomeError> {
    validate_manifest_path(relative)?;
    let root = target_path_text(root)?;
    let separator = match target_os {
        SourceOs::Windows => '\\',
        SourceOs::Macos => '/',
    };
    let root = root.trim_end_matches(['/', '\\']);
    let relative = relative.replace(['/', '\\'], &separator.to_string());
    Ok(PathBuf::from(format!("{root}{separator}{relative}")))
}

fn branch_session_target(
    original: &Path,
    derived_id: Uuid,
    target_os: SourceOs,
) -> Result<PathBuf, RehomeError> {
    let original = target_path_text(original)?;
    let separator = match target_os {
        SourceOs::Windows => '\\',
        SourceOs::Macos => '/',
    };
    let parent = original
        .rfind(separator)
        .map(|index| &original[..index])
        .ok_or_else(|| package_invalid("conversation target has no parent directory"))?;
    let filename = original.rsplit(separator).next().unwrap_or_default();
    let canonical_prefix = filename.strip_suffix(".jsonl").and_then(|stem| {
        let (index, _) = super::rollout::filename_identity(stem)?;
        stem.get(..index)
    });
    let name = canonical_prefix
        .map(|prefix| format!("{prefix}{derived_id}.jsonl"))
        .unwrap_or_else(|| format!("{derived_id}.jsonl"));
    Ok(PathBuf::from(format!("{parent}{separator}{name}")))
}

fn is_target_absolute(path: &Path, target_os: SourceOs) -> Result<bool, RehomeError> {
    let value = target_path_text(path)?;
    Ok(match target_os {
        SourceOs::Macos => value.starts_with('/'),
        SourceOs::Windows => {
            let bytes = value.as_bytes();
            let drive_absolute = bytes.len() >= 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && matches!(bytes[2], b'\\' | b'/');
            let unc_absolute = (value.starts_with(r"\\") || value.starts_with("//"))
                && value
                    .trim_start_matches(['/', '\\'])
                    .split(['/', '\\'])
                    .filter(|component| !component.is_empty())
                    .take(2)
                    .count()
                    == 2;
            drive_absolute || unc_absolute
        }
    })
}

fn target_path_text(path: &Path) -> Result<&str, RehomeError> {
    path.to_str().ok_or_else(|| {
        restore_failed("target path cannot be represented in Codex JSON metadata without loss")
    })
}

#[allow(clippy::too_many_arguments)]
fn plan_branch_session(
    package_id: Uuid,
    conversation: &crate::core::models::ConversationEntry,
    source_bytes: &SessionPayload,
    original_target: &Path,
    payloads: &BTreeMap<String, VerifiedPayload>,
    planning_payloads: &BTreeMap<String, Vec<u8>>,
    projects: &[crate::core::models::ProjectEntry],
    project_targets: &HashMap<Uuid, PathBuf>,
    target_conversations: &HashMap<Uuid, &crate::core::models::ConversationEntry>,
    source_ids: &HashSet<Uuid>,
    planned_ids: &HashSet<Uuid>,
    codex_home: &Path,
    target_os: SourceOs,
    lineage_rewrites: &[ReferenceRewrite],
) -> Result<SessionDecision, RehomeError> {
    let title = format!("{} · ReHome", conversation.title);
    for attempt in 0_u32.. {
        let candidate = derive_branch_id(package_id, conversation.task_id, attempt);
        if source_ids.contains(&candidate) || planned_ids.contains(&candidate) {
            continue;
        }
        if let Some(existing) = target_conversations.get(&candidate) {
            let existing_target = codex_target_path(codex_home, &existing.archive_path, target_os)?;
            let mut candidate_rewrites = conversation_rewrites(
                payloads,
                planning_payloads,
                conversation,
                projects,
                project_targets,
                Some((candidate, &title)),
                &existing_target,
            )?;
            candidate_rewrites.extend_from_slice(lineage_rewrites);
            let expected_hash = rewritten_content_hash(
                source_bytes,
                &candidate_rewrites,
                &conversation.archive_path,
            )?;
            if let TargetState::File(hash) = target_state(&existing_target, target_os)? {
                if hash.eq_ignore_ascii_case(&expected_hash) {
                    return Ok((
                        SessionAction::Skip,
                        candidate,
                        title,
                        existing_target,
                        Some(hash),
                        ChangeKind::Unchanged,
                        expected_hash,
                        candidate_rewrites,
                    ));
                }
            }
            continue;
        }

        let candidate_target = branch_session_target(original_target, candidate, target_os)?;
        let mut candidate_rewrites = conversation_rewrites(
            payloads,
            planning_payloads,
            conversation,
            projects,
            project_targets,
            Some((candidate, &title)),
            &candidate_target,
        )?;
        candidate_rewrites.extend_from_slice(lineage_rewrites);
        let expected_hash = rewritten_content_hash(
            source_bytes,
            &candidate_rewrites,
            &conversation.archive_path,
        )?;
        let state = target_state(&candidate_target, target_os)?;
        if let TargetState::File(hash) = &state {
            if hash.eq_ignore_ascii_case(&expected_hash) {
                return Ok((
                    SessionAction::Skip,
                    candidate,
                    title,
                    candidate_target,
                    Some(hash.clone()),
                    ChangeKind::Unchanged,
                    expected_hash,
                    candidate_rewrites,
                ));
            }
        }
        let (change, previous) = classify_target_state(&state, &expected_hash, None);
        return Ok((
            SessionAction::ImportAsBranch,
            candidate,
            title,
            candidate_target,
            previous,
            change,
            expected_hash,
            candidate_rewrites,
        ));
    }
    Err(restore_failed(
        "could not derive a collision-free conversation ID",
    ))
}

fn derive_branch_id(package_id: Uuid, source_task_id: Uuid, attempt: u32) -> Uuid {
    if attempt == 0 {
        Uuid::new_v5(&package_id, source_task_id.as_bytes())
    } else {
        Uuid::new_v5(
            &package_id,
            format!("{source_task_id}:{attempt}").as_bytes(),
        )
    }
}

fn conversation_rewrites(
    payloads: &BTreeMap<String, VerifiedPayload>,
    planning_payloads: &BTreeMap<String, Vec<u8>>,
    conversation: &crate::core::models::ConversationEntry,
    projects: &[crate::core::models::ProjectEntry],
    project_targets: &HashMap<Uuid, PathBuf>,
    branch: Option<(Uuid, &str)>,
    target_session: &Path,
) -> Result<Vec<ReferenceRewrite>, RehomeError> {
    let mut rewrites = BTreeMap::new();
    if let Some((target_task_id, target_title)) = branch {
        add_branch_rewrites(
            &mut rewrites,
            payloads,
            conversation,
            target_task_id,
            target_title,
        );
    }
    add_project_path_rewrites(
        &mut rewrites,
        payloads,
        planning_payloads,
        conversation,
        projects,
        project_targets,
    )?;
    add_session_path_rewrites(
        &mut rewrites,
        planning_payloads,
        conversation.task_id,
        target_session,
    )?;
    Ok(rewrites.into_values().collect())
}

fn rewritten_content_hash(
    bytes: &SessionPayload,
    rewrites: &[ReferenceRewrite],
    source: &str,
) -> Result<String, RehomeError> {
    bytes.rewritten_hash(rewrites, source)
}

pub(crate) fn rewrite_jsonl_payload(
    bytes: &[u8],
    rewrites: &[ReferenceRewrite],
    source: &str,
) -> Result<Vec<u8>, RehomeError> {
    // 仅去掉文件开头的 UTF-8 编码标记，保留正文中的同一字符。
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    let selected = rewrites
        .iter()
        .filter(|rewrite| rewrite.package_source == source)
        .collect::<Vec<_>>();
    if selected.is_empty() {
        return Ok(bytes.to_vec());
    }

    let text =
        std::str::from_utf8(bytes).map_err(|_| package_invalid("session payload is not UTF-8"))?;
    let mut output = Vec::with_capacity(bytes.len());
    for line in text.lines() {
        if line.is_empty() {
            output.push(b'\n');
            continue;
        }
        let mut value: serde_json::Value = serde_json::from_str(line)
            .map_err(|error| package_invalid(format!("session JSONL is invalid: {error}")))?;
        if source == SESSION_INDEX_SOURCE {
            rewrite_scoped_metadata_row(&mut value, &selected);
        } else {
            rewrite_json_value(&mut value, &selected);
        }
        serde_json::to_writer(&mut output, &value)
            .map_err(|error| package_invalid(format!("could not encode session JSONL: {error}")))?;
        output.push(b'\n');
    }
    Ok(output)
}

fn rewrite_scoped_metadata_row(value: &mut serde_json::Value, rewrites: &[&ReferenceRewrite]) {
    let Some(source_id) = metadata_id(value) else {
        return;
    };
    let scoped = rewrites
        .iter()
        .copied()
        .filter(|rewrite| rewrite.source_task_id.to_string() == source_id)
        .collect::<Vec<_>>();
    rewrite_json_value(value, &scoped);
}

fn rewrite_json_value(value: &mut serde_json::Value, rewrites: &[&ReferenceRewrite]) {
    let Some(object) = value.as_object_mut() else {
        return;
    };
    match object.get("type").and_then(serde_json::Value::as_str) {
        Some("session_meta") => {
            if let Some(payload) = object.get_mut("payload") {
                rewrite_known_metadata_fields(payload, rewrites, true);
                rewrite_lineage_fields(payload, rewrites);
            }
        }
        Some("turn_context") => {
            if let Some(payload) = object.get_mut("payload") {
                rewrite_known_metadata_fields(payload, rewrites, false);
            }
        }
        Some("event_msg") => {
            if let Some(payload) = object.get_mut("payload") {
                if matches!(
                    payload.get("type").and_then(serde_json::Value::as_str),
                    Some("item_started" | "item_completed")
                ) {
                    // Canonical item lifecycle ownership is metadata; the item
                    // itself (including user text and tool output) is not.
                    if let Some(id) = payload.get("thread_id").and_then(serde_json::Value::as_str) {
                        if let Some(rewrite) = rewrites.iter().find(|r| {
                            r.kind == ReferenceRewriteKind::ConversationId
                                && r.source_task_id.to_string() == id
                                && r.from == id
                        }) {
                            payload["thread_id"] = serde_json::Value::String(rewrite.to.clone());
                        }
                    }
                }
                let owned_settings = payload.get("type").and_then(serde_json::Value::as_str)
                    == Some("thread_settings_applied")
                    && payload
                        .get("thread_id")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|id| {
                            rewrites
                                .iter()
                                .any(|rewrite| rewrite.source_task_id.to_string() == id)
                        });
                if owned_settings {
                    // Copied history can contain snapshots owned by another thread.
                    // Only the current thread's settings participate in resume.
                    rewrite_known_metadata_fields(payload, rewrites, true);
                }
            }
        }
        Some(_) => {}
        None => rewrite_known_metadata_fields(value, rewrites, true),
    }
}

fn rewrite_lineage_fields(value: &mut serde_json::Value, rewrites: &[&ReferenceRewrite]) {
    for field in ["forked_from_id", "session_id"] {
        if let Some(text) = value.get(field).and_then(serde_json::Value::as_str) {
            if let Some(rewrite) = rewrites
                .iter()
                .find(|r| r.kind == ReferenceRewriteKind::LineageId && r.from == text)
            {
                value[field] = serde_json::Value::String(rewrite.to.clone());
            }
        }
    }
    if let Some(base) = value.get_mut("history_base").filter(|v| v.is_object()) {
        if let Some(id) = base.get("thread_id").and_then(serde_json::Value::as_str) {
            if let Some(rewrite) = rewrites
                .iter()
                .find(|r| r.kind == ReferenceRewriteKind::LineageId && r.from == id)
            {
                base["thread_id"] = serde_json::Value::String(rewrite.to.clone());
            }
        }
        if let Some(offset) = base
            .get("end_byte_offset")
            .and_then(serde_json::Value::as_u64)
        {
            if let Some(to) = rewrites
                .iter()
                .find(|r| {
                    r.kind == ReferenceRewriteKind::LineageOffset && r.from == offset.to_string()
                })
                .and_then(|r| r.to.parse::<u64>().ok())
            {
                base["end_byte_offset"] = to.into();
            }
        }
    }
}

fn rewrite_known_metadata_fields(
    value: &mut serde_json::Value,
    rewrites: &[&ReferenceRewrite],
    include_identity: bool,
) {
    if let Some(values) = value.as_array_mut() {
        for value in values {
            rewrite_known_metadata_fields(value, rewrites, include_identity);
        }
        return;
    }
    let Some(object) = value.as_object_mut() else {
        return;
    };
    for (field, value) in object {
        if is_workspace_roots_field(field)
            && rewrites
                .iter()
                .any(|r| r.kind == ReferenceRewriteKind::WorkspaceRoot)
        {
            if let Some(roots) = value.as_array_mut() {
                let mut mapped = Vec::new();
                for root in roots.iter().filter_map(serde_json::Value::as_str) {
                    if let Some(root) = map_workspace_root(root, rewrites) {
                        let root = serde_json::Value::String(root);
                        if !mapped.contains(&root) {
                            mapped.push(root);
                        }
                    }
                }
                // Never guess paths for folders absent from the migration. An
                // explicit empty list is supported by Codex and avoids restoring
                // stale roots or granting access to unrelated target folders.
                *roots = mapped;
            }
            continue;
        }
        if !matches!(
            field.as_str(),
            "message" | "messages" | "content" | "text" | "input" | "output" | "instructions"
        ) {
            rewrite_known_metadata_fields(value, rewrites, include_identity);
        }
        let Some(text) = value.as_str() else {
            continue;
        };
        if let Some(rewrite) = rewrites.iter().find(|rewrite| {
            text == rewrite.from
                && match rewrite.kind {
                    ReferenceRewriteKind::LineageId | ReferenceRewriteKind::LineageOffset => false,
                    ReferenceRewriteKind::ConversationId => {
                        include_identity
                            && matches!(
                                field.as_str(),
                                "id" | "thread_id" | "conversation_id" | "session_id"
                            )
                    }
                    ReferenceRewriteKind::ConversationTitle => include_identity && field == "title",
                    ReferenceRewriteKind::ProjectPath => {
                        matches!(
                            field.as_str(),
                            "project" | "project_path" | "cwd" | "path" | "workspace_root"
                        )
                    }
                    ReferenceRewriteKind::WorkspaceRoot => false,
                    ReferenceRewriteKind::SessionPath => {
                        matches!(field.as_str(), "rollout" | "rollout_path")
                    }
                }
        }) {
            *value = serde_json::Value::String(rewrite.to.clone());
        }
    }
}

fn is_workspace_roots_field(field: &str) -> bool {
    matches!(
        field,
        "runtime_workspace_roots" | "runtimeWorkspaceRoots" | "workspace_roots" | "workspaceRoots"
    )
}

pub(crate) fn workspace_roots_are_mapped(
    record: &serde_json::Value,
    task_id: Uuid,
    rewrites: &[&ReferenceRewrite],
) -> bool {
    if !rewrites
        .iter()
        .any(|r| r.kind == ReferenceRewriteKind::WorkspaceRoot)
    {
        return true;
    }
    let metadata = match record.get("type").and_then(serde_json::Value::as_str) {
        Some("session_meta" | "turn_context") => record.get("payload"),
        Some("event_msg") => record.get("payload").filter(|p| {
            p.get("type").and_then(serde_json::Value::as_str) == Some("thread_settings_applied")
                && p.get("thread_id").and_then(serde_json::Value::as_str)
                    == Some(task_id.to_string().as_str())
        }),
        None => Some(record),
        Some(_) => None,
    };
    fn check(value: &serde_json::Value, rewrites: &[&ReferenceRewrite]) -> bool {
        match value {
            serde_json::Value::Object(object) => object.iter().all(|(field, value)| {
                if is_workspace_roots_field(field) {
                    value.is_null()
                        || value.as_array().is_some_and(|roots| {
                            roots.iter().all(|root| {
                                root.as_str().is_some_and(|root| {
                                    rewrites.iter().any(|r| {
                                        r.kind == ReferenceRewriteKind::WorkspaceRoot
                                            && workspace_relative_parts(root, &r.to).is_some()
                                    })
                                })
                            })
                        })
                } else {
                    matches!(
                        field.as_str(),
                        "message"
                            | "messages"
                            | "content"
                            | "text"
                            | "input"
                            | "output"
                            | "instructions"
                    ) || check(value, rewrites)
                }
            }),
            serde_json::Value::Array(values) => values.iter().all(|v| check(v, rewrites)),
            _ => true,
        }
    }
    metadata.is_none_or(|m| check(m, rewrites))
}

pub(crate) fn map_workspace_root(root: &str, rewrites: &[&ReferenceRewrite]) -> Option<String> {
    rewrites
        .iter()
        .filter(|r| r.kind == ReferenceRewriteKind::WorkspaceRoot)
        .filter_map(|r| workspace_relative_parts(root, &r.from).map(|suffix| (r, suffix)))
        .filter(|(r, suffix)| {
            if suffix.is_empty() {
                return true;
            }
            let relative = suffix.join("/");
            !relative.contains('\0')
                && (!is_windows_path(&r.to)
                    || normalize_entry(Path::new(&relative))
                        .is_ok_and(|normalized| normalized == relative))
        })
        .max_by_key(|(r, _)| r.from.len())
        .map(|(r, suffix)| {
            let separator = if is_windows_path(&r.to) { "\\" } else { "/" };
            if suffix.is_empty() {
                r.to.clone()
            } else {
                format!(
                    "{}{}{}",
                    r.to.trim_end_matches(['/', '\\']),
                    separator,
                    suffix.join(separator)
                )
            }
        })
}

fn is_windows_path(path: &str) -> bool {
    path.starts_with(r"\\")
        || path.starts_with("//")
        || is_windows_drive_path(&path.replace('/', "\\"))
}

// Parse using the source path's syntax, not the host OS. In particular a Unix
// backslash is a literal name, Windows comparisons ignore ASCII case, and a
// sibling with a matching text prefix is not a descendant. Reject traversal.
fn workspace_relative_parts(path: &str, base: &str) -> Option<Vec<String>> {
    let windows = is_windows_path(base);
    if windows != is_windows_path(path) || !looks_like_absolute_path(path) {
        return None;
    }
    let split = |value: &str| {
        let value = if windows {
            let value = value.replace('\\', "/");
            if let Some(body) = value.strip_prefix("//?/UNC/") {
                format!("//{body}")
            } else {
                value.strip_prefix("//?/").unwrap_or(&value).to_owned()
            }
        } else {
            value.to_owned()
        };
        let parts = value
            .split('/')
            .filter(|s| !s.is_empty() && *s != ".")
            .map(str::to_owned)
            .collect::<Vec<_>>();
        (!parts.iter().any(|s| s == "..")).then_some(parts)
    };
    let path = split(path)?;
    let base = split(base)?;
    if path.len() < base.len()
        || !path.iter().zip(&base).all(|(a, b)| {
            if windows {
                a.eq_ignore_ascii_case(b)
            } else {
                a == b
            }
        })
    {
        return None;
    }
    Some(path[base.len()..].to_vec())
}

fn rewrite_metadata_document(
    bytes: &[u8],
    rewrites: &[ReferenceRewrite],
    source: &str,
    desired_rollout_paths: &BTreeMap<String, String>,
    history_modes: &BTreeMap<String, String>,
) -> Result<serde_json::Value, RehomeError> {
    let selected = rewrites
        .iter()
        .filter(|rewrite| rewrite.package_source == source)
        .collect::<Vec<_>>();
    let mut value: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|error| package_invalid(format!("bridge metadata JSON is invalid: {error}")))?;
    match &mut value {
        serde_json::Value::Array(values) => {
            for value in values {
                rewrite_scoped_metadata_row(value, &selected);
                set_desired_rollout_path(value, desired_rollout_paths);
                set_desired_history_mode(value, history_modes);
            }
        }
        serde_json::Value::Object(_) => {
            rewrite_scoped_metadata_row(&mut value, &selected);
            set_desired_rollout_path(&mut value, desired_rollout_paths);
            set_desired_history_mode(&mut value, history_modes);
        }
        _ => return Err(package_invalid("bridge metadata JSON has an invalid shape")),
    }
    Ok(value)
}

fn set_desired_history_mode(
    value: &mut serde_json::Value,
    history_modes: &BTreeMap<String, String>,
) {
    let desired = metadata_id(value)
        .and_then(|id| history_modes.get(id))
        .cloned();
    if let (Some(object), Some(desired)) = (value.as_object_mut(), desired) {
        object.insert(
            "history_mode".to_owned(),
            serde_json::Value::String(desired),
        );
    }
}

fn set_desired_rollout_path(
    value: &mut serde_json::Value,
    desired_rollout_paths: &BTreeMap<String, String>,
) {
    let desired = metadata_id(value)
        .and_then(|id| desired_rollout_paths.get(id))
        .cloned();
    if let (Some(object), Some(desired)) = (value.as_object_mut(), desired) {
        object.insert(
            "rollout_path".to_owned(),
            serde_json::Value::String(desired),
        );
    }
}

fn read_hashed_target(path: &Path, expected_hash: &str) -> Result<Vec<u8>, RehomeError> {
    let bytes = fs::read(path).map_err(|error| {
        restore_failed(format!(
            "could not read restore target {}: {error}",
            path.display()
        ))
    })?;
    let actual_hash = format!("{:x}", Sha256::digest(&bytes));
    if !actual_hash.eq_ignore_ascii_case(expected_hash) {
        return Err(restore_failed(format!(
            "restore target changed while it was being planned: {}",
            path.display()
        )));
    }
    Ok(bytes)
}

fn ensure_target_hash(path: &Path, expected_hash: &str) -> Result<(), RehomeError> {
    let actual_hash = hash_file(path)?;
    if !actual_hash.eq_ignore_ascii_case(expected_hash) {
        return Err(restore_failed(format!(
            "restore target changed while it was being planned: {}",
            path.display()
        )));
    }
    Ok(())
}

fn jsonl_metadata_contains(current: &[u8], desired: &[u8]) -> Result<bool, RehomeError> {
    let (desired, _) = jsonl_metadata_by_id(desired, true)?;
    let (current, current_has_duplicates) = jsonl_metadata_by_id(current, false)?;
    if current_has_duplicates {
        return Ok(false);
    }
    Ok(desired.iter().all(|(id, desired_value)| {
        current
            .get(id)
            .is_some_and(|current_value| metadata_fields_match(current_value, desired_value))
    }))
}

fn metadata_fields_match(current: &serde_json::Value, desired: &serde_json::Value) -> bool {
    match (current.as_object(), desired.as_object()) {
        (Some(current), Some(desired)) => desired
            .iter()
            .all(|(field, value)| current.get(field) == Some(value)),
        _ => current == desired,
    }
}

fn jsonl_metadata_by_id(
    bytes: &[u8],
    package_metadata: bool,
) -> Result<(BTreeMap<String, serde_json::Value>, bool), RehomeError> {
    let text = std::str::from_utf8(bytes).map_err(|_| {
        if package_metadata {
            package_invalid("session index is not UTF-8")
        } else {
            restore_failed("target session index is not UTF-8")
        }
    })?;
    let mut records = BTreeMap::new();
    let mut has_duplicates = false;
    for line in text.lines().filter(|line| !line.is_empty()) {
        let value: serde_json::Value = serde_json::from_str(line).map_err(|error| {
            if package_metadata {
                package_invalid(format!("session index JSONL is invalid: {error}"))
            } else {
                restore_failed(format!("target session index JSONL is invalid: {error}"))
            }
        })?;
        let id = metadata_id(&value).ok_or_else(|| {
            if package_metadata {
                package_invalid("session index entry is missing its conversation ID")
            } else {
                restore_failed("target session index entry is missing its conversation ID")
            }
        })?;
        if records.insert(id.to_owned(), value).is_some() {
            if package_metadata {
                return Err(package_invalid(
                    "session index contains duplicate conversation IDs",
                ));
            }
            has_duplicates = true;
        }
    }
    Ok((records, has_duplicates))
}

fn metadata_id(value: &serde_json::Value) -> Option<&str> {
    let object = value.as_object()?;
    ["id", "thread_id", "conversation_id"]
        .iter()
        .find_map(|field| object.get(*field).and_then(serde_json::Value::as_str))
}

fn sqlite_threads_contain(
    database: &Path,
    desired: &serde_json::Value,
) -> Result<bool, RehomeError> {
    let rows = desired
        .as_array()
        .ok_or_else(|| package_invalid("thread metadata must be a JSON array"))?;
    let connection = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|error| {
            restore_failed(format!(
                "could not open target Codex state database {}: {error}",
                database.display()
            ))
        })?;
    let columns = sqlite_thread_columns(&connection)?;
    if !columns.contains("id") {
        return Ok(false);
    }

    for desired_row in rows {
        let mut object = desired_row
            .as_object()
            .ok_or_else(|| package_invalid("thread metadata row must be a JSON object"))?
            .clone();
        if let Some(source) = object
            .get(crate::core::projects::DESCRIPTOR)
            .and_then(|d| d.get("source_id"))
            .and_then(serde_json::Value::as_str)
        {
            let id = crate::core::projects::target_id(source);
            object.insert("project_id".into(), serde_json::Value::String(id));
            if !crate::core::projects::verify_restored(&connection, &object)? {
                return Ok(false);
            }
        } else {
            object.remove("project_id");
        }
        let id = metadata_id(desired_row)
            .ok_or_else(|| package_invalid("thread metadata row is missing its conversation ID"))?;
        if object.contains_key("rollout_path") && !columns.contains("rollout_path") {
            return Ok(false);
        }
        if object
            .get("history_mode")
            .and_then(serde_json::Value::as_str)
            == Some("paginated")
            && !columns.contains("history_mode")
        {
            return Ok(false);
        }
        let compared_columns = object
            .keys()
            .filter(|column| columns.contains(column.as_str()))
            .cloned()
            .collect::<Vec<_>>();
        let projection = compared_columns
            .iter()
            .map(|column| quote_sql_identifier(column))
            .collect::<Vec<_>>()
            .join(", ");
        let query = format!("SELECT {projection} FROM threads WHERE id = ?1");
        let mut statement = connection.prepare(&query).map_err(|error| {
            restore_failed(format!(
                "could not inspect target Codex thread {id}: {error}"
            ))
        })?;
        let mut query_rows = statement.query([id]).map_err(|error| {
            restore_failed(format!("could not query target Codex thread {id}: {error}"))
        })?;
        let Some(current_row) = query_rows.next().map_err(|error| {
            restore_failed(format!("could not read target Codex thread {id}: {error}"))
        })?
        else {
            return Ok(false);
        };
        for (index, column) in compared_columns.iter().enumerate() {
            let current = sqlite_value_as_json(current_row.get_ref(index).map_err(|error| {
                restore_failed(format!("could not read target Codex thread field: {error}"))
            })?);
            if object.get(column) != Some(&current) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn sqlite_thread_columns(connection: &Connection) -> Result<HashSet<String>, RehomeError> {
    let mut statement = connection
        .prepare("PRAGMA table_info(threads)")
        .map_err(|error| restore_failed(format!("could not inspect target threads: {error}")))?;
    let names = statement
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|error| restore_failed(format!("could not inspect target threads: {error}")))?;
    let mut columns = HashSet::new();
    for name in names {
        columns.insert(name.map_err(|error| {
            restore_failed(format!("could not read target thread schema: {error}"))
        })?);
    }
    Ok(columns)
}

fn quote_sql_identifier(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}

fn sqlite_value_as_json(value: ValueRef<'_>) -> serde_json::Value {
    match value {
        ValueRef::Null => serde_json::Value::Null,
        ValueRef::Integer(value) => serde_json::Value::from(value),
        ValueRef::Real(value) => serde_json::Value::from(value),
        ValueRef::Text(value) => {
            serde_json::Value::String(String::from_utf8_lossy(value).into_owned())
        }
        ValueRef::Blob(value) => serde_json::Value::String(
            value
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>(),
        ),
    }
}

/// Allocate from package identity only, so preview, registration and retries agree.
/// Reserve every original name before adding suffixes, including names that look generated.
pub(crate) fn project_directory_names(
    projects: &[ProjectEntry],
    target_os: SourceOs,
) -> BTreeMap<Uuid, String> {
    let mut counts = HashMap::new();
    for project in projects {
        *counts
            .entry(normalize_target_component(&project.name, target_os))
            .or_insert(0_usize) += 1;
    }
    let mut reserved = counts.keys().cloned().collect::<HashSet<_>>();
    let mut ordered = projects.iter().collect::<Vec<_>>();
    ordered.sort_by_key(|project| project.project_id);
    let mut names = BTreeMap::new();
    for project in ordered {
        let key = normalize_target_component(&project.name, target_os);
        let name = if counts[&key] == 1 {
            project.name.clone()
        } else {
            // Limit the added component even when the original name is near the filesystem limit.
            let prefix = project.name.chars().take(32).collect::<String>();
            let base = format!("{prefix}-{}", project.project_id);
            let mut candidate = base.clone();
            let mut suffix = 2_u64;
            while !reserved.insert(normalize_target_component(&candidate, target_os)) {
                candidate = format!("{base}-{suffix}");
                suffix += 1;
            }
            candidate
        };
        names.insert(project.project_id, name);
    }
    names
}

fn normalize_target_component(component: &str, target_os: SourceOs) -> String {
    let normalized = component.nfc().collect::<String>();
    if matches!(target_os, SourceOs::Windows | SourceOs::Macos) {
        normalized
            .chars()
            .flat_map(char::to_lowercase)
            .collect::<String>()
            .nfc()
            .collect()
    } else {
        normalized
    }
}

fn target_path_key(path: &Path, target_os: SourceOs) -> Result<Vec<String>, RehomeError> {
    let text = match target_os {
        SourceOs::Windows => crate::core::paths::codex_project_path(path)?,
        SourceOs::Macos => target_path_text(path)?.to_owned(),
    };
    Ok(text
        .replace('\\', "/")
        .split('/')
        .filter(|component| !component.is_empty())
        .map(|component| normalize_target_component(component, target_os))
        .collect())
}

fn path_keys_overlap(left: &[String], right: &[String]) -> bool {
    left.starts_with(right) || right.starts_with(left)
}

fn validate_root_separation(
    codex_home: &Path,
    projects_root: &Path,
    target_os: SourceOs,
) -> Result<(), RehomeError> {
    let codex_key = target_path_key(codex_home, target_os)?;
    let projects_key = target_path_key(projects_root, target_os)?;
    if path_keys_overlap(&codex_key, &projects_key) {
        return Err(restore_failed(
            "projects root and Codex home overlap on the target platform",
        ));
    }
    Ok(())
}

fn validate_final_targets(
    operations: &[PlannedOperation],
    codex_home: &Path,
    projects_root: &Path,
    target_os: SourceOs,
) -> Result<(), RehomeError> {
    validate_root_separation(codex_home, projects_root, target_os)?;
    let mut targets: Vec<(Vec<String>, &str)> = Vec::new();
    for operation in operations {
        let key = target_path_key(&operation.target, target_os)?;
        if let Some((_, source)) = targets
            .iter()
            .find(|(existing, _)| path_keys_overlap(existing, &key))
        {
            return Err(restore_failed(format!(
                "restore targets overlap after target-platform normalization: {source} and {}",
                operation.package_source
            )));
        }
        targets.push((key, operation.package_source.as_str()));
    }
    Ok(())
}

fn validate_root_ancestry(path: &Path, target_os: SourceOs) -> Result<(), RehomeError> {
    if target_os != current_source_os() {
        return Ok(());
    }
    for ancestor in path.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(metadata) if metadata_is_link_or_reparse(&metadata) => {
                return Err(restore_failed(format!(
                    "restore target ancestry contains a symbolic link or reparse point: {}",
                    ancestor.display()
                )));
            }
            Ok(metadata) if !metadata.is_dir() => {
                return Err(restore_failed(format!(
                    "restore target ancestor is not a directory: {}",
                    ancestor.display()
                )));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(restore_failed(format!(
                    "could not inspect restore target ancestor {}: {error}",
                    ancestor.display()
                )));
            }
        }
    }
    Ok(())
}

fn current_source_os() -> SourceOs {
    if cfg!(target_os = "macos") {
        SourceOs::Macos
    } else {
        SourceOs::Windows
    }
}

#[cfg(windows)]
fn metadata_is_link_or_reparse(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_type().is_symlink()
        || metadata.file_attributes()
            & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
            != 0
}

#[cfg(not(windows))]
fn metadata_is_link_or_reparse(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

fn add_branch_rewrites(
    rewrites: &mut RewriteMap,
    payloads: &BTreeMap<String, VerifiedPayload>,
    conversation: &crate::core::models::ConversationEntry,
    target_task_id: Uuid,
    target_title: &str,
) {
    for source in reference_sources(payloads, &conversation.archive_path) {
        insert_rewrite(
            rewrites,
            conversation.task_id,
            source.clone(),
            ReferenceRewriteKind::ConversationId,
            conversation.task_id.to_string(),
            target_task_id.to_string(),
        );
        insert_rewrite(
            rewrites,
            conversation.task_id,
            source,
            ReferenceRewriteKind::ConversationTitle,
            conversation.title.clone(),
            target_title.to_owned(),
        );
    }
}

fn add_project_path_rewrites(
    rewrites: &mut RewriteMap,
    payloads: &BTreeMap<String, VerifiedPayload>,
    planning_payloads: &BTreeMap<String, Vec<u8>>,
    conversation: &crate::core::models::ConversationEntry,
    projects: &[crate::core::models::ProjectEntry],
    project_targets: &HashMap<Uuid, PathBuf>,
) -> Result<(), RehomeError> {
    let primary_project = projects
        .iter()
        .find(|project| Some(project.project_id) == conversation.project_id);
    // These mappings are scoped to one conversation but cover every selected
    // project, so secondary workspaces do not collapse into its primary project.
    for source in reference_sources(payloads, &conversation.archive_path) {
        for project in projects {
            // Two package projects can have the same source root. Only the
            // conversation's explicit primary association resolves that alias.
            if primary_project.is_some_and(|primary| {
                primary.project_id != project.project_id
                    && workspace_relative_parts(&project.source_path, &primary.source_path)
                        .is_some_and(|suffix| suffix.is_empty())
            }) {
                continue;
            }
            let target = project_targets
                .get(&project.project_id)
                .ok_or_else(|| package_invalid("workspace project target is missing"))?;
            insert_rewrite(
                rewrites,
                conversation.task_id,
                source.clone(),
                ReferenceRewriteKind::WorkspaceRoot,
                project.source_path.clone(),
                crate::core::paths::codex_project_path(target)?.to_owned(),
            );
        }
    }
    let Some(project_id) = conversation.project_id else {
        return Ok(());
    };
    let project = projects
        .iter()
        .find(|project| project.project_id == project_id)
        .ok_or_else(|| package_invalid("conversation references an unknown package project"))?;
    let target = project_targets
        .get(&project_id)
        .ok_or_else(|| package_invalid("conversation project target is missing"))?;
    let target = crate::core::paths::codex_project_path(target)?;
    for source in reference_sources(payloads, &conversation.archive_path) {
        let mut source_paths = BTreeSet::new();
        for source_path in windows_source_path_variants(&project.source_path) {
            source_paths.insert(source_path);
        }
        let bytes = planning_payloads.get(&source).ok_or_else(|| {
            package_invalid(format!("verified payload bytes are missing for {source}"))
        })?;
        let metadata_paths = if source == conversation.archive_path {
            session_project_paths(bytes, &source)?
        } else {
            metadata_project_paths(bytes, &source, conversation.task_id)?
        };
        for source_path in metadata_paths {
            for source_path in windows_source_path_variants(&source_path) {
                source_paths.insert(source_path);
            }
        }
        for source_path in source_paths {
            if !projects
                .iter()
                .any(|p| workspace_relative_parts(&source_path, &p.source_path).is_some())
            {
                // Legacy packages can associate a cwd spelling that differs from
                // the manifest's source path. Preserve that established binding.
                insert_rewrite(
                    rewrites,
                    conversation.task_id,
                    source.clone(),
                    ReferenceRewriteKind::WorkspaceRoot,
                    source_path.clone(),
                    target.to_owned(),
                );
            }
            let workspace_mappings = rewrites
                .values()
                .filter(|r| {
                    r.source_task_id == conversation.task_id
                        && r.package_source == source
                        && r.kind == ReferenceRewriteKind::WorkspaceRoot
                })
                .collect::<Vec<_>>();
            let mapped_target = map_workspace_root(&source_path, &workspace_mappings)
                .unwrap_or_else(|| target.to_owned());
            insert_rewrite(
                rewrites,
                conversation.task_id,
                source.clone(),
                ReferenceRewriteKind::ProjectPath,
                source_path,
                mapped_target,
            );
        }
    }
    Ok(())
}

fn add_session_path_rewrites(
    rewrites: &mut RewriteMap,
    planning_payloads: &BTreeMap<String, Vec<u8>>,
    source_task_id: Uuid,
    target_session: &Path,
) -> Result<(), RehomeError> {
    let target = target_path_text(target_session)?.to_owned();
    for source in [SESSION_INDEX_SOURCE, THREAD_METADATA_SOURCE] {
        let Some(bytes) = planning_payloads.get(source) else {
            continue;
        };
        for source_rollout in metadata_rollout_paths(bytes, source, source_task_id)? {
            for source_path in windows_source_path_variants(&source_rollout) {
                insert_rewrite(
                    rewrites,
                    source_task_id,
                    source.to_owned(),
                    ReferenceRewriteKind::SessionPath,
                    source_path,
                    target.clone(),
                );
            }
        }
    }
    Ok(())
}

fn windows_source_path_variants(path: &str) -> Vec<String> {
    let backslash = path.replace('/', "\\");
    let (body, is_unc) = if let Some(body) = backslash.strip_prefix(r"\\?\UNC\") {
        (body, true)
    } else if let Some(body) = backslash.strip_prefix(r"\\?\") {
        (body, false)
    } else if let Some(body) = backslash.strip_prefix(r"\\") {
        (body, true)
    } else if is_windows_drive_path(&backslash) {
        (backslash.as_str(), false)
    } else {
        return vec![path.to_owned()];
    };

    let mut variants = std::collections::BTreeSet::new();
    if is_unc {
        let body = body.trim_start_matches('\\');
        variants.insert(format!(r"\\{body}"));
        variants.insert(format!("//{}", body.replace('\\', "/")));
        variants.insert(format!(r"\\?\UNC\{body}"));
    } else if is_windows_drive_path(body) {
        variants.insert(body.to_owned());
        variants.insert(body.replace('\\', "/"));
        variants.insert(format!(r"\\?\{body}"));
    } else {
        variants.insert(path.to_owned());
    }
    variants.into_iter().collect()
}

fn is_windows_drive_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\'
}

fn metadata_rollout_paths(
    bytes: &[u8],
    source: &str,
    source_task_id: Uuid,
) -> Result<Vec<String>, RehomeError> {
    let values = metadata_rows(bytes, source)?;
    let source_task_id = source_task_id.to_string();
    Ok(values
        .iter()
        .filter(|value| metadata_id(value) == Some(source_task_id.as_str()))
        .filter_map(|value| {
            value
                .as_object()
                .and_then(|object| object.get("rollout_path"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .collect())
}

fn metadata_project_paths(
    bytes: &[u8],
    source: &str,
    source_task_id: Uuid,
) -> Result<Vec<String>, RehomeError> {
    let source_task_id = source_task_id.to_string();
    let mut paths = BTreeSet::new();
    for value in metadata_rows(bytes, source)?
        .iter()
        .filter(|value| metadata_id(value) == Some(source_task_id.as_str()))
    {
        collect_metadata_project_paths(value, &mut paths);
    }
    Ok(paths.into_iter().collect())
}

fn session_project_paths(bytes: &[u8], source: &str) -> Result<Vec<String>, RehomeError> {
    let text =
        std::str::from_utf8(bytes).map_err(|_| package_invalid("session payload is not UTF-8"))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut paths = BTreeSet::new();
    let task_id = parse_session_metadata(bytes).map(|m| m.task_id);
    for line in text.lines().filter(|line| !line.is_empty()) {
        let value: serde_json::Value = serde_json::from_str(line).map_err(|error| {
            package_invalid(format!("session JSONL is invalid for {source}: {error}"))
        })?;
        collect_session_project_paths(&value, task_id, &mut paths);
    }
    Ok(paths.into_iter().collect())
}

pub(crate) fn collect_session_project_paths(
    value: &serde_json::Value,
    task_id: Option<Uuid>,
    paths: &mut BTreeSet<String>,
) {
    match value.get("type").and_then(serde_json::Value::as_str) {
        Some("session_meta" | "turn_context") => {
            if let Some(payload) = value.get("payload") {
                collect_metadata_project_paths(payload, paths);
            }
        }
        Some("event_msg") => {
            if let Some(payload) = value.get("payload") {
                if payload.get("type").and_then(serde_json::Value::as_str)
                    == Some("thread_settings_applied")
                    && payload
                        .get("thread_id")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|id| task_id.is_some_and(|task| task.to_string() == id))
                {
                    if let Some(settings) = payload.get("thread_settings") {
                        collect_metadata_project_paths(settings, paths);
                    }
                }
            }
        }
        None => collect_metadata_project_paths(value, paths),
        Some(_) => {}
    }
}

fn metadata_rows(bytes: &[u8], source: &str) -> Result<Vec<serde_json::Value>, RehomeError> {
    if source == SESSION_INDEX_SOURCE {
        let text = std::str::from_utf8(bytes)
            .map_err(|_| package_invalid("session index is not UTF-8"))?;
        Ok(text
            .lines()
            .filter(|line| !line.is_empty())
            .map(|line| {
                serde_json::from_str(line).map_err(|error| {
                    package_invalid(format!("session index JSONL is invalid: {error}"))
                })
            })
            .collect::<Result<Vec<serde_json::Value>, RehomeError>>()?)
    } else {
        Ok(serde_json::from_slice::<serde_json::Value>(bytes)
            .map_err(|error| package_invalid(format!("bridge metadata JSON is invalid: {error}")))?
            .as_array()
            .cloned()
            .ok_or_else(|| package_invalid("thread metadata must be a JSON array"))?)
    }
}

pub(crate) fn collect_metadata_project_paths(
    value: &serde_json::Value,
    paths: &mut BTreeSet<String>,
) {
    let Some(object) = value.as_object() else {
        if let Some(values) = value.as_array() {
            for value in values {
                collect_metadata_project_paths(value, paths);
            }
        }
        return;
    };

    for (field, value) in object {
        if matches!(
            field.as_str(),
            "cwd" | "project" | "project_path" | "workspace_root"
        ) {
            if let Some(value) = value
                .as_str()
                .filter(|value| looks_like_absolute_path(value))
            {
                paths.insert(value.to_owned());
            }
        }
        if !matches!(
            field.as_str(),
            "message" | "messages" | "content" | "text" | "input" | "output" | "instructions"
        ) {
            collect_metadata_project_paths(value, paths);
        }
    }
}

fn looks_like_absolute_path(value: &str) -> bool {
    value.starts_with('/')
        || value.starts_with(r"\\")
        || is_windows_drive_path(&value.replace('/', "\\"))
}

fn reference_sources<'a>(
    payloads: &'a BTreeMap<String, VerifiedPayload>,
    conversation_source: &'a str,
) -> impl Iterator<Item = String> + 'a {
    payloads
        .keys()
        .filter(move |source| {
            *source == conversation_source
                || source.as_str() == SESSION_INDEX_SOURCE
                || source.as_str() == THREAD_METADATA_SOURCE
        })
        .cloned()
}

fn insert_rewrite(
    rewrites: &mut RewriteMap,
    source_task_id: Uuid,
    package_source: String,
    kind: ReferenceRewriteKind,
    from: String,
    to: String,
) {
    let rewrite = ReferenceRewrite {
        source_task_id,
        package_source: package_source.clone(),
        kind,
        from: from.clone(),
        to: to.clone(),
    };
    rewrites.insert((source_task_id, package_source, kind, from, to), rewrite);
}

fn is_package_only_metadata(source: &str) -> bool {
    source.starts_with("projects/") && source.ends_with("/project.json")
}

fn find_state_database(codex_home: &Path) -> Result<Option<PathBuf>, RehomeError> {
    let entries = fs::read_dir(codex_home).map_err(|error| {
        restore_failed(format!(
            "could not list target Codex home {}: {error}",
            codex_home.display()
        ))
    })?;
    let mut candidates = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| {
            restore_failed(format!(
                "could not inspect a target Codex home entry: {error}"
            ))
        })?;
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !name.starts_with("state_") || !name.ends_with(".sqlite") {
            continue;
        }
        let metadata = fs::symlink_metadata(&path).map_err(|error| {
            restore_failed(format!(
                "could not inspect target state database {}: {error}",
                path.display()
            ))
        })?;
        if metadata.is_file() && !metadata.file_type().is_symlink() {
            candidates.push((metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH), path));
        }
    }
    candidates.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
    Ok(candidates.pop().map(|(_, path)| path))
}

fn package_invalid(message: impl Into<String>) -> RehomeError {
    RehomeError::new(ErrorCode::PackageInvalid, message)
}

fn restore_failed(message: impl Into<String>) -> RehomeError {
    RehomeError::new(ErrorCode::RestoreFailed, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derived_rollouts_keep_the_canonical_timestamp_filename() {
        let id = Uuid::from_u128(2);
        for (source,os,expected) in [
            ("/codex/sessions/rollout-2026-10-22T15-04-35-11111111-1111-4111-8111-111111111111.jsonl",SourceOs::Macos,format!("/codex/sessions/rollout-2026-10-22T15-04-35-{id}.jsonl")),
            (r"C:\codex\sessions\rollout-2026-10-22T15-04-35-11111111-1111-4111-8111-111111111111.jsonl",SourceOs::Windows,format!(r"C:\codex\sessions\rollout-2026-10-22T15-04-35-{id}.jsonl")),
            ("/codex/sessions/rollout-2026-10-22T15-04-35-11111111-1111-4111-8111-111111111111-33333333-3333-4333-8333-333333333333.jsonl",SourceOs::Macos,format!("/codex/sessions/rollout-2026-10-22T15-04-35-{id}.jsonl")),
            (r"C:\codex\sessions\rollout-2026-10-22T15-04-35-11111111-1111-4111-8111-111111111111-33333333-3333-4333-8333-333333333333.jsonl",SourceOs::Windows,format!(r"C:\codex\sessions\rollout-2026-10-22T15-04-35-{id}.jsonl")),
        ] { assert_eq!(branch_session_target(Path::new(source),id,os).unwrap(),PathBuf::from(expected)); }
    }

    #[test]
    fn canonical_item_owner_changes_without_touching_item_content_or_foreign_owners() {
        let id = Uuid::from_u128(1);
        let next = Uuid::from_u128(2);
        let source = "codex/sessions/test.jsonl";
        let rewrites = vec![ReferenceRewrite {
            source_task_id: id,
            package_source: source.into(),
            kind: ReferenceRewriteKind::ConversationId,
            from: id.to_string(),
            to: next.to_string(),
        }];
        let body = serde_json::json!({"id":id,"text":id.to_string(),"thread_id":id});
        for owner in [id, Uuid::from_u128(3)] {
            let row = serde_json::json!({"type":"event_msg","payload":{"type":"item_completed","thread_id":owner,"item":body}});
            let bytes =
                rewrite_jsonl_payload(&serde_json::to_vec(&row).unwrap(), &rewrites, source)
                    .unwrap();
            let actual: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(
                actual["payload"]["thread_id"],
                if owner == id { next } else { owner }.to_string()
            );
            assert_eq!(actual["payload"]["item"], body);
        }
    }

    #[test]
    fn directory_allocation_reserves_original_names_and_is_order_independent() {
        let make_project = |id, name: String| ProjectEntry {
            project_id: Uuid::from_u128(id),
            name,
            source_path: String::new(),
            source_available: true,
            archive_path: String::new(),
            file_count: 0,
            content_bytes: 0,
            git_remote: None,
            git_branch: None,
            git_head: None,
        };
        let first_id = Uuid::from_u128(1);
        let original = format!("work-{first_id}");
        let projects = vec![
            make_project(1, "work".into()),
            make_project(2, "WORK".into()),
            make_project(3, original.clone()),
        ];
        for os in [SourceOs::Windows, SourceOs::Macos] {
            let names = project_directory_names(&projects, os);
            assert_eq!(names[&Uuid::from_u128(3)], original);
            assert_ne!(names[&first_id], original);
            assert_eq!(
                names
                    .values()
                    .map(|name| normalize_target_component(name, os))
                    .collect::<HashSet<_>>()
                    .len(),
                3
            );
            let mut reversed = projects.clone();
            reversed.reverse();
            assert_eq!(names, project_directory_names(&reversed, os));
        }
        let long = "界".repeat(80);
        let names = project_directory_names(
            &[make_project(1, long.clone()), make_project(2, long)],
            SourceOs::Windows,
        );
        assert!(names.values().all(|name| name.len() <= 255));
    }

    #[test]
    fn root_separation_recognizes_verbatim_windows_aliases() {
        for (first, second) in [
            (
                r"C:\User\.agents\skills",
                r"\\?\C:\User\.agents\skills\projects",
            ),
            (r"\\?\C:\User\.codex", r"C:\User\.codex\projects"),
            (
                r"\\?\UNC\server\share\codex",
                r"\\server\share\codex\projects",
            ),
        ] {
            assert!(validate_root_separation(
                Path::new(first),
                Path::new(second),
                SourceOs::Windows
            )
            .is_err());
        }
    }

    #[test]
    fn final_target_registry_rejects_file_descendant_conflicts() {
        let operations = vec![
            PlannedOperation {
                package_source: "first".into(),
                target: PathBuf::from(r"C:\restore\item"),
                expected_previous_hash: None,
                action: ChangeKind::Add,
                rollback_required: true,
            },
            PlannedOperation {
                package_source: "second".into(),
                target: PathBuf::from(r"C:\restore\item\child"),
                expected_previous_hash: None,
                action: ChangeKind::Add,
                rollback_required: true,
            },
        ];

        let error = validate_final_targets(
            &operations,
            Path::new(r"C:\codex"),
            Path::new(r"D:\projects"),
            SourceOs::Windows,
        )
        .unwrap_err();

        assert_eq!(error.code, ErrorCode::RestoreFailed);
        assert!(error.message.contains("overlap"));
    }

    #[test]
    fn final_target_registry_uses_default_macos_collision_keys() {
        for (first, second) in [
            ("/restore/Visual/item", "/restore/visual/item"),
            ("/restore/Caf\u{00e9}/item", "/restore/Cafe\u{0301}/item"),
        ] {
            let operations = [first, second]
                .into_iter()
                .enumerate()
                .map(|(index, target)| PlannedOperation {
                    package_source: format!("source-{index}"),
                    target: PathBuf::from(target),
                    expected_previous_hash: None,
                    action: ChangeKind::Add,
                    rollback_required: true,
                })
                .collect::<Vec<_>>();

            let error = validate_final_targets(
                &operations,
                Path::new("/codex"),
                Path::new("/projects"),
                SourceOs::Macos,
            )
            .unwrap_err();

            assert_eq!(error.code, ErrorCode::RestoreFailed);
            assert!(error.message.contains("overlap"));
        }
    }

    #[test]
    fn workspace_root_verification_rejects_stale_roots_even_with_mapped_cwd() {
        let id = Uuid::nil();
        let rewrite = ReferenceRewrite {
            source_task_id: id,
            package_source: "thread".into(),
            kind: ReferenceRewriteKind::WorkspaceRoot,
            from: "C:/old".into(),
            to: "/Users/new/project".into(),
        };
        for (roots, valid) in [
            (serde_json::json!(["C:/old"]), false),
            (
                serde_json::json!(["/Users/new/project", "/Users/new/project/sub"]),
                true,
            ),
            (serde_json::json!(["/Users/new/project/../outside"]), false),
            (serde_json::json!([]), true),
        ] {
            let record = serde_json::json!({"type":"session_meta","payload":{"cwd":"/Users/new/project","runtime_workspace_roots":roots}});
            assert_eq!(workspace_roots_are_mapped(&record, id, &[&rewrite]), valid);
        }
    }

    #[test]
    fn workspace_root_mapping_cannot_turn_unix_names_into_windows_traversal() {
        let rewrite = ReferenceRewrite {
            source_task_id: Uuid::nil(),
            package_source: "thread".into(),
            kind: ReferenceRewriteKind::WorkspaceRoot,
            from: "/Users/old/project".into(),
            to: r"C:\new\project".into(),
        };
        for root in [
            r"/Users/old/project/..\outside",
            "/Users/old/project/sub:stream",
            "/Users/old/project/NUL",
        ] {
            assert_eq!(map_workspace_root(root, &[&rewrite]), None);
        }
        assert_eq!(
            map_workspace_root("/Users/old/project/sub", &[&rewrite]),
            Some(r"C:\new\project\sub".into())
        );
    }

    #[test]
    fn workspace_root_mapping_respects_source_syntax_and_boundaries() {
        for (root, base, expected) in [
            (
                r"\\?\UNC\SERVER\Share\Project\sub",
                r"\\server\share\project",
                Some(vec!["sub"]),
            ),
            (r"\\?\c:\project\sub", "C:/Project", Some(vec!["sub"])),
            ("C:/Project-old", r"C:\Project", None),
            ("C:/Project/../outside", r"C:\Project", None),
            (
                "/Users/old/Project/sub",
                "/Users/old/Project",
                Some(vec!["sub"]),
            ),
            ("/users/old/project", "/Users/old/Project", None),
            (
                r"/Users/old/Project/literal\name",
                "/Users/old/Project",
                Some(vec![r"literal\name"]),
            ),
        ] {
            assert_eq!(
                workspace_relative_parts(root, base),
                expected.map(|parts| parts.into_iter().map(str::to_owned).collect()),
                "{root}"
            );
        }
    }

    #[test]
    fn workspace_roots_migrate_without_changing_messages_or_other_threads() {
        let source = "codex/sessions/thread.jsonl";
        let id = Uuid::nil();
        let mapped_id = Uuid::new_v4();
        let rewrites = vec![
            ReferenceRewrite {
                source_task_id: id,
                package_source: source.into(),
                kind: ReferenceRewriteKind::ProjectPath,
                from: r"C:\Users\OldUser\Documents\Codex".into(),
                to: "/Users/new/Codex".into(),
            },
            ReferenceRewrite {
                source_task_id: id,
                package_source: source.into(),
                kind: ReferenceRewriteKind::WorkspaceRoot,
                from: r"C:\Users\OldUser\Documents\Codex".into(),
                to: "/Users/new/Codex".into(),
            },
            ReferenceRewrite {
                source_task_id: id,
                package_source: source.into(),
                kind: ReferenceRewriteKind::WorkspaceRoot,
                from: r"D:\Second".into(),
                to: "/Users/new/Second".into(),
            },
            ReferenceRewrite {
                source_task_id: id,
                package_source: source.into(),
                kind: ReferenceRewriteKind::ConversationId,
                from: id.to_string(),
                to: mapped_id.to_string(),
            },
        ];
        let roots = serde_json::json!([
            r"C:\Users\OldUser\Documents\Codex",
            "c:/users/olduser/documents/codex/sub",
            "c:/users/olduser/documents/codex",
            r"D:\Second",
            r"C:\Users\OldUser\Documents\Codex-old",
            r"E:\NotMigrated"
        ]);
        let records = [
            serde_json::json!({"type":"session_meta","payload":{"id":id,"cwd":rewrites[0].from,"workspace_root":rewrites[0].from,"runtime_workspace_roots":roots}}),
            serde_json::json!({"type":"turn_context","payload":{"runtime_workspace_roots":roots,"workspaceRoots":roots}}),
            serde_json::json!({"type":"event_msg","payload":{"type":"thread_settings_applied","thread_id":id,"thread_settings":{"cwd":rewrites[0].from,"runtime_workspace_roots":roots}}}),
            serde_json::json!({"type":"event_msg","payload":{"type":"thread_settings_applied","thread_id":Uuid::new_v4(),"thread_settings":{"cwd":rewrites[0].from,"runtime_workspace_roots":roots}}}),
            serde_json::json!({"type":"response_item","payload":{"runtime_workspace_roots":roots,"content":[{"text":rewrites[0].from}]}}),
        ];
        let bytes = records.iter().map(|v| format!("{v}\n")).collect::<String>();
        let output = rewrite_jsonl_payload(bytes.as_bytes(), &rewrites, source).unwrap();
        let result = std::str::from_utf8(&output)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
            .collect::<Vec<_>>();
        let expected = serde_json::json!([
            "/Users/new/Codex",
            "/Users/new/Codex/sub",
            "/Users/new/Second"
        ]);
        assert_eq!(result[0]["payload"]["workspace_root"], "/Users/new/Codex");
        assert_eq!(result[0]["payload"]["runtime_workspace_roots"], expected);
        assert_eq!(result[1]["payload"]["runtime_workspace_roots"], expected);
        assert_eq!(result[1]["payload"]["workspaceRoots"], expected);
        assert_eq!(result[2]["payload"]["thread_id"], mapped_id.to_string());
        assert_eq!(
            result[2]["payload"]["thread_settings"]["runtime_workspace_roots"],
            expected
        );
        assert_eq!(result[3], records[3]);
        assert_eq!(result[4], records[4]);
    }

    #[test]
    fn leading_bom_is_removed_even_without_session_rewrites() {
        let source = "codex/sessions/thread.jsonl";
        let bytes = "\u{feff}{\"type\":\"session_meta\",\"payload\":{\"cwd\":\"C:/old\"}}\r\n{\"text\":\"keep \u{feff} inside text\"}\r\n";
        let expected = bytes.strip_prefix('\u{feff}').unwrap().as_bytes();
        assert_eq!(
            rewrite_jsonl_payload(bytes.as_bytes(), &[], source).unwrap(),
            expected
        );
        assert_eq!(
            rewrite_jsonl_payload(expected, &[], source).unwrap(),
            expected
        );
    }

    #[test]
    fn leading_bom_does_not_hide_session_project_paths() {
        let bytes = "\u{feff}{\"type\":\"session_meta\",\"payload\":{\"cwd\":\"C:/old\"}}\n";
        assert_eq!(
            session_project_paths(bytes.as_bytes(), "thread.jsonl").unwrap(),
            vec!["C:/old"]
        );
        let invalid = "{\"type\":\"session_meta\"}\n\u{feff}{\"cwd\":\"C:/old\"}\n";
        assert!(session_project_paths(invalid.as_bytes(), "thread.jsonl").is_err());
    }

    #[test]
    fn session_rewrites_are_schema_aware_exact_and_deterministic() {
        let source = "codex/sessions/thread.jsonl";
        let old_id = "11111111-1111-4111-8111-111111111111";
        let new_id = "22222222-2222-4222-8222-222222222222";
        let source_task_id = Uuid::parse_str(old_id).unwrap();
        let rewrites = vec![
            ReferenceRewrite {
                source_task_id,
                package_source: source.into(),
                kind: ReferenceRewriteKind::ProjectPath,
                from: "C:/old".into(),
                to: "/Users/new".into(),
            },
            ReferenceRewrite {
                source_task_id,
                package_source: source.into(),
                kind: ReferenceRewriteKind::ConversationId,
                from: old_id.into(),
                to: new_id.into(),
            },
            ReferenceRewrite {
                source_task_id,
                package_source: source.into(),
                kind: ReferenceRewriteKind::ConversationTitle,
                from: "Old title".into(),
                to: "New title".into(),
            },
            ReferenceRewrite {
                source_task_id,
                package_source: source.into(),
                kind: ReferenceRewriteKind::SessionPath,
                from: "C:/old/session.jsonl".into(),
                to: "/Users/new/session.jsonl".into(),
            },
        ];
        let bytes = format!(
            concat!(
                "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{old_id}\",\"title\":\"Old title\",\"cwd\":\"C:/old\",\"rollout_path\":\"C:/old/session.jsonl\"}}}}\n",
                "{{\"type\":\"turn_context\",\"payload\":{{\"cwd\":\"C:/old\"}}}}\n",
                "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"Old title\"}},{{\"type\":\"input_text\",\"text\":\"{old_id}\"}},{{\"type\":\"input_text\",\"text\":\"C:/old\"}},{{\"type\":\"input_text\",\"text\":\"C:/old/session.jsonl\"}}]}}}}\n",
                "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{{\"type\":\"output_text\",\"text\":\"Old title\"}},{{\"type\":\"output_text\",\"text\":\"{old_id}\"}},{{\"type\":\"output_text\",\"text\":\"C:/old\"}}]}}}}\n",
                "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"function_call_output\",\"output\":\"C:/old\",\"id\":\"{old_id}\",\"title\":\"Old title\"}}}}\n"
            ),
            old_id = old_id,
        );

        let bom_bytes = format!("\u{feff}{bytes}");
        let rewritten = rewrite_jsonl_payload(bom_bytes.as_bytes(), &rewrites, source).unwrap();
        assert_eq!(
            rewritten,
            rewrite_jsonl_payload(bytes.as_bytes(), &rewrites, source).unwrap()
        );
        let rewritten = String::from_utf8(rewritten).unwrap();
        let lines = rewritten
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .collect::<Vec<_>>();

        assert_eq!(lines[0]["payload"]["id"], new_id);
        assert_eq!(lines[0]["payload"]["title"], "New title");
        assert_eq!(lines[0]["payload"]["cwd"], "/Users/new");
        assert_eq!(
            lines[0]["payload"]["rollout_path"],
            "/Users/new/session.jsonl"
        );
        assert_eq!(lines[1]["payload"]["cwd"], "/Users/new");
        assert_eq!(lines[2]["payload"]["content"][0]["text"], "Old title");
        assert_eq!(lines[2]["payload"]["content"][1]["text"], old_id);
        assert_eq!(lines[2]["payload"]["content"][2]["text"], "C:/old");
        assert_eq!(
            lines[2]["payload"]["content"][3]["text"],
            "C:/old/session.jsonl"
        );
        assert_eq!(lines[3]["payload"]["content"][0]["text"], "Old title");
        assert_eq!(lines[3]["payload"]["content"][1]["text"], old_id);
        assert_eq!(lines[3]["payload"]["content"][2]["text"], "C:/old");
        assert_eq!(lines[4]["payload"]["output"], "C:/old");
        assert_eq!(lines[4]["payload"]["id"], old_id);
        assert_eq!(lines[4]["payload"]["title"], "Old title");
    }
}
