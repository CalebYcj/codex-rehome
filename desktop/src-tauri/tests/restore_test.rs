#[allow(dead_code)]
mod common;

use common::{synthetic_codex_fixture, SyntheticCodexFixture, THREAD_ID};
use rehome_desktop_lib::core::{
    backup::claim_transaction_rollback,
    error::ErrorCode,
    models::{
        ChangeKind, ContentCounts, ConversationEntry, CreatePackageRequest, FileConflictResolution,
        RecoveryStatus, RegistrationStatus, RestoreOptions, RestorePlan, SourceOs, TargetInventory,
    },
    package::{create_package, inspect_package},
    planner::{build_restore_plan, build_restore_plan_with_conflict_resolution},
    restore::{
        apply_restore, apply_restore_by_id, apply_restore_with_registrar, list_transaction_history,
        list_transactions, recover_incomplete_transactions, rollback, transaction_summary,
    },
};
use rusqlite::Connection;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    env,
    error::Error,
    ffi::OsString,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};
use tempfile::TempDir;
use uuid::Uuid;
use zip::{write::SimpleFileOptions, CompressionMethod, DateTime, ZipArchive, ZipWriter};

static APP_DATA_ENV_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn preview_identifies_ambiguous_destination_rollouts_without_modifying_them(
) -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let codex_home = &harness.plan.target_codex_home;
    let first = Path::new("sessions/2026/01/01/first.jsonl");
    let second = Path::new("archived_sessions/second.jsonl");
    let original = fs::read(&harness._fixture.session_path)?;
    for path in [first, second] {
        let path = codex_home.join(path);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, &original)?;
    }
    let inventory = rehome_desktop_lib::core::discovery::discover_codex(Some(codex_home.clone()))?;
    let target = TargetInventory {
        codex_home: codex_home.clone(),
        target_os: inventory.source_os,
        target_arch: inventory.source_arch,
        counts: inventory.counts,
        projects: inventory.projects,
        conversations: inventory.conversations,
    };
    let preview = inspect_package(&harness._fixture.root.join("handoff.rehome"))?;
    let error = build_restore_plan(&preview, &target, &harness.plan.projects_root).unwrap_err();
    assert_eq!(error.code, ErrorCode::RestoreFailed);
    assert!(error.message.contains(THREAD_ID), "{error}");
    assert!(error.message.contains(first.to_str().unwrap()), "{error}");
    assert!(error.message.contains(second.to_str().unwrap()), "{error}");
    for path in [first, second] {
        assert_eq!(fs::read(codex_home.join(path))?, original);
    }
    Ok(())
}

#[test]
fn compressed_export_restores_messages_paths_indexes_and_rolls_back() -> Result<(), Box<dyn Error>>
{
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let fixture = &harness._fixture;
    let marker = "compressed-round-trip-橙子-紫色-64";
    let mut original = fs::read(&fixture.session_path)?;
    original.extend(format!("{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"{marker}\"}}]}}}}\n").as_bytes());
    let compressed = fixture.session_path.with_extension("jsonl.zst");
    let frame = zstd::stream::encode_all(original.as_slice(), 3)?;
    fs::write(&compressed, &frame)?;
    fs::remove_file(&fixture.session_path)?;
    let package = fixture.root.join("compressed-round-trip.rehome");
    create_package(CreatePackageRequest {
        codex_home: fixture.codex_home.clone(),
        project_paths: vec![fixture.project_path.clone()],
        conversation_ids: vec![Uuid::parse_str(THREAD_ID)?],
        output_path: package.clone(),
        source_device_id: Uuid::nil(),
        skill_paths: vec![],
        plugin_paths: vec![],
        generated_image_paths: vec![],
    })?;
    let package_before = fs::read(&package)?;
    let target = TargetInventory {
        codex_home: harness.plan.target_codex_home.clone(),
        target_os: current_source_os(),
        target_arch: "x86_64".into(),
        counts: ContentCounts::default(),
        projects: vec![],
        conversations: vec![],
    };
    let preview = inspect_package(&package)?;
    let plan = build_restore_plan(
        &preview,
        &target,
        &fixture.root.join("target").join("projects"),
    )?;
    let restored = plan.sessions[0].target.clone();
    let index_before = fs::read(target.codex_home.join("session_index.jsonl"))?;
    let db_before = fs::read(target.codex_home.join("state_5.sqlite"))?;
    let report = apply_restore(plan, harness.options())?;
    assert!(
        report.verification.sessions_valid
            && report.verification.session_index_valid
            && report.verification.sqlite_threads_valid
            && report.verification.path_mapping_valid
            && report.verification.project_files_valid
    );
    assert!(!report.verification.app_visible_ready);
    let contents = fs::read_to_string(&restored)?;
    assert!(contents.contains(marker));
    let connection = Connection::open(target.codex_home.join("state_5.sqlite"))?;
    let rollout: String = connection.query_row(
        "SELECT rollout_path FROM threads WHERE id=?1",
        [THREAD_ID],
        |row| row.get(0),
    )?;
    assert!(Path::new(&rollout).exists() && rollout.ends_with(".jsonl"));
    drop(connection);
    assert_eq!(fs::read(&compressed)?, frame);
    assert!(!fixture.session_path.exists());
    assert_eq!(fs::read(&package)?, package_before);
    rollback(report.transaction_id)?;
    assert!(!restored.exists());
    assert_eq!(
        fs::read(target.codex_home.join("session_index.jsonl"))?,
        index_before
    );
    assert_eq!(
        fs::read(target.codex_home.join("state_5.sqlite"))?,
        db_before
    );
    Ok(())
}

#[test]
fn workspace_roots_round_trip_preserves_secondary_projects_and_owned_settings(
) -> Result<(), Box<dyn Error>> {
    let old = r"C:\Users\OldUser\Documents\Codex";
    let harness = RestoreHarness::new_with_projects(
        DatabaseSchema::Compatible,
        true,
        |package, _| {
            let preview = inspect_package(package)?;
            let second = preview
                .manifest
                .projects
                .iter()
                .find(|p| p.name == "second")
                .unwrap();
            let roots = serde_json::json!([
                old,
                format!("{old}\\sub"),
                second.source_path,
                r"E:\NotMigrated"
            ]);
            let records = [
                serde_json::json!({"type":"session_meta","payload":{"id":THREAD_ID,"timestamp":common::FIXED_TIMESTAMP,"cwd":old,"workspace_root":old,"runtime_workspace_roots":roots,"history_mode":"legacy","model_provider":"openai","source":"appServer","cli_version":"0.162.0-alpha.2","originator":"rehome-workspace-test"}}),
                serde_json::json!({"type":"turn_context","payload":{"cwd":old,"runtime_workspace_roots":roots}}),
                serde_json::json!({"type":"event_msg","payload":{"type":"thread_settings_applied","thread_id":THREAD_ID,"thread_settings":{"cwd":second.source_path,"runtime_workspace_roots":roots}}}),
                serde_json::json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":old}]}}),
            ];
            let replacement = records.iter().map(|v| format!("{v}\n")).collect::<String>();
            replace_selected_session_payload(package, replacement.as_bytes())
        },
    )?;
    let session = harness.plan.sessions[0].target.clone();
    let primary = harness
        .plan
        .reference_rewrites
        .iter()
        .find(|r| {
            r.from == old
                && r.kind == rehome_desktop_lib::core::models::ReferenceRewriteKind::ProjectPath
        })
        .unwrap()
        .to
        .clone();
    let secondary = harness
        .plan
        .reference_rewrites
        .iter()
        .find(|r| {
            r.kind == rehome_desktop_lib::core::models::ReferenceRewriteKind::WorkspaceRoot
                && r.to.ends_with("second")
        })
        .unwrap()
        .to
        .clone();
    let expected = serde_json::json!([
        primary,
        Path::new(&primary).join("sub").to_string_lossy(),
        secondary
    ]);
    let original_index = fs::read(harness.plan.target_codex_home.join("session_index.jsonl"))?;
    let original_db = fs::read(harness.plan.target_codex_home.join("state_5.sqlite"))?;
    let report = apply_restore(harness.plan.clone(), harness.options())?;
    assert!(report.verification.path_mapping_valid && report.verification.sessions_valid);
    let restored = fs::read_to_string(&session)?;
    let records = restored
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(records[0]["payload"]["workspace_root"], primary);
    assert_eq!(records[0]["payload"]["runtime_workspace_roots"], expected);
    assert_eq!(records[1]["payload"]["runtime_workspace_roots"], expected);
    assert_eq!(records[2]["payload"]["thread_settings"]["cwd"], secondary);
    assert_eq!(
        records[2]["payload"]["thread_settings"]["runtime_workspace_roots"],
        expected
    );
    assert_eq!(records[3]["payload"]["content"][0]["text"], old);
    assert!(rollback(report.transaction_id)?.success);
    assert!(!session.exists());
    assert_eq!(
        fs::read(harness.plan.target_codex_home.join("session_index.jsonl"))?,
        original_index
    );
    assert_eq!(
        fs::read(harness.plan.target_codex_home.join("state_5.sqlite"))?,
        original_db
    );
    Ok(())
}

#[test]
fn streamed_large_conversation_round_trip_preserves_messages_paths_and_rollback(
) -> Result<(), Box<dyn Error>> {
    let body = format!(
        "{{\"type\":\"response_item\",\"payload\":{{\"text\":\"{}\"}}}}\n",
        "synthetic transcript body ".repeat(128)
    );
    assert_transcript_round_trip(&body, 8192)
}

#[test]
fn individual_record_above_64_mib_round_trips_without_truncation() -> Result<(), Box<dyn Error>> {
    let body = format!(
        "{{\"type\":\"response_item\",\"payload\":{{\"text\":\"{}\"}}}}\n",
        "x".repeat(65 * 1024 * 1024)
    );
    assert_transcript_round_trip(&body, 1)
}

fn assert_transcript_round_trip(body: &str, record_count: usize) -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let mut source = fs::OpenOptions::new()
        .append(true)
        .open(&harness._fixture.session_path)?;
    for _ in 0..record_count {
        source.write_all(body.as_bytes())?;
    }
    source.sync_all()?;
    drop(source);
    let output_path = harness._fixture.root.join("large-transcript.rehome");
    create_package(CreatePackageRequest {
        codex_home: harness._fixture.codex_home.clone(),
        project_paths: vec![harness._fixture.project_path.clone()],
        conversation_ids: vec![Uuid::parse_str(THREAD_ID)?],
        output_path: output_path.clone(),
        source_device_id: Uuid::nil(),
        skill_paths: vec![],
        plugin_paths: vec![],
        generated_image_paths: vec![],
    })?;
    let target = TargetInventory {
        codex_home: harness.plan.target_codex_home.clone(),
        target_os: current_source_os(),
        target_arch: "x86_64".into(),
        counts: ContentCounts::default(),
        projects: vec![],
        conversations: vec![],
    };
    let plan = build_restore_plan(
        &inspect_package(&output_path)?,
        &target,
        &harness.plan.projects_root,
    )?;
    let session_path = plan.sessions[0].target.clone();
    let expected_hash = plan.sessions[0].expected_final_content_hash.clone();
    let original_index = fs::read(target.codex_home.join("session_index.jsonl"))?;
    let original_db = fs::read(target.codex_home.join("state_5.sqlite"))?;
    let report = apply_restore(plan, harness.options())?;
    assert!(report.verification.files_valid && report.verification.sessions_valid);
    assert!(
        report.verification.path_mapping_valid
            && report.verification.sqlite_threads_valid
            && report.verification.session_index_valid
    );
    let mut hash = Sha256::new();
    std::io::copy(&mut fs::File::open(&session_path)?, &mut hash)?;
    assert_eq!(format!("{:x}", hash.finalize()), expected_hash);
    let mut records = 0;
    use std::io::BufRead;
    for line in std::io::BufReader::new(fs::File::open(&session_path)?).lines() {
        let line = line?;
        let value: Value = serde_json::from_str(&line)?;
        if value["type"] == "response_item" {
            assert_eq!(value, serde_json::from_str::<Value>(body)?);
            records += 1;
        }
    }
    assert_eq!(records, record_count);
    assert!(rollback(report.transaction_id)?.success);
    assert!(!session_path.exists());
    assert_eq!(
        fs::read(target.codex_home.join("session_index.jsonl"))?,
        original_index
    );
    assert_eq!(
        fs::read(target.codex_home.join("state_5.sqlite"))?,
        original_db
    );
    Ok(())
}

#[test]
#[ignore = "explicit 17 GiB disk/throughput acceptance; run with TMP and LOCALAPPDATA on a spacious isolated volume"]
fn streamed_project_file_above_sixteen_gib_restores_and_rolls_back() -> Result<(), Box<dyn Error>> {
    eprintln!("17 GiB acceptance: preparing isolated source");
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let source_path = harness._fixture.project_path.join("large-source.bin");
    let source = fs::File::create(&source_path)?;
    let size = 17_u64 * 1024 * 1024 * 1024 + 17;
    source.set_len(size)?;
    source.sync_all()?;
    drop(source);
    let output_path = harness._fixture.root.join("above-sixteen-gib.rehome");
    eprintln!("17 GiB acceptance: exporting package");
    create_package(CreatePackageRequest {
        codex_home: harness._fixture.codex_home.clone(),
        project_paths: vec![harness._fixture.project_path.clone()],
        conversation_ids: vec![Uuid::parse_str(THREAD_ID)?],
        output_path: output_path.clone(),
        source_device_id: Uuid::nil(),
        skill_paths: vec![],
        plugin_paths: vec![],
        generated_image_paths: vec![],
    })?;
    assert!(fs::metadata(&output_path)?.len() > 16_u64 * 1024 * 1024 * 1024);
    eprintln!("17 GiB acceptance: inspecting and planning");
    let target = TargetInventory {
        codex_home: harness.plan.target_codex_home.clone(),
        target_os: current_source_os(),
        target_arch: "x86_64".into(),
        counts: ContentCounts::default(),
        projects: vec![],
        conversations: vec![],
    };
    let plan = build_restore_plan(
        &inspect_package(&output_path)?,
        &target,
        &harness.plan.projects_root,
    )?;
    eprintln!("17 GiB acceptance: restoring and verifying");
    let report = apply_restore(plan, harness.options())?;
    let restored = harness.plan.projects_root.join("visual/large-source.bin");
    assert_eq!(fs::metadata(&restored)?.len(), size);
    assert!(report.verification.files_valid && report.verification.project_files_valid);
    assert!(report.verification.sessions_valid && report.verification.path_mapping_valid);
    eprintln!("17 GiB acceptance: rolling back");
    assert!(rollback(report.transaction_id)?.success);
    assert!(!restored.exists());
    eprintln!("17 GiB acceptance: PASS");
    Ok(())
}

#[test]
fn support_survives_restart_and_checks_only_its_real_transaction() -> Result<(), Box<dyn Error>> {
    use rehome_desktop_lib::core::restore::apply_restore_by_id_observed;
    use rehome_desktop_lib::support::{capture_plan, models::*, recheck, SupportService};
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let mut snapshot = SupportSnapshot::new(Stage::Apply);
    capture_plan(&mut snapshot, &harness.plan);
    let mut observed = vec![];
    let report =
        apply_restore_by_id_observed(harness.plan.plan_id, harness.options(), |id, status| {
            snapshot.transaction_id = Some(id);
            snapshot.transaction_status = Some(status);
            observed.push((id, status));
        })?;
    assert_eq!(
        observed,
        vec![
            (report.transaction_id, RecoveryStatus::Prepared),
            (report.transaction_id, RecoveryStatus::Applying),
            (report.transaction_id, RecoveryStatus::Verifying),
            (report.transaction_id, RecoveryStatus::Committed)
        ]
    );
    snapshot.verification_at_import = Some(report.verification);
    let service = SupportService::default();
    service.record(service.refresh(snapshot.clone()));
    drop(service);
    let restarted = SupportService::default();
    let summary = transaction_summary(report.transaction_id)?.unwrap();
    let restored = restarted.transaction(&summary);
    assert_eq!(restored.support_id, snapshot.support_id);
    assert_eq!(restored.sessions.len(), snapshot.sessions.len());
    let (preview, diagnostic) = restarted.preview(&restored, Locale::En);
    assert!(preview.saved);
    assert!(diagnostic.unwrap().is_file());
    assert!(!restored.can_handoff());
    assert!(preview.codex_text.contains("failure is not confirmed"));
    let mut confirmed = restored.clone();
    confirmed.user_confirmed_failure = true;
    assert!(restarted
        .preview(&confirmed, Locale::En)
        .0
        .codex_text
        .contains("local_guide"));
    fs::remove_file(&harness.plan.package_path)?;
    let check = recheck::run(&restored);
    assert!(check
        .checks
        .iter()
        .any(|c| c.code == "session_header_valid"));
    assert!(
        !check.checks.iter().any(|c| c.status == CheckStatus::Fail),
        "{:?}",
        check.checks
    );
    // Tampered support paths must not grant access beyond the validated journal.
    let mut forged = restored;
    forged.sessions[0].path = harness.plan.target_codex_home.join("auth.json");
    forged.index_path = Some(harness.plan.target_codex_home.join("auth.json"));
    let bound = restarted.refresh(forged);
    assert!(bound.sessions.is_empty());
    assert!(bound.index_path.is_none());
    rollback(report.transaction_id)?;
    let after = restarted.refresh(snapshot);
    assert_eq!(after.transaction_status, Some(RecoveryStatus::RolledBack));
    assert!(!recheck::run(&after)
        .checks
        .iter()
        .any(|c| c.status == CheckStatus::Fail));
    Ok(())
}

#[test]
fn support_observer_identifies_the_rolled_back_attempt() -> Result<(), Box<dyn Error>> {
    use rehome_desktop_lib::core::restore::apply_restore_by_id_observed;
    let harness = RestoreHarness::new(DatabaseSchema::RequiredColumnWithoutDefault)?;
    let mut observed = vec![];
    let error =
        apply_restore_by_id_observed(harness.plan.plan_id, harness.options(), |id, status| {
            observed.push((id, status))
        })
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::RestoreFailed);
    assert!(observed.iter().all(|(id, _)| *id == observed[0].0));
    assert_eq!(
        observed
            .iter()
            .map(|(_, status)| *status)
            .collect::<Vec<_>>(),
        [
            RecoveryStatus::Prepared,
            RecoveryStatus::Applying,
            RecoveryStatus::RollingBack,
            RecoveryStatus::RolledBack
        ]
    );
    assert_eq!(
        transaction_summary(observed[0].0)?.unwrap().status,
        RecoveryStatus::RolledBack
    );
    Ok(())
}

#[cfg(windows)]
#[test]
fn windows_forward_slash_codex_home_restores_and_rolls_back() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let original = fs::read(harness.plan.target_codex_home.join("state_5.sqlite"))?;
    let ordinary = harness
        .plan
        .target_codex_home
        .to_str()
        .unwrap()
        .strip_prefix(r"\\?\")
        .unwrap();
    let target = TargetInventory {
        codex_home: PathBuf::from(ordinary.replace('\\', "/")),
        target_os: SourceOs::Windows,
        target_arch: "x86_64".into(),
        counts: ContentCounts::default(),
        projects: vec![],
        conversations: vec![],
    };
    let plan = build_restore_plan(
        &inspect_package(&harness.plan.package_path)?,
        &target,
        &harness.plan.projects_root,
    )?;
    let report = apply_restore(plan, harness.options())?;
    assert!(report.verification.files_valid);
    assert!(report.verification.sessions_valid);
    assert!(report.verification.sqlite_threads_valid);
    assert!(report.verification.session_index_valid);
    assert!(report.verification.path_mapping_valid);
    assert!(rollback(report.transaction_id)?.success);
    assert_eq!(
        fs::read(target.codex_home.join("state_5.sqlite"))?,
        original
    );
    Ok(())
}

#[test]
#[ignore = "set REHOME_UI_FIXTURE_ROOT to a new directory for isolated desktop acceptance"]
fn prepare_synthetic_desktop_acceptance_fixture() -> Result<(), Box<dyn Error>> {
    let output = PathBuf::from(
        env::var_os("REHOME_UI_FIXTURE_ROOT").ok_or("REHOME_UI_FIXTURE_ROOT is required")?,
    );
    if !output.is_absolute() || output.exists() {
        return Err("acceptance output must be a new absolute directory".into());
    }
    let harness = RestoreHarness::new_with_setup(DatabaseSchema::Compatible, |package, _| {
        add_forbidden_payload(
            package,
            "agents/skills/shared/SKILL.md",
            b"# Synthetic shared skill\n",
        )
    })?;
    fs::create_dir_all(output.join(".codex"))?;
    fs::create_dir(output.join("projects"))?;
    fs::copy(&harness.plan.package_path, output.join("synthetic.rehome"))?;
    for file in ["session_index.jsonl", "state_5.sqlite"] {
        fs::copy(
            harness.plan.target_codex_home.join(file),
            output.join(".codex").join(file),
        )?;
    }
    Ok(())
}

#[test]
fn shared_skills_backup_must_not_overlap_its_restore_root() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new_with_setup(DatabaseSchema::Compatible, |package, _| {
        add_forbidden_payload(package, "agents/skills/shared/SKILL.md", b"incoming\n")
    })?;
    let mut options = harness.options();
    options.backup_root = harness
        .plan
        .target_codex_home
        .parent()
        .unwrap()
        .join(".agents/skills");
    let error = apply_restore(harness.plan.clone(), options).unwrap_err();
    assert!(error.message.contains("overlap"), "{}", error.message);
    assert!(!harness.transactions_dir().exists());
    Ok(())
}

#[test]
fn shared_skill_link_added_after_preview_is_rejected() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new_with_setup(DatabaseSchema::Compatible, |package, _| {
        add_forbidden_payload(package, "agents/skills/shared/SKILL.md", b"incoming\n")
    })?;
    let skill = harness
        .plan
        .target_codex_home
        .parent()
        .unwrap()
        .join(".agents/skills/shared/SKILL.md");
    let outside = harness._fixture.root.join("outside-skill.md");
    fs::write(&outside, b"do not touch\n")?;
    fs::create_dir_all(skill.parent().unwrap())?;
    if let Err(error) = create_file_symlink(&outside, &skill) {
        if windows_symlink_privilege_is_unavailable(&error) {
            return Ok(());
        }
        return Err(error.into());
    }
    assert!(apply_restore(harness.plan.clone(), harness.options()).is_err());
    assert_eq!(fs::read(outside)?, b"do not touch\n");
    Ok(())
}

#[test]
fn legacy_journals_still_identify_restored_projects() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let report = apply_restore(harness.plan.clone(), harness.options())?;
    let mut journal = harness.read_journal(report.transaction_id)?;
    journal.as_object_mut().unwrap().remove("project_paths");
    fs::write(
        harness.journal_path(report.transaction_id),
        serde_json::to_vec(&journal)?,
    )?;
    assert_eq!(
        transaction_summary(report.transaction_id)?
            .unwrap()
            .restored_project_paths,
        vec![fs::canonicalize(harness.plan.projects_root.join("visual"))?]
    );
    assert!(rollback(report.transaction_id)?.success);
    Ok(())
}

#[cfg(windows)]
#[test]
fn windows_project_metadata_uses_the_same_path_as_manual_codex_open() -> Result<(), Box<dyn Error>>
{
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let project = harness.plan.projects_root.join("visual");
    let expected = project.to_str().unwrap().strip_prefix(r"\\?\").unwrap();
    apply_restore(harness.plan.clone(), harness.options())?;
    let session: Value = serde_json::from_str(
        fs::read_to_string(&harness.plan.sessions[0].target)?
            .lines()
            .next()
            .unwrap(),
    )?;
    assert_eq!(session["payload"]["cwd"], expected);
    let connection = Connection::open(harness.plan.target_codex_home.join("state_5.sqlite"))?;
    let cwd: String = connection.query_row(
        "SELECT cwd FROM threads WHERE id = ?1",
        [THREAD_ID],
        |row| row.get(0),
    )?;
    assert_eq!(cwd, expected);
    let index: Value =
        fs::read_to_string(harness.plan.target_codex_home.join("session_index.jsonl"))?
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|row| row["id"] == THREAD_ID)
            .unwrap();
    assert_eq!(index["cwd"], expected);
    Ok(())
}

#[test]
fn shared_agent_skill_replacement_is_backed_up_and_restored() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new_with_setup(DatabaseSchema::Compatible, |package, target| {
        add_forbidden_payload(package, "agents/skills/shared/SKILL.md", b"incoming\n")?;
        fs::create_dir_all(target.join(".agents/skills/shared"))?;
        fs::write(target.join(".agents/skills/shared/SKILL.md"), b"original\n")?;
        Ok(())
    })?;
    let target = TargetInventory {
        codex_home: harness.plan.target_codex_home.clone(),
        target_os: current_source_os(),
        target_arch: "x86_64".into(),
        counts: ContentCounts::default(),
        projects: vec![],
        conversations: vec![],
    };
    let plan = build_restore_plan_with_conflict_resolution(
        &inspect_package(&harness.plan.package_path)?,
        &target,
        &harness.plan.projects_root,
        Some(FileConflictResolution::UsePackage),
    )?;
    let skill = target
        .codex_home
        .parent()
        .unwrap()
        .join(".agents/skills/shared/SKILL.md");
    let report = apply_restore(plan, harness.options())?;
    assert_eq!(fs::read(&skill)?, b"incoming\n");
    rollback(report.transaction_id)?;
    assert_eq!(fs::read(skill)?, b"original\n");
    Ok(())
}

#[test]
fn shared_agent_skills_are_removed_if_the_later_bridge_fails() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new_with_setup(
        DatabaseSchema::RequiredColumnWithoutDefault,
        |package, _| add_forbidden_payload(package, "agents/skills/shared/SKILL.md", b"incoming\n"),
    )?;
    let skill = harness
        .plan
        .target_codex_home
        .parent()
        .unwrap()
        .join(".agents/skills/shared/SKILL.md");
    let error = apply_restore(harness.plan.clone(), harness.options()).unwrap_err();
    assert!(error.message.contains("SQLite"), "{}", error.message);
    assert_eq!(harness.single_journal_status()?, RecoveryStatus::RolledBack);
    assert!(!skill.exists());
    Ok(())
}

#[test]
fn shared_agent_skills_restore_and_rollback_without_touching_siblings() -> Result<(), Box<dyn Error>>
{
    let harness = RestoreHarness::new_with_setup(DatabaseSchema::Compatible, |package, target| {
        add_forbidden_payload(
            package,
            "agents/skills/faster-whisper/.clawdhubignore",
            b"new skill\n",
        )?;
        fs::create_dir_all(target.join(".agents/skills/faster-whisper"))?;
        fs::write(target.join(".agents/settings.json"), b"keep settings\n")?;
        Ok(())
    })?;
    let target = harness
        .plan
        .target_codex_home
        .parent()
        .unwrap()
        .join(".agents/skills/faster-whisper/.clawdhubignore");
    let sibling = harness
        .plan
        .target_codex_home
        .parent()
        .unwrap()
        .join(".agents/settings.json");
    let report = apply_restore(harness.plan.clone(), harness.options())?;
    assert_eq!(fs::read(&target)?, b"new skill\n");
    assert!(report.verification.files_valid);
    rollback(report.transaction_id)?;
    assert!(!target.exists());
    assert_eq!(fs::read(sibling)?, b"keep settings\n");
    Ok(())
}

#[test]
fn unchanged_project_files_remain_owned_by_the_new_transaction() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    apply_restore(harness.plan.clone(), harness.options())?;
    let preview = inspect_package(&harness.plan.package_path)?;
    let target = TargetInventory {
        codex_home: harness.plan.target_codex_home.clone(),
        target_os: current_source_os(),
        target_arch: "x86_64".into(),
        counts: ContentCounts::default(),
        projects: vec![],
        conversations: vec![],
    };
    let plan = build_restore_plan(&preview, &target, &harness.plan.projects_root)?;
    assert!(plan
        .operations
        .iter()
        .filter(|op| op.package_source.starts_with("projects/"))
        .all(|op| op.action == ChangeKind::Unchanged));
    let report = apply_restore(plan, harness.options())?;
    let summary = transaction_summary(report.transaction_id)?.unwrap();
    assert_eq!(
        summary.restored_project_paths,
        vec![fs::canonicalize(harness.plan.projects_root.join("visual"))?]
    );
    Ok(())
}

#[test]
fn successful_restore_commits_with_layered_verification() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let before = snapshot_mutable_targets(&harness.plan)?;

    let report = apply_restore(harness.plan.clone(), harness.options())?;

    assert_eq!(report.package_id, harness.plan.package_id);
    assert!(report.restored_files > 0);
    assert!(report.restored_bytes > 0);
    assert!(report.verification.package_checksum_valid);
    assert!(report.verification.files_valid);
    assert!(report.verification.sessions_valid);
    assert!(report.verification.session_index_valid);
    assert!(report.verification.sqlite_threads_valid);
    assert!(report.verification.path_mapping_valid);
    assert!(report.verification.forbidden_files_absent);
    assert!(report.verification.project_files_valid);
    assert!(!report.verification.app_registration_valid);
    assert!(!report.verification.app_visible_ready);
    assert_ne!(snapshot_mutable_targets(&harness.plan)?, before);

    let journal = harness.read_journal(report.transaction_id)?;
    assert_eq!(journal["status"], "committed");
    assert_eq!(
        PathBuf::from(journal["backup_root"].as_str().unwrap()),
        fs::canonicalize(&harness.backup_root)?
    );
    let operations = journal["operations"].as_array().unwrap();
    assert!(operations.len() >= harness.plan.operations.len() + 3);
    assert!(operations.iter().any(|operation| {
        operation["target"] == harness.plan.sessions[0].target.to_string_lossy().as_ref()
            && operation["backup_kind"] == "absent"
    }));
    Ok(())
}

#[test]
fn replacing_a_conflicting_project_file_is_backed_up_and_rollback_safe(
) -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let project_operation = harness
        .plan
        .operations
        .iter()
        .find(|operation| {
            operation.package_source.starts_with("projects/")
                && operation.package_source.ends_with("README.md")
        })
        .ok_or("fixture project README operation is missing")?;
    let target_path = project_operation.target.clone();
    fs::create_dir_all(target_path.parent().ok_or("project target has no parent")?)?;
    let local_contents = b"# Keep this local version until replacement is committed\n";
    fs::write(&target_path, local_contents)?;
    let package_contents = fs::read(harness._fixture.project_path.join("README.md"))?;

    let preview = inspect_package(&harness.plan.package_path)?;
    let target = TargetInventory {
        codex_home: harness.plan.target_codex_home.clone(),
        target_os: current_source_os(),
        target_arch: "x86_64".into(),
        counts: ContentCounts::default(),
        projects: vec![],
        conversations: vec![],
    };
    let plan = build_restore_plan_with_conflict_resolution(
        &preview,
        &target,
        &harness.plan.projects_root,
        Some(FileConflictResolution::UsePackage),
    )?;
    let replacement = plan
        .operations
        .iter()
        .find(|operation| operation.target == target_path)
        .ok_or("resolved project operation is missing")?;
    assert_eq!(replacement.action, ChangeKind::Update);
    assert!(replacement.rollback_required);

    let report = apply_restore(plan, harness.options())?;
    assert_eq!(fs::read(&target_path)?, package_contents);

    let journal = harness.read_journal(report.transaction_id)?;
    let journal_operation = journal["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|operation| operation["target"] == target_path.to_string_lossy().as_ref())
        .ok_or("project replacement was not recorded in the transaction")?;
    assert_eq!(journal_operation["backup_kind"], "file");

    let rollback_report = rollback(report.transaction_id)?;
    assert!(rollback_report.restored_files > 0);
    assert_eq!(fs::read(target_path)?, local_contents);
    Ok(())
}

#[test]
fn preserved_plugin_version_is_not_written_or_backed_up() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let (plan, marker, runtime) = plan_existing_plugin_version(&harness)?;
    let marker_before = fs::read(&marker)?;
    let runtime_before = fs::read(&runtime)?;

    assert!(plan
        .operations
        .iter()
        .filter(|operation| operation.package_source.starts_with("codex/plugins/cache/"))
        .all(|operation| operation.action == ChangeKind::Preserve));
    assert_eq!(plan.conflict_count, 0);

    let report = apply_restore(plan, harness.options())?;

    assert!(report.verification.files_valid);
    assert_eq!(fs::read(marker)?, marker_before);
    assert_eq!(fs::read(runtime)?, runtime_before);
    let journal = harness.read_journal(report.transaction_id)?;
    assert!(journal["operations"]
        .as_array()
        .unwrap()
        .iter()
        .all(|operation| {
            !operation["package_source"]
                .as_str()
                .is_some_and(|source| source.starts_with("codex/plugins/cache/"))
        }));
    Ok(())
}

#[test]
fn preserved_plugin_change_after_planning_stops_before_transaction() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let (plan, _, runtime) = plan_existing_plugin_version(&harness)?;
    fs::write(&runtime, b"changed after planning\n")?;

    let error = apply_restore(plan, harness.options()).unwrap_err();

    assert_eq!(error.code, ErrorCode::RestoreFailed);
    assert!(error
        .message
        .contains("preserved target changed after planning"));
    assert!(!harness.transactions_dir().exists());
    Ok(())
}

#[test]
fn transaction_history_lists_committed_and_rolled_back_journals_without_mutation(
) -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let report = apply_restore_by_id(harness.plan.plan_id, harness.options())?;

    let committed = list_transactions()?;

    assert_eq!(committed.len(), 1);
    assert_eq!(committed[0].transaction_id, report.transaction_id);
    assert_eq!(committed[0].status, RecoveryStatus::Committed);
    assert_eq!(
        committed[0].restored_project_paths,
        vec![fs::canonicalize(harness.plan.projects_root.join("visual"))?]
    );
    assert_eq!(harness.single_journal_status()?, RecoveryStatus::Committed);

    rollback(report.transaction_id)?;
    let rolled_back = list_transactions()?;

    assert_eq!(rolled_back.len(), 1);
    assert_eq!(rolled_back[0].status, RecoveryStatus::RolledBack);
    assert_eq!(harness.single_journal_status()?, RecoveryStatus::RolledBack);
    Ok(())
}

#[test]
fn malformed_unrelated_journal_is_isolated_from_history_and_direct_rollback(
) -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let report = apply_restore_by_id(harness.plan.plan_id, harness.options())?;
    fs::write(harness.transactions_dir().join("notes.json"), b"not-json")?;

    let history = list_transaction_history()?;

    assert_eq!(history.transactions.len(), 1);
    assert_eq!(
        history.transactions[0].transaction_id,
        report.transaction_id
    );
    assert_eq!(history.warnings.len(), 1);
    assert!(history.warnings[0].contains("notes.json"));
    assert_eq!(
        transaction_summary(report.transaction_id)?
            .expect("requested transaction")
            .status,
        RecoveryStatus::Committed
    );

    let rollback_report = rollback(report.transaction_id)?;
    assert!(rollback_report.success);
    Ok(())
}

#[test]
fn os_rollback_claim_excludes_independent_owners_without_changing_the_journal(
) -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let report = apply_restore_by_id(harness.plan.plan_id, harness.options())?;
    let journal_path = harness.journal_path(report.transaction_id);
    let before = fs::read(&journal_path)?;
    let first_owner = claim_transaction_rollback(report.transaction_id)?;

    let error = rollback(report.transaction_id).unwrap_err();

    assert_eq!(error.code, ErrorCode::RollbackFailed);
    assert!(error.message.contains("already in progress"));
    assert_eq!(fs::read(&journal_path)?, before);

    drop(first_owner);
    assert!(rollback(report.transaction_id)?.success);
    Ok(())
}

#[test]
fn empty_transaction_history_does_not_create_app_data_directories() -> Result<(), Box<dyn Error>> {
    let _env_lock = APP_DATA_ENV_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let local_app_data = tempfile::tempdir()?;
    let previous = env::var_os("LOCALAPPDATA");
    env::set_var("LOCALAPPDATA", local_app_data.path());
    let application_root = local_app_data.path().join("com.rehome.desktop");

    let history = list_transactions();
    let application_root_created = application_root.exists();

    if let Some(value) = previous {
        env::set_var("LOCALAPPDATA", value);
    } else {
        env::remove_var("LOCALAPPDATA");
    }
    assert!(history?.is_empty());
    assert!(!application_root_created);
    Ok(())
}

#[test]
fn failure_after_project_copy_rolls_every_target_back_exactly() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let before = snapshot_mutable_targets(&harness.plan)?;
    let session_target = &harness.plan.sessions[0].target;
    fs::create_dir_all(session_target.parent().unwrap())?;
    let lock_path = session_target.parent().unwrap().join(format!(
        ".{}.codex-rehome.lock",
        session_target.file_name().unwrap().to_string_lossy()
    ));
    fs::write(&lock_path, b"test harness failure injection")?;

    let error = apply_restore(harness.plan.clone(), harness.options()).unwrap_err();

    assert_eq!(error.code, ErrorCode::RestoreFailed);
    assert_eq!(snapshot_mutable_targets(&harness.plan)?, before);
    assert!(!harness
        .plan
        .projects_root
        .join("visual")
        .join("README.md")
        .exists());
    assert_eq!(harness.single_journal_status()?, RecoveryStatus::RolledBack);
    let journal = fs::read_dir(harness.transactions_dir())?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .expect("rolled-back restore should retain a JSON transaction journal");
    let journal: Value = serde_json::from_slice(&fs::read(journal)?)?;
    let copied_project = journal["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|operation| {
            operation["package_source"]
                .as_str()
                .unwrap()
                .ends_with("/README.md")
        })
        .unwrap();
    assert_ne!(copied_project["applied_state"], Value::Null);
    Ok(())
}

#[test]
fn sqlite_update_failure_rolls_project_index_and_database_back_exactly(
) -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::RequiredColumnWithoutDefault)?;
    let before = snapshot_mutable_targets(&harness.plan)?;

    let error = apply_restore(harness.plan.clone(), harness.options()).unwrap_err();

    assert_eq!(error.code, ErrorCode::RestoreFailed);
    assert!(
        error.message.contains("SQLite") || error.message.contains("sqlite"),
        "{error:?}"
    );
    assert_eq!(snapshot_mutable_targets(&harness.plan)?, before);
    assert_eq!(harness.single_journal_status()?, RecoveryStatus::RolledBack);
    Ok(())
}

#[test]
fn sqlite_wal_update_failure_rolls_back_without_leaving_sidecars() -> Result<(), Box<dyn Error>> {
    let mut harness = RestoreHarness::new(DatabaseSchema::RequiredColumnWithoutDefault)?;
    let database = harness.plan.target_codex_home.join("state_5.sqlite");
    let connection = Connection::open(&database)?;
    connection.pragma_update(None, "journal_mode", "WAL")?;
    drop(connection);
    let preview = inspect_package(&harness.plan.package_path)?;
    let target = TargetInventory {
        codex_home: harness.plan.target_codex_home.clone(),
        target_os: current_source_os(),
        target_arch: "x86_64".into(),
        counts: ContentCounts::default(),
        projects: vec![],
        conversations: vec![],
    };
    harness.plan = build_restore_plan(&preview, &target, &harness.plan.projects_root)?;

    let error = apply_restore(harness.plan.clone(), harness.options()).unwrap_err();

    assert_eq!(error.code, ErrorCode::RestoreFailed, "{error:?}");
    assert_eq!(harness.single_journal_status()?, RecoveryStatus::RolledBack);
    for suffix in ["-wal", "-shm", "-journal"] {
        assert!(!sqlite_sidecar(&database, suffix).exists());
    }
    let restored = Connection::open(&database)?;
    let thread_count: i64 =
        restored.query_row("SELECT COUNT(*) FROM threads", [], |row| row.get(0))?;
    assert_eq!(thread_count, 0);
    Ok(())
}

#[test]
fn sqlite_wal_verification_failure_refreshes_sidecars_before_rollback() -> Result<(), Box<dyn Error>>
{
    let mut harness = RestoreHarness::new_with_setup(DatabaseSchema::Compatible, |package, _| {
        replace_selected_session_payload(
            package,
            format!(
                "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{THREAD_ID}\",\"title\":\"Synthetic migration thread\"}}}}\n"
            )
            .as_bytes(),
        )
    })?;
    let database = harness.plan.target_codex_home.join("state_5.sqlite");
    let connection = Connection::open(&database)?;
    connection.pragma_update(None, "journal_mode", "WAL")?;
    drop(connection);
    let preview = inspect_package(&harness.plan.package_path)?;
    let target = TargetInventory {
        codex_home: harness.plan.target_codex_home.clone(),
        target_os: current_source_os(),
        target_arch: "x86_64".into(),
        counts: ContentCounts::default(),
        projects: vec![],
        conversations: vec![],
    };
    harness.plan = build_restore_plan(&preview, &target, &harness.plan.projects_root)?;

    let error = apply_restore(harness.plan.clone(), harness.options()).unwrap_err();

    assert_eq!(error.code, ErrorCode::RestoreFailed, "{error:?}");
    assert!(error.message.contains("path_mapping_valid: false"));
    assert_eq!(harness.single_journal_status()?, RecoveryStatus::RolledBack);
    for suffix in ["-wal", "-shm", "-journal"] {
        assert!(!sqlite_sidecar(&database, suffix).exists());
    }
    Ok(())
}

#[test]
fn sqlite_wal_successful_verification_records_sidecars_for_immediate_rollback(
) -> Result<(), Box<dyn Error>> {
    let harness = wal_restore_harness()?;
    let database = harness.plan.target_codex_home.join("state_5.sqlite");
    let index = harness.plan.target_codex_home.join("session_index.jsonl");
    let index_before = fs::read(&index)?;
    let package_before = fs::read(&harness.plan.package_path)?;
    let report = apply_restore(harness.plan.clone(), harness.options())?;
    assert!(report.verification.sqlite_threads_valid && report.verification.sessions_valid);
    for suffix in ["-wal", "-shm"] {
        assert!(sqlite_sidecar(&database, suffix).exists());
    }

    assert!(rollback(report.transaction_id)?.success);

    assert_eq!(harness.single_journal_status()?, RecoveryStatus::RolledBack);
    assert_eq!(fs::read(&index)?, index_before);
    assert_eq!(fs::read(&harness.plan.package_path)?, package_before);
    assert!(!harness.plan.sessions[0].target.exists());
    for suffix in ["-wal", "-shm", "-journal"] {
        assert!(!sqlite_sidecar(&database, suffix).exists());
    }
    let restored = Connection::open(&database)?;
    assert_eq!(
        restored.query_row("SELECT COUNT(*) FROM threads", [], |r| r.get::<_, i64>(0))?,
        0
    );
    assert_eq!(
        restored.query_row("SELECT value FROM original_marker", [], |r| r
            .get::<_, String>(0))?,
        "keep original data"
    );
    assert_eq!(
        restored.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))?,
        "ok"
    );
    assert!(rollback(report.transaction_id)?.success);
    Ok(())
}

#[test]
fn sqlite_wal_verification_read_error_records_sidecars_before_automatic_rollback(
) -> Result<(), Box<dyn Error>> {
    let harness = wal_restore_harness()?;
    let database = harness.plan.target_codex_home.join("state_5.sqlite");
    let connection = Connection::open(&database)?;
    connection.execute_batch("INSERT INTO threads(id,cwd,title) VALUES ('99999999-9999-4999-8999-999999999999',X'010203','existing blob cwd');")?;
    drop(connection);
    let mut harness = harness;
    replan_wal_harness(&mut harness)?;

    let error = apply_restore(harness.plan.clone(), harness.options()).unwrap_err();

    assert_eq!(error.code, ErrorCode::RestoreFailed, "{error:?}");
    assert!(
        error.message.contains("could not read restored SQLite row"),
        "{error:?}"
    );
    assert_eq!(harness.single_journal_status()?, RecoveryStatus::RolledBack);
    assert!(!harness.plan.sessions[0].target.exists());
    for suffix in ["-wal", "-shm", "-journal"] {
        assert!(!sqlite_sidecar(&database, suffix).exists());
    }
    let restored = Connection::open(&database)?;
    assert_eq!(
        restored.query_row("SELECT COUNT(*) FROM threads", [], |r| r.get::<_, i64>(0))?,
        1
    );
    assert_eq!(
        restored.query_row("SELECT cwd FROM threads", [], |r| r.get::<_, Vec<u8>>(0))?,
        vec![1, 2, 3]
    );
    Ok(())
}

#[test]
fn sqlite_wal_rollback_rejects_changed_sidecar_before_any_target_is_reverted(
) -> Result<(), Box<dyn Error>> {
    let harness = wal_restore_harness()?;
    let report = apply_restore(harness.plan.clone(), harness.options())?;
    let database = harness.plan.target_codex_home.join("state_5.sqlite");
    let wal = sqlite_sidecar(&database, "-wal");
    let mut bytes = fs::read(&wal)?;
    bytes.extend(b"external WAL change must survive");
    fs::write(&wal, &bytes)?;
    let before = snapshot_mutable_targets(&harness.plan)?;

    let error = rollback(report.transaction_id).unwrap_err();

    assert_eq!(error.code, ErrorCode::RollbackFailed, "{error:?}");
    assert_eq!(fs::read(wal)?, bytes);
    assert_eq!(snapshot_mutable_targets(&harness.plan)?, before);
    Ok(())
}

#[test]
fn sqlite_wal_rollback_rejects_same_content_new_sidecar_identity_before_mutation(
) -> Result<(), Box<dyn Error>> {
    let harness = wal_restore_harness()?;
    let report = apply_restore(harness.plan.clone(), harness.options())?;
    let database = harness.plan.target_codex_home.join("state_5.sqlite");
    let wal = sqlite_sidecar(&database, "-wal");
    let bytes = fs::read(&wal)?;
    fs::rename(&wal, harness._fixture.root.join("retained-original-wal"))?;
    fs::write(&wal, &bytes)?;
    let before = snapshot_mutable_targets(&harness.plan)?;

    let error = rollback(report.transaction_id).unwrap_err();

    assert_eq!(error.code, ErrorCode::RollbackFailed, "{error:?}");
    assert_eq!(fs::read(wal)?, bytes);
    assert_eq!(snapshot_mutable_targets(&harness.plan)?, before);
    Ok(())
}

#[test]
fn sqlite_wal_rollback_preserves_committed_external_work_before_any_revert(
) -> Result<(), Box<dyn Error>> {
    let harness = wal_restore_harness()?;
    let report = apply_restore(harness.plan.clone(), harness.options())?;
    let database = harness.plan.target_codex_home.join("state_5.sqlite");
    let writer = Connection::open(&database)?;
    writer.pragma_update(None, "wal_autocheckpoint", 0)?;
    writer.execute_batch("CREATE TABLE external_work(value TEXT NOT NULL); INSERT INTO external_work VALUES ('keep newer committed work');")?;
    let before = snapshot_mutable_targets(&harness.plan)?;

    let error = rollback(report.transaction_id).unwrap_err();

    assert_eq!(error.code, ErrorCode::RollbackFailed, "{error:?}");
    assert_eq!(snapshot_mutable_targets(&harness.plan)?, before);
    assert_eq!(
        writer.query_row("SELECT value FROM external_work", [], |r| r
            .get::<_, String>(0))?,
        "keep newer committed work"
    );
    Ok(())
}

#[test]
fn sqlite_wal_rollback_resumes_owned_quarantine_before_progress_checkpoint(
) -> Result<(), Box<dyn Error>> {
    for source in [
        "codex/metadata/threads.json",
        "codex/metadata/sqlite-sidecar-wal",
    ] {
        let harness = wal_restore_harness()?;
        let report = apply_restore(harness.plan.clone(), harness.options())?;
        let mut journal = harness.read_journal(report.transaction_id)?;
        journal["status"] = Value::String("rolling_back".into());
        let (index, operation) = journal["operations"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .enumerate()
            .find(|(_, operation)| operation["package_source"] == source)
            .unwrap();
        let target = PathBuf::from(operation["target"].as_str().unwrap());
        let quarantine_name = rollback_quarantine_name(report.transaction_id, index);
        fs::rename(&target, target.parent().unwrap().join(&quarantine_name))?;
        operation["rollback_quarantine"] = Value::String(quarantine_name);
        fs::write(
            harness.journal_path(report.transaction_id),
            serde_json::to_vec_pretty(&journal)?,
        )?;

        assert!(rollback(report.transaction_id)?.success, "{source}");
        assert_eq!(harness.single_journal_status()?, RecoveryStatus::RolledBack);
        let database = harness.plan.target_codex_home.join("state_5.sqlite");
        for suffix in ["-wal", "-shm", "-journal"] {
            assert!(!sqlite_sidecar(&database, suffix).exists());
        }
        let restored = Connection::open(database)?;
        assert_eq!(
            restored.query_row("SELECT value FROM original_marker", [], |r| r
                .get::<_, String>(0))?,
            "keep original data"
        );
    }
    Ok(())
}

#[test]
fn sqlite_wal_rollback_rejects_same_content_new_database_identity_before_mutation(
) -> Result<(), Box<dyn Error>> {
    let harness = wal_restore_harness()?;
    let report = apply_restore(harness.plan.clone(), harness.options())?;
    let database = harness.plan.target_codex_home.join("state_5.sqlite");
    let bytes = fs::read(&database)?;
    fs::rename(
        &database,
        harness._fixture.root.join("retained-original-database"),
    )?;
    fs::write(&database, &bytes)?;
    let before = snapshot_mutable_targets(&harness.plan)?;

    let error = rollback(report.transaction_id).unwrap_err();

    assert_eq!(error.code, ErrorCode::RollbackFailed, "{error:?}");
    assert_eq!(fs::read(database)?, bytes);
    assert_eq!(snapshot_mutable_targets(&harness.plan)?, before);
    Ok(())
}

fn wal_restore_harness() -> Result<RestoreHarness, Box<dyn Error>> {
    let mut harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let database = harness.plan.target_codex_home.join("state_5.sqlite");
    let connection = Connection::open(&database)?;
    connection.execute_batch("CREATE TABLE original_marker(value TEXT NOT NULL); INSERT INTO original_marker VALUES ('keep original data');")?;
    connection.pragma_update(None, "journal_mode", "WAL")?;
    drop(connection);
    replan_wal_harness(&mut harness)?;
    Ok(harness)
}

fn replan_wal_harness(harness: &mut RestoreHarness) -> Result<(), Box<dyn Error>> {
    let preview = inspect_package(&harness.plan.package_path)?;
    let target = TargetInventory {
        codex_home: harness.plan.target_codex_home.clone(),
        target_os: current_source_os(),
        target_arch: "x86_64".into(),
        counts: ContentCounts::default(),
        projects: vec![],
        conversations: vec![],
    };
    harness.plan = build_restore_plan(&preview, &target, &harness.plan.projects_root)?;
    Ok(())
}

#[test]
fn index_failure_before_sqlite_write_restores_a_wal_snapshot_without_false_conflict(
) -> Result<(), Box<dyn Error>> {
    let mut harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let database = harness.plan.target_codex_home.join("state_5.sqlite");
    let generator = harness._fixture.root.join("rollback-generator.sqlite");
    fs::copy(&database, &generator)?;
    let keeper = Connection::open(&generator)?;
    keeper.pragma_update(None, "journal_mode", "WAL")?;
    keeper.pragma_update(None, "wal_autocheckpoint", 0)?;
    keeper.execute_batch(
        "CREATE TABLE rollback_marker(value TEXT NOT NULL);\
         INSERT INTO rollback_marker VALUES ('from-wal');",
    )?;
    fs::copy(&generator, &database)?;
    for suffix in ["-wal", "-shm"] {
        let source = sqlite_sidecar(&generator, suffix);
        if source.exists() {
            fs::copy(source, sqlite_sidecar(&database, suffix))?;
        }
    }
    drop(keeper);
    assert!(sqlite_sidecar(&database, "-wal").exists());
    fs::write(
        harness.plan.target_codex_home.join("session_index.jsonl"),
        b"{}\n",
    )?;
    let preview = inspect_package(&harness.plan.package_path)?;
    let target = TargetInventory {
        codex_home: harness.plan.target_codex_home.clone(),
        target_os: current_source_os(),
        target_arch: "x86_64".into(),
        counts: ContentCounts::default(),
        projects: vec![],
        conversations: vec![],
    };
    harness.plan = build_restore_plan(&preview, &target, &harness.plan.projects_root)?;

    let error = apply_restore(harness.plan.clone(), harness.options()).unwrap_err();

    assert_eq!(error.code, ErrorCode::RestoreFailed, "{error:?}");
    assert!(!error.message.contains("automatic rollback failed"));
    assert_eq!(harness.single_journal_status()?, RecoveryStatus::RolledBack);
    let restored = Connection::open(database)?;
    let marker: String =
        restored.query_row("SELECT value FROM rollback_marker", [], |row| row.get(0))?;
    assert_eq!(marker, "from-wal");
    Ok(())
}

#[test]
fn backup_root_must_not_overlap_projects_root() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let error = apply_restore(
        harness.plan.clone(),
        RestoreOptions {
            codex_closed_confirmed: true,
            backup_root: harness.plan.projects_root.clone(),
            register_projects: false,
        },
    )
    .unwrap_err();

    assert_eq!(error.code, ErrorCode::RestoreFailed);
    assert!(error.message.contains("must not overlap"));
    assert!(!harness.transactions_dir().exists());
    Ok(())
}

#[test]
fn restart_discovers_an_incomplete_journal_from_app_data() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let before = snapshot_mutable_targets(&harness.plan)?;
    let report = apply_restore(harness.plan.clone(), harness.options())?;
    let journal_path = harness.journal_path(report.transaction_id);
    let mut journal: Value = serde_json::from_slice(&fs::read(&journal_path)?)?;
    journal["status"] = Value::String("applying".into());
    for operation in journal["operations"].as_array_mut().unwrap() {
        operation["applied_hash"] = Value::Null;
    }
    fs::write(&journal_path, serde_json::to_vec_pretty(&journal)?)?;

    let pending = recover_incomplete_transactions()?;

    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].transaction_id, report.transaction_id);
    assert_eq!(pending[0].status, RecoveryStatus::Applying);
    assert_eq!(
        pending[0].backup_root,
        fs::canonicalize(&harness.backup_root)?
    );
    assert!(rollback(report.transaction_id)?.success);
    assert_eq!(snapshot_mutable_targets(&harness.plan)?, before);
    Ok(())
}

#[test]
fn user_rollback_restores_exact_pre_restore_hashes_and_tombstones() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let before = snapshot_mutable_targets(&harness.plan)?;
    let report = apply_restore(harness.plan.clone(), harness.options())?;

    let rollback_report = rollback(report.transaction_id)?;

    assert!(rollback_report.success);
    assert!(rollback_report.restored_files > 0);
    assert_eq!(snapshot_mutable_targets(&harness.plan)?, before);
    assert_eq!(harness.single_journal_status()?, RecoveryStatus::RolledBack);
    Ok(())
}

#[test]
fn rollback_recovers_applied_states_from_sharded_checkpoints() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let before = snapshot_mutable_targets(&harness.plan)?;
    let report = apply_restore(harness.plan.clone(), harness.options())?;
    let journal_path = harness.journal_path(report.transaction_id);
    let mut journal = harness.read_journal(report.transaction_id)?;
    journal["status"] = Value::String("applying".into());
    for operation in journal["operations"].as_array_mut().unwrap() {
        operation["applied_hash"] = Value::Null;
        operation["applied_state"] = Value::Null;
        operation["applied_database_hash"] = Value::Null;
    }
    fs::write(&journal_path, serde_json::to_vec_pretty(&journal)?)?;

    let rollback_report = rollback(report.transaction_id)?;

    assert!(rollback_report.success);
    assert_eq!(snapshot_mutable_targets(&harness.plan)?, before);
    Ok(())
}

#[test]
fn restore_requires_explicit_confirmation_that_current_work_is_saved() -> Result<(), Box<dyn Error>>
{
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let mut options = harness.options();
    options.codex_closed_confirmed = false;

    let error = apply_restore(harness.plan.clone(), options).unwrap_err();

    assert_eq!(error.code, ErrorCode::CodexRunning);
    assert!(!harness.transactions_dir().exists());
    Ok(())
}

#[test]
fn apply_rejects_caller_forged_roots_before_any_write() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let outside = tempfile::tempdir()?;
    let forged_target = outside.path().join("README.md");
    let mut forged = harness.plan.clone();
    let operation = forged
        .operations
        .iter_mut()
        .find(|operation| operation.package_source.ends_with("/README.md"))
        .unwrap();
    operation.target = forged_target.clone();
    forged.projects_root = outside.path().to_path_buf();

    let error = apply_restore(forged, harness.options()).unwrap_err();

    assert_eq!(error.code, ErrorCode::RestoreFailed);
    assert!(error.message.contains("plan") && error.message.contains("server"));
    assert!(!forged_target.exists());
    assert!(!harness.transactions_dir().exists());
    Ok(())
}

#[test]
fn leading_bom_session_restores_and_verifies() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new_with_setup(DatabaseSchema::Compatible, |package, _| {
        let preview = inspect_package(package)?;
        let source = &preview.manifest.conversations[0].archive_path;
        let mut archive = ZipArchive::new(fs::File::open(package)?)?;
        let mut replacement = vec![0xef, 0xbb, 0xbf];
        std::io::copy(&mut archive.by_name(source)?, &mut replacement)?;
        drop(archive);
        replace_selected_session_payload(package, &replacement)
    })?;
    let package_before = fs::read(&harness.plan.package_path)?;
    let report = apply_restore(harness.plan.clone(), harness.options())?;
    assert!(report.verification.files_valid);
    assert!(report.verification.sessions_valid);
    assert!(report.verification.sqlite_threads_valid);
    assert!(report.verification.session_index_valid);
    assert!(report.verification.path_mapping_valid);
    for session in &harness.plan.sessions {
        let restored = fs::read(&session.target)?;
        assert!(!restored.starts_with(&[0xef, 0xbb, 0xbf]));
        assert_eq!(
            format!("{:x}", Sha256::digest(&restored)),
            session.expected_final_content_hash
        );
        for line in std::str::from_utf8(&restored)?
            .lines()
            .filter(|line| !line.is_empty())
        {
            serde_json::from_str::<Value>(line)?;
        }
    }
    assert_eq!(fs::read(&harness.plan.package_path)?, package_before);
    assert!(rollback(report.transaction_id)?.success);
    Ok(())
}

#[test]
fn opaque_plan_id_applies_the_server_held_plan() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;

    let report = apply_restore_by_id(harness.plan.plan_id, harness.options())?;

    assert_eq!(report.package_id, harness.plan.package_id);
    assert_eq!(harness.single_journal_status()?, RecoveryStatus::Committed);
    Ok(())
}

#[test]
fn forbidden_package_is_rejected_before_journal_or_backup_creation() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new_with_setup(DatabaseSchema::Compatible, |package_path, _| {
        let preview = inspect_package(package_path)?;
        let name = format!("{}/.env", preview.manifest.projects[0].archive_path);
        add_forbidden_payload(package_path, &name, b"SECRET=1\n")
    })?;
    assert!(inspect_package(&harness.plan.package_path)?.forbidden_files_total > 0);

    let error = apply_restore(harness.plan.clone(), harness.options()).unwrap_err();

    assert_eq!(error.code, ErrorCode::PackageInvalid);
    assert!(error.message.contains("forbidden"));
    assert!(!harness.transactions_dir().exists());
    assert!(!harness.backup_root.exists());
    Ok(())
}

#[test]
fn changed_noop_target_prevents_commit() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new_with_setup(DatabaseSchema::Compatible, |_, target_root| {
        let target = target_root
            .join("projects")
            .join("visual")
            .join("README.md");
        fs::create_dir_all(target.parent().unwrap())?;
        fs::write(target, b"# Visual project\n")?;
        Ok(())
    })?;
    let operation = harness
        .plan
        .operations
        .iter()
        .find(|operation| operation.package_source.ends_with("/README.md"))
        .unwrap();
    assert_eq!(operation.action, ChangeKind::Unchanged);
    fs::write(&operation.target, b"changed after planning\n")?;

    let error = apply_restore(harness.plan.clone(), harness.options()).unwrap_err();

    assert_eq!(error.code, ErrorCode::RestoreFailed);
    assert!(error.message.contains("changed") || error.message.contains("verification"));
    assert_ne!(harness.single_journal_status()?, RecoveryStatus::Committed);
    Ok(())
}

#[test]
fn corrupted_ready_session_index_prevents_commit_when_bridge_write_was_omitted(
) -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let plan = ready_restore_plan(&harness)?;
    let index_path = plan.target_codex_home.join("session_index.jsonl");
    fs::write(&index_path, b"{\"id\":\"unrelated\"}\n")?;

    let error = apply_restore(plan, harness.options()).unwrap_err();

    assert_eq!(error.code, ErrorCode::RestoreFailed);
    assert!(error.message.contains("verification"));
    assert_eq!(fs::read(&index_path)?, b"{\"id\":\"unrelated\"}\n");
    Ok(())
}

#[test]
fn corrupted_ready_sqlite_row_prevents_commit_when_bridge_write_was_omitted(
) -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let plan = ready_restore_plan(&harness)?;
    let database = plan.target_codex_home.join("state_5.sqlite");
    Connection::open(&database)?.execute("DELETE FROM threads", [])?;

    let error = apply_restore(plan, harness.options()).unwrap_err();

    assert_eq!(error.code, ErrorCode::RestoreFailed);
    assert!(error.message.contains("verification"));
    let remaining: i64 =
        Connection::open(database)?
            .query_row("SELECT COUNT(*) FROM threads", [], |row| row.get(0))?;
    assert_eq!(remaining, 0);
    Ok(())
}

#[test]
fn recovery_reports_corrupt_uuid_named_journal() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    fs::create_dir_all(harness.transactions_dir())?;
    fs::write(
        harness
            .transactions_dir()
            .join(format!("{}.json", Uuid::new_v4())),
        b"{not-json",
    )?;

    let first = recover_incomplete_transactions().unwrap_err();
    let second = recover_incomplete_transactions().unwrap_err();

    assert_eq!(first.code, ErrorCode::RollbackFailed);
    assert_eq!(first.message, second.message);
    assert!(first.message.contains("journal") && first.message.contains("invalid"));
    Ok(())
}

#[test]
fn recovery_reports_non_uuid_json_entry_as_an_invalid_journal() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    fs::create_dir_all(harness.transactions_dir())?;
    fs::write(harness.transactions_dir().join("notes.json"), b"{}")?;

    let first = recover_incomplete_transactions().unwrap_err();
    let second = recover_incomplete_transactions().unwrap_err();

    assert_eq!(first.code, ErrorCode::RollbackFailed);
    assert_eq!(first.message, second.message);
    assert!(first.message.contains("journal") && first.message.contains("UUID"));
    Ok(())
}

#[test]
fn recovery_skips_unrelated_non_json_file() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    fs::create_dir_all(harness.transactions_dir())?;
    fs::write(
        harness.transactions_dir().join("notes.txt"),
        b"not a journal",
    )?;

    assert!(recover_incomplete_transactions()?.is_empty());
    Ok(())
}

#[test]
fn recovery_reports_uuid_named_directory_as_an_invalid_journal() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let path = harness
        .transactions_dir()
        .join(format!("{}.json", Uuid::new_v4()));
    fs::create_dir_all(&path)?;

    let first = recover_incomplete_transactions().unwrap_err();
    let second = recover_incomplete_transactions().unwrap_err();

    assert_eq!(first.code, ErrorCode::RollbackFailed);
    assert_eq!(first.message, second.message);
    assert!(first.message.contains("journal") && first.message.contains("regular file"));
    Ok(())
}

#[test]
fn recovery_reports_uuid_named_symlink_as_an_invalid_journal() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    fs::create_dir_all(harness.transactions_dir())?;
    let real = harness.transactions_dir().join("real-journal.json");
    let linked = harness
        .transactions_dir()
        .join(format!("{}.json", Uuid::new_v4()));
    fs::write(&real, b"{}")?;
    if let Err(error) = create_file_symlink(&real, &linked) {
        if windows_symlink_privilege_is_unavailable(&error) {
            eprintln!("skipping journal symlink test: Windows symlink privilege unavailable");
            return Ok(());
        }
        return Err(error.into());
    }

    let first = recover_incomplete_transactions().unwrap_err();
    let second = recover_incomplete_transactions().unwrap_err();

    assert_eq!(first.code, ErrorCode::RollbackFailed);
    assert_eq!(first.message, second.message);
    assert!(first.message.contains("journal") && first.message.contains("regular file"));
    Ok(())
}

#[test]
fn rollback_rejects_same_content_replacement_with_a_new_identity() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let report = apply_restore(harness.plan.clone(), harness.options())?;
    let target = harness.plan.sessions[0].target.clone();
    let replacement = target.with_extension("replacement");
    let applied = fs::read(&target)?;
    fs::write(&replacement, &applied)?;
    fs::remove_file(&target)?;
    fs::rename(&replacement, &target)?;

    let error = rollback(report.transaction_id).unwrap_err();

    assert_eq!(error.code, ErrorCode::RollbackFailed);
    assert!(
        error.message.contains("identity") || error.message.contains("conflict"),
        "{error:?}"
    );
    assert_eq!(fs::read(&target)?, applied);
    Ok(())
}

#[test]
fn rollback_preserves_replacement_created_after_target_was_quarantined(
) -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let report = apply_restore(harness.plan.clone(), harness.options())?;
    let journal_path = harness.journal_path(report.transaction_id);
    let mut journal = harness.read_journal(report.transaction_id)?;
    journal["status"] = Value::String("rolling_back".into());
    let (index, operation) = journal["operations"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .enumerate()
        .find(|(_, operation)| operation["backup_kind"] == "absent")
        .unwrap();
    let target = PathBuf::from(operation["target"].as_str().unwrap());
    let quarantine_name = rollback_quarantine_name(report.transaction_id, index);
    let quarantine = target.parent().unwrap().join(&quarantine_name);
    let applied = fs::read(&target)?;
    fs::rename(&target, &quarantine)?;
    let replacement = b"replacement created while rollback was verifying quarantine\n";
    fs::write(&target, replacement)?;
    operation["rollback_quarantine"] = Value::String(quarantine_name);
    operation["rollback_progress"] = Value::String("target_quarantined".into());
    fs::write(&journal_path, serde_json::to_vec_pretty(&journal)?)?;

    let error = rollback(report.transaction_id).unwrap_err();

    assert_eq!(error.code, ErrorCode::RollbackFailed);
    assert!(
        error.message.contains("conflict") || error.message.contains("present"),
        "{error:?}"
    );
    assert_eq!(fs::read(&target)?, replacement);
    assert_eq!(fs::read(&quarantine)?, applied);
    Ok(())
}

#[test]
fn rollback_restores_an_unrecognized_directory_from_quarantine() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let report = apply_restore(harness.plan.clone(), harness.options())?;
    let journal_path = harness.journal_path(report.transaction_id);
    let mut journal = harness.read_journal(report.transaction_id)?;
    journal["status"] = Value::String("rolling_back".into());
    let (index, operation) = journal["operations"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .enumerate()
        .find(|(_, operation)| operation["backup_kind"] == "absent")
        .unwrap();
    let target = PathBuf::from(operation["target"].as_str().unwrap());
    let quarantine_name = rollback_quarantine_name(report.transaction_id, index);
    let quarantine = target.parent().unwrap().join(&quarantine_name);
    fs::remove_file(&target)?;
    fs::create_dir(&target)?;
    fs::write(target.join("unknown"), b"do not delete")?;
    fs::write(&journal_path, serde_json::to_vec_pretty(&journal)?)?;

    let error = rollback(report.transaction_id).unwrap_err();

    assert_eq!(error.code, ErrorCode::RollbackFailed);
    assert!(
        error.message.contains("conflict") || error.message.contains("regular file"),
        "{error:?}"
    );
    assert_eq!(fs::read(target.join("unknown"))?, b"do not delete");
    assert!(!quarantine.exists());
    Ok(())
}

#[test]
fn rollback_resumes_after_quarantine_before_phase_persisted() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let before = snapshot_mutable_targets(&harness.plan)?;
    let report = apply_restore(harness.plan.clone(), harness.options())?;
    let journal_path = harness.journal_path(report.transaction_id);
    let mut journal = harness.read_journal(report.transaction_id)?;
    journal["status"] = Value::String("rolling_back".into());
    let (index, operation) = journal["operations"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .enumerate()
        .find(|(_, operation)| {
            operation["backup_kind"] == "file"
                && operation["package_source"] != "codex/metadata/threads.json"
        })
        .unwrap();
    let target = PathBuf::from(operation["target"].as_str().unwrap());
    let quarantine_name = rollback_quarantine_name(report.transaction_id, index);
    fs::rename(&target, target.parent().unwrap().join(&quarantine_name))?;
    operation["rollback_quarantine"] = Value::String(quarantine_name);
    operation["rollback_progress"] = Value::String("pending".into());
    fs::write(&journal_path, serde_json::to_vec_pretty(&journal)?)?;

    assert!(rollback(report.transaction_id)?.success);
    assert_eq!(snapshot_mutable_targets(&harness.plan)?, before);
    Ok(())
}

#[test]
fn rollback_resumes_after_quarantine_was_recorded() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let before = snapshot_mutable_targets(&harness.plan)?;
    let report = apply_restore(harness.plan.clone(), harness.options())?;
    let journal_path = harness.journal_path(report.transaction_id);
    let mut journal = harness.read_journal(report.transaction_id)?;
    journal["status"] = Value::String("rolling_back".into());
    let (index, operation) = journal["operations"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .enumerate()
        .find(|(_, operation)| operation["backup_kind"] == "absent")
        .unwrap();
    let target = PathBuf::from(operation["target"].as_str().unwrap());
    let quarantine_name = rollback_quarantine_name(report.transaction_id, index);
    fs::rename(&target, target.parent().unwrap().join(&quarantine_name))?;
    operation["rollback_quarantine"] = Value::String(quarantine_name);
    operation["rollback_progress"] = Value::String("target_quarantined".into());
    fs::write(&journal_path, serde_json::to_vec_pretty(&journal)?)?;

    assert!(rollback(report.transaction_id)?.success);
    assert_eq!(snapshot_mutable_targets(&harness.plan)?, before);
    Ok(())
}

#[test]
fn rollback_resumes_after_quarantine_verification_was_recorded() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let before = snapshot_mutable_targets(&harness.plan)?;
    let report = apply_restore(harness.plan.clone(), harness.options())?;
    let journal_path = harness.journal_path(report.transaction_id);
    let mut journal = harness.read_journal(report.transaction_id)?;
    journal["status"] = Value::String("rolling_back".into());
    let (index, operation) = journal["operations"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .enumerate()
        .find(|(_, operation)| operation["backup_kind"] == "absent")
        .unwrap();
    let target = PathBuf::from(operation["target"].as_str().unwrap());
    let quarantine_name = rollback_quarantine_name(report.transaction_id, index);
    let quarantine = target.parent().unwrap().join(&quarantine_name);
    let applied = fs::read(&target)?;
    fs::rename(&target, &quarantine)?;
    operation["rollback_quarantine"] = Value::String(quarantine_name);
    operation["rollback_progress"] = Value::String("quarantine_verified".into());
    fs::write(&journal_path, serde_json::to_vec_pretty(&journal)?)?;

    assert!(rollback(report.transaction_id)?.success);
    assert_eq!(snapshot_mutable_targets(&harness.plan)?, before);
    assert_eq!(fs::read(&quarantine)?, applied);
    Ok(())
}

#[test]
fn rollback_resumes_after_verified_quarantine_was_consumed() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let before = snapshot_mutable_targets(&harness.plan)?;
    let report = apply_restore(harness.plan.clone(), harness.options())?;
    let journal_path = harness.journal_path(report.transaction_id);
    let mut journal = harness.read_journal(report.transaction_id)?;
    journal["status"] = Value::String("rolling_back".into());
    let (index, operation) = journal["operations"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .enumerate()
        .find(|(_, operation)| operation["backup_kind"] == "absent")
        .unwrap();
    let target = PathBuf::from(operation["target"].as_str().unwrap());
    let quarantine_name = rollback_quarantine_name(report.transaction_id, index);
    fs::remove_file(&target)?;
    operation["rollback_quarantine"] = Value::String(quarantine_name);
    operation["rollback_progress"] = Value::String("quarantine_verified".into());
    fs::write(&journal_path, serde_json::to_vec_pretty(&journal)?)?;

    assert!(rollback(report.transaction_id)?.success);
    assert_eq!(snapshot_mutable_targets(&harness.plan)?, before);
    Ok(())
}

#[test]
fn incomplete_rollback_refuses_to_overwrite_a_newer_edit() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let report = apply_restore(harness.plan.clone(), harness.options())?;
    let journal_path = harness.journal_path(report.transaction_id);
    let mut journal = harness.read_journal(report.transaction_id)?;
    journal["status"] = Value::String("applying".into());
    fs::write(&journal_path, serde_json::to_vec_pretty(&journal)?)?;
    let target = harness.plan.sessions[0].target.clone();
    let newer = b"newer edit after interrupted restore\n";
    fs::write(&target, newer)?;

    let error = rollback(report.transaction_id).unwrap_err();

    assert_eq!(error.code, ErrorCode::RollbackFailed);
    assert!(
        error.message.contains("changed") || error.message.contains("conflict"),
        "{error:?}"
    );
    assert_eq!(fs::read(&target)?, newer);
    assert_eq!(
        harness.single_journal_status()?,
        RecoveryStatus::RollbackFailed
    );
    Ok(())
}

#[test]
fn rollback_rejects_remove_before_progress_was_persisted() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let report = apply_restore(harness.plan.clone(), harness.options())?;
    let journal_path = harness.journal_path(report.transaction_id);
    let mut journal = harness.read_journal(report.transaction_id)?;
    journal["status"] = Value::String("rolling_back".into());
    let operation = journal["operations"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|operation| operation["backup_kind"] == "absent")
        .unwrap();
    let target = PathBuf::from(operation["target"].as_str().unwrap());
    fs::remove_file(&target)?;
    operation["rollback_progress"] = Value::String("pending".into());
    fs::write(&journal_path, serde_json::to_vec_pretty(&journal)?)?;

    let error = rollback(report.transaction_id).unwrap_err();

    assert_eq!(error.code, ErrorCode::RollbackFailed);
    assert!(
        error.message.contains("conflict") || error.message.contains("missing"),
        "{error:?}"
    );
    assert!(!target.exists());
    Ok(())
}

#[test]
fn rollback_retries_after_recorded_target_removal() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let before = snapshot_mutable_targets(&harness.plan)?;
    let report = apply_restore(harness.plan.clone(), harness.options())?;
    let journal_path = harness.journal_path(report.transaction_id);
    let mut journal = harness.read_journal(report.transaction_id)?;
    journal["status"] = Value::String("rolling_back".into());
    let operation = journal["operations"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|operation| operation["backup_kind"] == "absent")
        .unwrap();
    let target = PathBuf::from(operation["target"].as_str().unwrap());
    fs::remove_file(target)?;
    operation["rollback_progress"] = Value::String("target_removed".into());
    fs::write(&journal_path, serde_json::to_vec_pretty(&journal)?)?;

    assert!(rollback(report.transaction_id)?.success);
    assert_eq!(snapshot_mutable_targets(&harness.plan)?, before);
    Ok(())
}

#[test]
fn rollback_rejects_restore_before_progress_was_persisted() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let report = apply_restore(harness.plan.clone(), harness.options())?;
    let journal_path = harness.journal_path(report.transaction_id);
    let mut journal = harness.read_journal(report.transaction_id)?;
    journal["status"] = Value::String("rolling_back".into());
    let backup_root = PathBuf::from(journal["backup_root"].as_str().unwrap());
    let operation = journal["operations"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|operation| operation["backup_kind"] == "file")
        .unwrap();
    let target = PathBuf::from(operation["target"].as_str().unwrap());
    let backup = backup_root
        .join(report.transaction_id.to_string())
        .join(operation["backup_path"].as_str().unwrap());
    fs::copy(&backup, &target)?;
    operation["rollback_progress"] = Value::String("target_removed".into());
    fs::write(&journal_path, serde_json::to_vec_pretty(&journal)?)?;

    let error = rollback(report.transaction_id).unwrap_err();

    assert_eq!(error.code, ErrorCode::RollbackFailed);
    assert!(error.message.contains("conflict") || error.message.contains("present"));
    assert_eq!(fs::read(&target)?, fs::read(&backup)?);
    Ok(())
}

#[test]
fn rollback_retries_after_recorded_original_restoration() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let before = snapshot_mutable_targets(&harness.plan)?;
    let report = apply_restore(harness.plan.clone(), harness.options())?;
    let journal_path = harness.journal_path(report.transaction_id);
    let mut journal = harness.read_journal(report.transaction_id)?;
    journal["status"] = Value::String("rolling_back".into());
    let backup_root = PathBuf::from(journal["backup_root"].as_str().unwrap());
    let operation = journal["operations"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|operation| operation["backup_kind"] == "file")
        .unwrap();
    let target = PathBuf::from(operation["target"].as_str().unwrap());
    let backup = backup_root
        .join(report.transaction_id.to_string())
        .join(operation["backup_path"].as_str().unwrap());
    fs::copy(backup, target)?;
    operation["rollback_progress"] = Value::String("original_restored".into());
    fs::write(&journal_path, serde_json::to_vec_pretty(&journal)?)?;

    assert!(rollback(report.transaction_id)?.success);
    assert_eq!(snapshot_mutable_targets(&harness.plan)?, before);
    Ok(())
}

#[test]
fn recovery_removes_only_a_journal_owned_crash_lock() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let report = apply_restore(harness.plan.clone(), harness.options())?;
    let journal_path = harness.journal_path(report.transaction_id);
    let mut journal = harness.read_journal(report.transaction_id)?;
    journal["status"] = Value::String("applying".into());
    let target = &harness.plan.sessions[0].target;
    let owned_lock = journal["locks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|lock| lock["target"] == target.to_string_lossy().as_ref())
        .unwrap();
    let lock_path = PathBuf::from(owned_lock["path"].as_str().unwrap());
    let token = owned_lock["token"].as_str().unwrap().to_owned();
    assert_eq!(token, report.transaction_id.to_string());
    fs::write(&journal_path, serde_json::to_vec_pretty(&journal)?)?;
    fs::write(&lock_path, token)?;

    let pending = recover_incomplete_transactions()?;

    assert_eq!(pending.len(), 1);
    assert!(!lock_path.exists());
    Ok(())
}

#[test]
fn recovery_preserves_a_foreign_lock_at_an_owned_path() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let report = apply_restore(harness.plan.clone(), harness.options())?;
    let journal_path = harness.journal_path(report.transaction_id);
    let mut journal = harness.read_journal(report.transaction_id)?;
    journal["status"] = Value::String("applying".into());
    let lock_path = PathBuf::from(journal["locks"][0]["path"].as_str().unwrap());
    fs::write(&journal_path, serde_json::to_vec_pretty(&journal)?)?;
    fs::write(&lock_path, b"another-transaction")?;

    let pending = recover_incomplete_transactions()?;

    assert_eq!(pending.len(), 1);
    assert_eq!(fs::read_to_string(lock_path)?, "another-transaction");
    Ok(())
}

#[test]
fn apply_rejects_a_hardlink_added_after_planning() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let index = harness
        .plan
        .operations
        .iter()
        .find(|operation| operation.package_source == "codex/session_index.jsonl")
        .unwrap();
    let outside = harness._fixture.root.join("outside-index.jsonl");
    fs::hard_link(&index.target, &outside)?;
    let outside_before = fs::read(&outside)?;

    let error = apply_restore(harness.plan.clone(), harness.options()).unwrap_err();

    assert_eq!(error.code, ErrorCode::RestoreFailed);
    assert!(error.message.contains("hard link"));
    assert_eq!(fs::read(outside)?, outside_before);
    Ok(())
}

#[test]
fn registration_runs_after_commit_but_does_not_prove_conversation_visibility(
) -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let mut options = harness.options();
    options.register_projects = true;
    let transactions = harness.transactions_dir();
    let mut observed_committed = false;

    let report = apply_restore_with_registrar(harness.plan.clone(), options, |_, _| {
        let entry = fs::read_dir(&transactions)
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        let journal: Value = serde_json::from_slice(&fs::read(entry.path()).unwrap()).unwrap();
        observed_committed = journal["status"] == "committed";
        RegistrationStatus::Registered
    })?;

    assert!(observed_committed);
    assert_eq!(report.registrations.len(), 1);
    assert_eq!(
        report.registrations[0].status,
        RegistrationStatus::Registered
    );
    assert!(report.verification.app_registration_valid);
    assert!(!report.verification.app_visible_ready);
    Ok(())
}

#[test]
fn same_named_projects_restore_register_and_roll_back_separately() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new_with_second_name(
        DatabaseSchema::Compatible,
        Some("visual"),
        |_, _| Ok(()),
    )?;
    let preview = inspect_package(&harness.plan.package_path)?;
    let mut options = harness.options();
    options.register_projects = true;
    let mut registered = Vec::new();
    let report = apply_restore_with_registrar(harness.plan.clone(), options, |_, path| {
        assert!(path.join("README.md").is_file());
        registered.push(path.to_path_buf());
        RegistrationStatus::Registered
    })?;
    assert_eq!(registered.len(), 2);
    assert_ne!(registered[0], registered[1]);
    assert!(report.verification.path_mapping_valid);
    assert!(report.verification.files_valid);
    assert!(report.verification.sqlite_threads_valid);
    assert!(report.verification.session_index_valid);
    let conversation_project = preview.manifest.conversations[0].project_id.unwrap();
    let project_path = &report
        .registrations
        .iter()
        .find(|r| r.project_id == conversation_project)
        .unwrap()
        .project_path;
    let expected = rehome_desktop_lib::core::paths::codex_project_path(project_path)?;
    let session: Value = serde_json::from_str(
        fs::read_to_string(&harness.plan.sessions[0].target)?
            .lines()
            .next()
            .unwrap(),
    )?;
    assert_eq!(session["payload"]["cwd"], expected);
    let connection = Connection::open(harness.plan.target_codex_home.join("state_5.sqlite"))?;
    let cwd: String = connection.query_row(
        "SELECT cwd FROM threads WHERE id = ?1",
        [THREAD_ID],
        |row| row.get(0),
    )?;
    assert_eq!(cwd, expected);
    drop(connection);
    let payloads = registered
        .iter()
        .map(|p| fs::read(p.join("README.md")))
        .collect::<Result<Vec<_>, _>>()?;
    assert_ne!(payloads[0], payloads[1]);
    assert!(payloads.iter().any(|bytes| bytes == b"# Second project\n"));
    let repeated_target = TargetInventory {
        codex_home: harness.plan.target_codex_home.clone(),
        target_os: current_source_os(),
        target_arch: "x86_64".into(),
        counts: ContentCounts::default(),
        projects: vec![],
        conversations: vec![],
    };
    let repeated = build_restore_plan(&preview, &repeated_target, &harness.plan.projects_root)?;
    assert!(repeated
        .operations
        .iter()
        .all(|op| op.action == ChangeKind::Unchanged));
    assert_eq!(repeated.sessions[0].target, harness.plan.sessions[0].target);
    assert!(rollback(report.transaction_id)?.success);
    assert!(registered.iter().all(|p| !p.join("README.md").exists()));
    Ok(())
}

#[test]
fn old_package_paginated_thread_imports_and_repairs_history_mode() -> Result<(), Box<dyn Error>> {
    let harness = RestoreHarness::new_with_setup(DatabaseSchema::Compatible, |package, target| {
        set_package_session_history_mode(package, "paginated")?;
        Connection::open(target.join(".codex/state_5.sqlite"))?.execute_batch(
            "ALTER TABLE threads ADD COLUMN history_mode TEXT NOT NULL DEFAULT 'legacy'",
        )?;
        Ok(())
    })?;
    let report = apply_restore(harness.plan.clone(), harness.options())?;
    assert!(report.verification.sqlite_threads_valid);
    let database = harness.plan.target_codex_home.join("state_5.sqlite");
    let thread_id = harness.plan.sessions[0].target_task_id.to_string();
    let connection = Connection::open(&database)?;
    let mode: String = connection.query_row(
        "SELECT history_mode FROM threads WHERE id = ?1",
        [&thread_id],
        |row| row.get(0),
    )?;
    assert_eq!(mode, "paginated");
    connection.execute(
        "UPDATE threads SET history_mode = 'legacy' WHERE id = ?1",
        [&thread_id],
    )?;
    drop(connection);
    let preview = inspect_package(&harness.plan.package_path)?;
    let target = TargetInventory {
        codex_home: harness.plan.target_codex_home.clone(),
        target_os: current_source_os(),
        target_arch: "x86_64".into(),
        counts: ContentCounts::default(),
        projects: vec![],
        conversations: vec![],
    };
    let repair = build_restore_plan(&preview, &target, &harness.plan.projects_root)?;
    assert!(repair
        .operations
        .iter()
        .any(|operation| operation.package_source == "codex/metadata/threads.json"));
    apply_restore(repair, harness.options())?;
    let repaired: String = Connection::open(database)?.query_row(
        "SELECT history_mode FROM threads WHERE id = ?1",
        [&thread_id],
        |row| row.get(0),
    )?;
    assert_eq!(repaired, "paginated");
    Ok(())
}

#[test]
fn registration_attempts_every_project_and_reports_partial_failure() -> Result<(), Box<dyn Error>> {
    let harness =
        RestoreHarness::new_with_projects(DatabaseSchema::Compatible, true, |_, _| Ok(()))?;
    let mut options = harness.options();
    options.register_projects = true;
    let mut attempts = 0;

    let report = apply_restore_with_registrar(harness.plan.clone(), options, |_, _| {
        attempts += 1;
        if attempts == 1 {
            RegistrationStatus::InvocationFailed {
                message: "first project failed".into(),
            }
        } else {
            RegistrationStatus::Registered
        }
    })?;

    assert_eq!(attempts, 2);
    assert_eq!(report.registrations.len(), 2);
    assert!(report
        .registrations
        .iter()
        .any(|result| result.status == RegistrationStatus::Registered));
    assert!(report
        .registrations
        .iter()
        .any(|result| matches!(result.status, RegistrationStatus::InvocationFailed { .. })));
    assert!(!report.verification.app_registration_valid);
    assert!(!report.verification.app_visible_ready);
    assert_eq!(harness.single_journal_status()?, RecoveryStatus::Committed);
    Ok(())
}

#[test]
fn sqlite_wal_backup_is_a_coherent_self_contained_database() -> Result<(), Box<dyn Error>> {
    let mut harness = RestoreHarness::new(DatabaseSchema::Compatible)?;
    let database = harness.plan.target_codex_home.join("state_5.sqlite");
    let keeper = Connection::open(&database)?;
    keeper.pragma_update(None, "journal_mode", "WAL")?;
    keeper.pragma_update(None, "wal_autocheckpoint", 0)?;
    keeper.execute_batch(
        "CREATE TABLE rollback_marker(value TEXT NOT NULL);\
         INSERT INTO rollback_marker VALUES ('from-wal');",
    )?;
    assert!(sqlite_sidecar(&database, "-wal").exists());
    let preview = inspect_package(&harness.plan.package_path)?;
    let target = TargetInventory {
        codex_home: harness.plan.target_codex_home.clone(),
        target_os: current_source_os(),
        target_arch: "x86_64".into(),
        counts: ContentCounts::default(),
        projects: vec![],
        conversations: vec![],
    };
    harness.plan = build_restore_plan(&preview, &target, &harness.plan.projects_root)?;

    let report = apply_restore(harness.plan.clone(), harness.options())?;
    let journal = harness.read_journal(report.transaction_id)?;
    let operation = journal["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|operation| operation["package_source"] == "codex/metadata/threads.json")
        .unwrap();
    let backup = PathBuf::from(journal["backup_root"].as_str().unwrap())
        .join(report.transaction_id.to_string())
        .join(operation["backup_path"].as_str().unwrap());
    let snapshot = Connection::open(backup)?;
    let marker: String =
        snapshot.query_row("SELECT value FROM rollback_marker", [], |row| row.get(0))?;
    assert_eq!(marker, "from-wal");
    Ok(())
}

#[derive(Clone, Copy)]
enum DatabaseSchema {
    Compatible,
    RequiredColumnWithoutDefault,
}

struct RestoreHarness {
    _env_lock: MutexGuard<'static, ()>,
    _previous_local_app_data: Option<OsString>,
    _app_data: TempDir,
    _fixture: SyntheticCodexFixture,
    plan: RestorePlan,
    backup_root: PathBuf,
}

impl RestoreHarness {
    fn new(schema: DatabaseSchema) -> Result<Self, Box<dyn Error>> {
        Self::new_with_setup(schema, |_, _| Ok(()))
    }

    fn new_with_setup(
        schema: DatabaseSchema,
        setup: impl FnOnce(&Path, &Path) -> Result<(), Box<dyn Error>>,
    ) -> Result<Self, Box<dyn Error>> {
        Self::new_with_projects(schema, false, setup)
    }

    fn new_with_projects(
        schema: DatabaseSchema,
        include_second_project: bool,
        setup: impl FnOnce(&Path, &Path) -> Result<(), Box<dyn Error>>,
    ) -> Result<Self, Box<dyn Error>> {
        Self::new_with_second_name(schema, include_second_project.then_some("second"), setup)
    }

    fn new_with_second_name(
        schema: DatabaseSchema,
        second_name: Option<&str>,
        setup: impl FnOnce(&Path, &Path) -> Result<(), Box<dyn Error>>,
    ) -> Result<Self, Box<dyn Error>> {
        let env_lock = APP_DATA_ENV_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let app_data = tempfile::tempdir()?;
        let previous_local_app_data = env::var_os("LOCALAPPDATA");
        env::set_var("LOCALAPPDATA", app_data.path());

        let fixture = synthetic_codex_fixture()?;
        align_fixture_project_metadata(&fixture)?;
        let package_path = fixture.root.join("handoff.rehome");
        let mut project_paths = vec![fixture.project_path.clone()];
        if let Some(name) = second_name {
            let second = fixture.root.join("other-projects").join(name);
            fs::create_dir_all(&second)?;
            fs::write(second.join("README.md"), b"# Second project\n")?;
            project_paths.push(second);
        }
        create_package(CreatePackageRequest {
            codex_home: fixture.codex_home.clone(),
            project_paths,
            conversation_ids: vec![Uuid::parse_str(THREAD_ID)?],
            output_path: package_path.clone(),
            source_device_id: Uuid::nil(),
            skill_paths: vec![],
            plugin_paths: vec![],
            generated_image_paths: vec![],
        })?;
        let target_root = fixture.root.join("target");
        let codex_home = target_root.join(".codex");
        let projects_root = target_root.join("projects");
        fs::create_dir_all(&codex_home)?;
        fs::write(
            codex_home.join("session_index.jsonl"),
            b"{\"id\":\"99999999-9999-4999-8999-999999999999\",\"title\":\"Target\"}\n",
        )?;
        create_target_database(&codex_home.join("state_5.sqlite"), schema)?;
        setup(&package_path, &target_root)?;
        let preview = inspect_package(&package_path)?;
        let target = TargetInventory {
            codex_home,
            target_os: current_source_os(),
            target_arch: "x86_64".into(),
            counts: ContentCounts::default(),
            projects: vec![],
            conversations: vec![],
        };
        let plan = build_restore_plan(&preview, &target, &projects_root)?;
        let backup_root = app_data.path().join("com.rehome.desktop").join("backups");

        Ok(Self {
            _env_lock: env_lock,
            _previous_local_app_data: previous_local_app_data,
            _app_data: app_data,
            _fixture: fixture,
            plan,
            backup_root,
        })
    }

    fn options(&self) -> RestoreOptions {
        RestoreOptions {
            codex_closed_confirmed: true,
            backup_root: self.backup_root.clone(),
            register_projects: false,
        }
    }

    fn transactions_dir(&self) -> PathBuf {
        self._app_data
            .path()
            .join("com.rehome.desktop")
            .join("transactions")
    }

    fn journal_path(&self, transaction_id: Uuid) -> PathBuf {
        self.transactions_dir()
            .join(format!("{transaction_id}.json"))
    }

    fn read_journal(&self, transaction_id: Uuid) -> Result<Value, Box<dyn Error>> {
        Ok(serde_json::from_slice(&fs::read(
            self.journal_path(transaction_id),
        )?)?)
    }

    fn single_journal_status(&self) -> Result<RecoveryStatus, Box<dyn Error>> {
        let entries = fs::read_dir(self.transactions_dir())?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .filter(|entry| {
                entry
                    .path()
                    .extension()
                    .is_some_and(|value| value == "json")
            })
            .collect::<Vec<_>>();
        assert_eq!(entries.len(), 1);
        let journal: Value = serde_json::from_slice(&fs::read(entries[0].path())?)?;
        Ok(serde_json::from_value(journal["status"].clone())?)
    }
}

fn add_forbidden_payload(
    package_path: &Path,
    name: &str,
    bytes: &[u8],
) -> Result<(), Box<dyn Error>> {
    let source = fs::File::open(package_path)?;
    let mut archive = ZipArchive::new(source)?;
    let mut entries = Vec::new();
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        if entry.is_dir() || entry.name() == "checksums.sha256" {
            continue;
        }
        let mut contents = Vec::new();
        std::io::copy(&mut entry, &mut contents)?;
        entries.push((entry.name().to_owned(), contents));
    }
    entries.push((name.to_owned(), bytes.to_vec()));
    let temporary = package_path.with_extension("rehome.tmp");
    let mut writer = ZipWriter::new(fs::File::create(&temporary)?);
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Stored)
        .last_modified_time(DateTime::default())
        .unix_permissions(0o644);
    for (entry_name, contents) in &entries {
        writer.start_file(entry_name, options)?;
        writer.write_all(contents)?;
    }
    let checksums = entries
        .iter()
        .filter(|(entry_name, _)| entry_name != "manifest.json")
        .map(|(entry_name, contents)| format!("{:x}  {entry_name}\n", Sha256::digest(contents)))
        .collect::<String>();
    writer.start_file("checksums.sha256", options)?;
    writer.write_all(checksums.as_bytes())?;
    writer.finish()?;
    fs::rename(temporary, package_path)?;
    Ok(())
}

fn replace_selected_session_payload(
    package_path: &Path,
    replacement: &[u8],
) -> Result<(), Box<dyn Error>> {
    let source = fs::File::open(package_path)?;
    let mut archive = ZipArchive::new(source)?;
    let mut entries = Vec::new();
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        if entry.is_dir() || entry.name() == "checksums.sha256" {
            continue;
        }
        let mut contents = Vec::new();
        std::io::copy(&mut entry, &mut contents)?;
        entries.push((entry.name().to_owned(), contents));
    }
    let manifest_index = entries
        .iter()
        .position(|(name, _)| name == "manifest.json")
        .ok_or("package manifest is missing")?;
    let mut manifest: Value = serde_json::from_slice(&entries[manifest_index].1)?;
    let session_source = manifest["conversations"][0]["archive_path"]
        .as_str()
        .ok_or("package conversation source is missing")?
        .to_owned();
    let session_index = entries
        .iter()
        .position(|(name, _)| name == &session_source)
        .ok_or("package conversation payload is missing")?;
    entries[session_index].1 = replacement.to_vec();
    manifest["conversations"][0]["content_hash"] =
        Value::String(format!("{:x}", Sha256::digest(replacement)));
    entries[manifest_index].1 = serde_json::to_vec(&manifest)?;

    let temporary = package_path.with_extension("rehome.tmp");
    let mut writer = ZipWriter::new(fs::File::create(&temporary)?);
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Stored)
        .last_modified_time(DateTime::default())
        .unix_permissions(0o644);
    for (entry_name, contents) in &entries {
        writer.start_file(entry_name, options)?;
        writer.write_all(contents)?;
    }
    let checksums = entries
        .iter()
        .filter(|(entry_name, _)| entry_name != "manifest.json")
        .map(|(entry_name, contents)| format!("{:x}  {entry_name}\n", Sha256::digest(contents)))
        .collect::<String>();
    writer.start_file("checksums.sha256", options)?;
    writer.write_all(checksums.as_bytes())?;
    writer.finish()?;
    fs::rename(temporary, package_path)?;
    Ok(())
}

fn set_package_session_history_mode(
    package_path: &Path,
    history_mode: &str,
) -> Result<(), Box<dyn Error>> {
    let source = fs::File::open(package_path)?;
    let mut archive = ZipArchive::new(source)?;
    let mut manifest_bytes = Vec::new();
    std::io::copy(&mut archive.by_name("manifest.json")?, &mut manifest_bytes)?;
    let manifest: Value = serde_json::from_slice(&manifest_bytes)?;
    let source = manifest["conversations"][0]["archive_path"]
        .as_str()
        .ok_or("missing conversation payload")?;
    let mut session_bytes = Vec::new();
    std::io::copy(&mut archive.by_name(source)?, &mut session_bytes)?;
    drop(archive);
    let mut session: Value = serde_json::from_slice(&session_bytes)?;
    session["payload"]["history_mode"] = Value::String(history_mode.to_owned());
    let mut replacement = serde_json::to_vec(&session)?;
    replacement.push(b'\n');
    replace_selected_session_payload(package_path, &replacement)
}

impl Drop for RestoreHarness {
    fn drop(&mut self) {
        if let Some(value) = self._previous_local_app_data.take() {
            env::set_var("LOCALAPPDATA", value);
        } else {
            env::remove_var("LOCALAPPDATA");
        }
    }
}

fn create_target_database(path: &Path, schema: DatabaseSchema) -> Result<(), Box<dyn Error>> {
    let connection = Connection::open(path)?;
    let extra = match schema {
        DatabaseSchema::Compatible => "target_only TEXT NOT NULL DEFAULT 'untouched'",
        DatabaseSchema::RequiredColumnWithoutDefault => "target_only TEXT NOT NULL",
    };
    connection.execute_batch(&format!(
        "CREATE TABLE threads (
            id TEXT PRIMARY KEY,
            cwd TEXT,
            rollout_path TEXT,
            title TEXT,
            updated_at TEXT,
            archived INTEGER,
            has_user_event INTEGER,
            preview TEXT,
            {extra}
        );"
    ))?;
    Ok(())
}

fn align_fixture_project_metadata(fixture: &SyntheticCodexFixture) -> Result<(), Box<dyn Error>> {
    let source_project = fs::canonicalize(&fixture.project_path)?
        .to_string_lossy()
        .into_owned();
    let project_id = Uuid::new_v5(&Uuid::NAMESPACE_URL, source_project.as_bytes());
    for path in [&fixture.session_path, &fixture.session_index_path] {
        let mut output = Vec::new();
        for line in fs::read_to_string(path)?
            .lines()
            .filter(|line| !line.is_empty())
        {
            let mut value = serde_json::from_str::<Value>(line)?;
            if value["type"] == "session_meta" {
                value["payload"]["project_id"] = Value::String(project_id.to_string());
                value["payload"]["cwd"] = Value::String(source_project.clone());
            } else {
                value["project_id"] = Value::String(project_id.to_string());
                value["cwd"] = Value::String(source_project.clone());
            }
            serde_json::to_writer(&mut output, &value)?;
            output.push(b'\n');
        }
        fs::write(path, output)?;
    }
    Connection::open(&fixture.state_db_path)?
        .execute("UPDATE threads SET cwd = ?1", [&source_project])?;
    Ok(())
}

fn plan_existing_plugin_version(
    harness: &RestoreHarness,
) -> Result<(RestorePlan, PathBuf, PathBuf), Box<dyn Error>> {
    let source_root = harness
        ._fixture
        .plugin_manifest_path
        .parent()
        .ok_or("plugin marker has no parent")?;
    fs::write(source_root.join("runtime.js"), b"windows runtime\n")?;
    let package_path = harness._fixture.root.join("plugin-handoff.rehome");
    create_package(CreatePackageRequest {
        codex_home: harness._fixture.codex_home.clone(),
        project_paths: vec![harness._fixture.project_path.clone()],
        conversation_ids: vec![Uuid::parse_str(THREAD_ID)?],
        output_path: package_path.clone(),
        source_device_id: Uuid::nil(),
        skill_paths: vec![],
        plugin_paths: vec![harness._fixture.plugin_manifest_path.clone()],
        generated_image_paths: vec![],
    })?;

    let target_root = harness
        .plan
        .target_codex_home
        .join("plugins/cache/synthetic-plugin");
    fs::create_dir_all(&target_root)?;
    let marker = target_root.join("manifest.json");
    let runtime = target_root.join("runtime.js");
    fs::write(&marker, b"mac marker\n")?;
    fs::write(&runtime, b"mac runtime\n")?;

    let preview = inspect_package(&package_path)?;
    let target = TargetInventory {
        codex_home: harness.plan.target_codex_home.clone(),
        target_os: current_source_os(),
        target_arch: "x86_64".into(),
        counts: ContentCounts::default(),
        projects: vec![],
        conversations: vec![],
    };
    let plan = build_restore_plan(&preview, &target, &harness.plan.projects_root)?;
    Ok((plan, marker, runtime))
}

fn snapshot_mutable_targets(
    plan: &RestorePlan,
) -> Result<BTreeMap<PathBuf, Option<String>>, Box<dyn Error>> {
    let mut paths = plan
        .operations
        .iter()
        .filter(|operation| operation.rollback_required)
        .map(|operation| operation.target.clone())
        .collect::<Vec<_>>();
    if let Some(database) = plan
        .operations
        .iter()
        .find(|operation| operation.package_source == "codex/metadata/threads.json")
        .map(|operation| &operation.target)
    {
        for suffix in ["-wal", "-shm", "-journal"] {
            let mut sidecar = database.as_os_str().to_owned();
            sidecar.push(suffix);
            paths.push(PathBuf::from(sidecar));
        }
    }
    paths.sort();
    paths.dedup();
    paths
        .into_iter()
        .map(|path| {
            let hash = match fs::read(&path) {
                Ok(bytes) => Some(format!("{:x}", Sha256::digest(bytes))),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => return Err(error.into()),
            };
            Ok((path, hash))
        })
        .collect()
}

fn sqlite_sidecar(database: &Path, suffix: &str) -> PathBuf {
    let mut path = database.as_os_str().to_owned();
    path.push(suffix);
    PathBuf::from(path)
}

fn rollback_quarantine_name(transaction_id: Uuid, operation_index: usize) -> String {
    format!(".codex-rehome-{transaction_id}-{operation_index:08}.rollback")
}

fn current_source_os() -> SourceOs {
    if cfg!(target_os = "macos") {
        SourceOs::Macos
    } else {
        SourceOs::Windows
    }
}

#[cfg(unix)]
fn create_file_symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn create_file_symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::windows::fs::symlink_file(target, link)
}

#[cfg(not(windows))]
fn windows_symlink_privilege_is_unavailable(_error: &std::io::Error) -> bool {
    false
}

#[cfg(windows)]
fn windows_symlink_privilege_is_unavailable(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(5 | 1314))
}

fn ready_restore_plan(harness: &RestoreHarness) -> Result<RestorePlan, Box<dyn Error>> {
    apply_restore(harness.plan.clone(), harness.options())?;
    let preview = inspect_package(&harness.plan.package_path)?;
    let planned = &harness.plan.sessions[0];
    let relative = planned
        .target
        .strip_prefix(&harness.plan.target_codex_home)?
        .to_string_lossy()
        .replace('\\', "/");
    let source = &preview.manifest.conversations[0];
    let target = TargetInventory {
        codex_home: harness.plan.target_codex_home.clone(),
        target_os: current_source_os(),
        target_arch: "x86_64".into(),
        counts: ContentCounts::default(),
        projects: vec![],
        conversations: vec![ConversationEntry {
            task_id: planned.target_task_id,
            project_id: source.project_id,
            title: planned.title.clone(),
            updated_at: source.updated_at.clone(),
            content_hash: planned.expected_final_content_hash.clone(),
            archive_path: format!("codex/{relative}"),
            classification: None,
        }],
    };
    let plan = build_restore_plan(&preview, &target, &harness.plan.projects_root)?;
    assert!(plan.sessions.iter().all(|session| matches!(
        session.action,
        rehome_desktop_lib::core::models::SessionAction::Skip
    )));
    assert!(!plan.operations.iter().any(|operation| matches!(
        operation.package_source.as_str(),
        "codex/session_index.jsonl" | "codex/metadata/threads.json"
    )));
    Ok(plan)
}
