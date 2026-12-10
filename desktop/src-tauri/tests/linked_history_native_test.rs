use rehome_desktop_lib::core::{
    discovery::discover_codex,
    models::{CreatePackageRequest, RestoreOptions, TargetInventory},
    package::{create_package, inspect_package},
    planner::build_restore_plan,
    restore::{apply_restore, rollback},
};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{env, error::Error, fs, path::PathBuf};

#[test]
#[ignore = "requires an isolated synthetic linked-history fixture and native Codex CLI"]
fn native_linked_history_restore() -> Result<(), Box<dyn Error>> {
    let root = PathBuf::from(env::var("REHOME_LINKED_HISTORY_FIXTURE")?).canonicalize()?;
    assert!(root.starts_with(env::temp_dir().canonicalize()?));
    let mode = env::var("REHOME_LINKED_HISTORY_MODE")?;
    let local_data = root.join("app-data");
    fs::create_dir_all(&local_data)?;
    env::set_var("LOCALAPPDATA", &local_data);
    env::set_var("XDG_DATA_HOME", &local_data);
    let source: Value = serde_json::from_slice(&fs::read(root.join("source.json"))?)?;
    let id = source["id"]
        .as_str()
        .ok_or("fixture missing conversation ID")?
        .parse()?;
    let package = root.join("linked.rehome");
    create_package(CreatePackageRequest {
        codex_home: root.join("source"),
        project_paths: vec![root.join("project")],
        conversation_ids: vec![id],
        output_path: package.clone(),
        source_device_id: uuid::Uuid::nil(),
        skill_paths: vec![],
        plugin_paths: vec![],
        generated_image_paths: vec![],
    })?;
    let preview = inspect_package(&package)?;
    assert_eq!(preview.manifest.conversations.len(), 1);
    assert_eq!(preview.manifest.history_segments.len(), 1);
    let home = root.join("restored");
    let history = home.join("thread_history_1.sqlite");
    let unrelated = if matches!(mode.as_str(), "existing" | "existing-rollback") {
        Some(other_history(&history, id)?)
    } else {
        None
    };
    if mode == "incompatible" {
        Connection::open(&history)?.execute("CREATE TABLE incompatible (id INTEGER)", [])?;
    }
    let inventory = discover_codex(Some(home.clone()))?;
    let target = TargetInventory {
        codex_home: home,
        target_os: inventory.source_os,
        target_arch: inventory.source_arch,
        counts: inventory.counts,
        projects: inventory.projects,
        conversations: inventory.conversations,
    };
    let plan = build_restore_plan(&preview, &target, &root.join("restored-projects"))?;
    assert_eq!(plan.sessions[0].target_task_id, id);
    let base = plan.history_segments[0].target.clone();
    let head = plan.sessions[0].target.clone();
    let report = apply_restore(
        plan,
        RestoreOptions {
            codex_closed_confirmed: true,
            backup_root: local_data.join("com.rehome.desktop").join("backups"),
            register_projects: false,
        },
    );
    if mode == "incompatible" {
        let error = report.expect_err("incompatible index must abort restore");
        assert!(
            error.message.contains("different schema"),
            "{}",
            error.message
        );
        assert!(!base.exists() && !head.exists());
        let state = Connection::open(target.codex_home.join("state_5.sqlite"))?;
        assert!(!state.query_row(
            "SELECT EXISTS (SELECT 1 FROM threads WHERE id = ?1)",
            [id.to_string()],
            |row| row.get::<_, bool>(0)
        )?);
        assert_eq!(
            Connection::open(history)?.query_row(
                "SELECT count(*) FROM incompatible",
                [],
                |row| row.get::<_, i64>(0)
            )?,
            0
        );
        return Ok(());
    }
    let report = report?;
    assert!(
        report.verification.sessions_valid
            && report.verification.sqlite_threads_valid
            && report.verification.session_index_valid
            && report.verification.path_mapping_valid
    );
    assert!(base.is_file() && head.is_file() && history.is_file());
    if matches!(mode.as_str(), "rollback" | "existing-rollback") {
        rollback(report.transaction_id)?;
        assert!(!base.exists() && !head.exists());
        if let Some(expected) = unrelated {
            assert_eq!(other_history(&history, id)?, expected);
        } else {
            assert!(!history.exists());
        }
        return Ok(());
    }
    if let Some(expected) = &unrelated {
        assert_eq!(&other_history(&history, id)?, expected);
    }
    fs::write(
        root.join("restored.json"),
        serde_json::to_vec(&json!({"id":id}))?,
    )?;
    println!("committed {} with original ID {id}", report.transaction_id);
    Ok(())
}

type HistoryRows = Vec<Vec<rusqlite::types::Value>>;

fn other_history(path: &std::path::Path, id: uuid::Uuid) -> rusqlite::Result<HistoryRows> {
    let connection = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut other = Vec::new();
    for table in [
        "thread_turns",
        "thread_items",
        "thread_history_projection_state",
        "thread_realtime_items",
    ] {
        let mut stmt = connection.prepare(&format!(
            "SELECT * FROM {table} WHERE thread_id != ?1 ORDER BY 1, 2, 3"
        ))?;
        let width = stmt.column_count();
        let rows = stmt.query_map([id.to_string()], |row| {
            (0..width).map(|column| row.get(column)).collect()
        })?;
        other.extend(rows.collect::<rusqlite::Result<HistoryRows>>()?);
    }
    Ok(other)
}
