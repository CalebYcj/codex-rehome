use super::{
    error::{ErrorCode, RehomeError},
    models::{PlannedSession, RestorePlan, SessionAction, SourceOs},
};
use rusqlite::{backup::Backup, Connection, OpenFlags, TransactionBehavior};
use serde_json::{json, Value};
use std::{
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

pub(crate) const DATABASE: &str = "thread_history_1.sqlite";
pub(crate) const OPERATION: &str = "codex/metadata/linked-history-projection";
const TABLES: &[&str] = &[
    "thread_turns",
    "thread_items",
    "thread_history_projection_state",
    "thread_realtime_items",
];

pub(crate) fn stage(plan: &RestorePlan) -> Result<tempfile::TempDir, RehomeError> {
    let codex_home = &plan.target_codex_home;
    let segments = plan
        .history_segments
        .iter()
        .filter(|segment| segment.action != SessionAction::Skip)
        .collect::<Vec<_>>();
    let target_os = if cfg!(target_os = "macos") {
        SourceOs::Macos
    } else {
        SourceOs::Windows
    };
    let cli = detect_cli(target_os)
        .ok_or_else(|| failure("Codex executable is required to restore linked history"))?;
    let home = tempfile::tempdir().map_err(failure)?;
    for segment in &segments {
        let relative = segment.target.strip_prefix(codex_home).map_err(failure)?;
        let staged = home.path().join(relative);
        fs::create_dir_all(
            staged
                .parent()
                .ok_or_else(|| failure("history segment has no parent"))?,
        )
        .map_err(failure)?;
        super::bridge::validate_restore_target(codex_home, &segment.target)?;
        fs::copy(&segment.target, &staged).map_err(failure)?;
        if super::restore::hash_optional_file(&staged)?.as_deref()
            != Some(segment.expected_final_content_hash.as_str())
        {
            return Err(failure("preceding history changed before indexing"));
        }
    }

    let mut server = AppServer::start(&cli, home.path())?;
    server.request(
        1,
        "initialize",
        json!({
            "clientInfo": {"name":"rehome_history_restore", "version":env!("CARGO_PKG_VERSION")},
            "capabilities":{"experimentalApi":true}
        }),
    )?;
    server.send(json!({"method":"initialized"}))?;
    for (index, segment) in segments.iter().enumerate() {
        let id = segment.target_task_id;
        let sequence = index * 2 + 2;
        let response = server.request(
            sequence,
            "thread/resume",
            json!({
                "threadId":id, "cwd":home.path(), "excludeTurns":true,
                "approvalPolicy":"never", "sandbox":"read-only"
            }),
        )?;
        if response.pointer("/thread/id").and_then(Value::as_str) != Some(id.to_string().as_str()) {
            return Err(failure(
                "Codex resumed a different conversation in the isolated history index",
            ));
        }
        server.request(
            sequence + 1,
            "thread/turns/list",
            json!({"threadId":id,"limit":1,"itemsView":"summary"}),
        )?;
    }
    drop(server);
    let connection = open_staged(home.path())?;
    let expected = segments
        .iter()
        .map(|segment| segment.target_task_id.to_string())
        .collect::<std::collections::HashSet<_>>();
    for segment in segments {
        let head = plan
            .sessions
            .iter()
            .find(|session| session.target_task_id == segment.target_task_id)
            .ok_or_else(|| failure("missing active rollout for preceding history"))?;
        super::bridge::validate_restore_target(codex_home, &head.target)?;
        let metadata = super::rollout::metadata(&head.target)
            .map_err(failure)?
            .ok_or_else(|| failure("the active rollout has no session metadata"))?;
        let cutoff = &metadata.fields["history_base"];
        let offset = cutoff["end_byte_offset"]
            .as_u64()
            .ok_or_else(|| failure("missing inherited history byte cutoff"))?;
        let ordinal = cutoff["end_ordinal_exclusive"]
            .as_u64()
            .ok_or_else(|| failure("missing inherited history ordinal cutoff"))?;
        let present: bool = connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM thread_history_projection_state WHERE thread_id = ?1 AND next_rollout_byte_offset >= ?2 AND next_rollout_ordinal >= ?3)",
            (segment.target_task_id.to_string(), offset, ordinal),
            |row| row.get(0),
        ).map_err(failure)?;
        if !present {
            return Err(failure(
                "Codex did not index the full inherited history range",
            ));
        }
    }
    for table in TABLES {
        let sql = format!("SELECT DISTINCT thread_id FROM {table}");
        let mut stmt = connection.prepare(&sql).map_err(failure)?;
        let ids = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(failure)?;
        for id in ids {
            if !expected.contains(&id.map_err(failure)?) {
                return Err(failure(
                    "isolated index contained an unrelated conversation",
                ));
            }
        }
    }
    Ok(home)
}

fn detect_cli(os: SourceOs) -> Option<PathBuf> {
    let executable = if os == SourceOs::Windows {
        "codex.exe"
    } else {
        "codex"
    };
    let path = env::var_os("PATH").unwrap_or_default();
    let mut candidates = super::bridge::detect_registration_cli(os)
        .into_iter()
        .chain(env::split_paths(&path).map(|dir| dir.join(executable)))
        .filter(|path| {
            path.is_absolute()
                && path.is_file()
                && (os == SourceOs::Macos
                    || path
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe")))
        });
    if let Some(candidate) = candidates.next() {
        return Some(candidate);
    }
    if os == SourceOs::Windows {
        let installed = PathBuf::from(env::var_os("LOCALAPPDATA")?).join("OpenAI/Codex/bin");
        return fs::read_dir(installed)
            .ok()?
            .flatten()
            .filter_map(|entry| {
                let path = entry.path().join(executable);
                let modified = fs::metadata(&path).ok()?.modified().ok()?;
                path.is_file().then_some((modified, path))
            })
            .max()
            .map(|(_, path)| path);
    }
    None
}

pub(crate) fn snapshot(home: &Path, destination: &Path) -> Result<(), RehomeError> {
    let source = open_staged(home)?;
    let mut target = Connection::open(destination).map_err(failure)?;
    let backup = Backup::new(&source, &mut target).map_err(failure)?;
    backup
        .run_to_completion(128, Duration::from_millis(1), None)
        .map_err(failure)?;
    Ok(())
}

fn open_staged(home: &Path) -> Result<Connection, RehomeError> {
    Connection::open_with_flags(home.join(DATABASE), OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(failure)
}

pub(crate) fn merge(
    target: &mut Connection,
    prepared: &Path,
    segments: &[PlannedSession],
) -> Result<(), RehomeError> {
    let source =
        Connection::open_with_flags(prepared, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(failure)?;
    target
        .execute_batch("PRAGMA trusted_schema=OFF")
        .map_err(failure)?;
    // The artifact is in a ReHome-owned temporary directory. Attach it read-only,
    // never execute SQL taken from either database.
    let uri = sqlite_read_only_uri(prepared)?;
    target
        .execute("ATTACH DATABASE ?1 AS staged_history", [uri])
        .map_err(failure)?;
    let tx = target
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(failure)?;
    if schema(&tx)? != schema(&source)? || migrations(&tx)? != migrations(&source)? {
        return Err(failure(
            "Codex history database has a different schema from the installed executable",
        ));
    }
    for segment in segments
        .iter()
        .filter(|segment| segment.action != SessionAction::Skip)
    {
        let id = segment.target_task_id.to_string();
        for table in TABLES {
            let sql = format!("INSERT INTO main.{table} SELECT * FROM staged_history.{table} WHERE thread_id = ?1");
            tx.execute(&sql, [&id]).map_err(failure)?;
        }
    }
    tx.commit().map_err(failure)
}

fn schema(connection: &Connection) -> Result<Vec<(String, String)>, RehomeError> {
    let mut statement = connection.prepare(
        "SELECT name, sql FROM main.sqlite_schema WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%' ORDER BY name",
    ).map_err(failure)?;
    let rows = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(failure)?;
    rows.collect::<rusqlite::Result<_>>().map_err(failure)
}

fn migrations(connection: &Connection) -> Result<Vec<(i64, Vec<u8>)>, RehomeError> {
    let mut statement = connection
        .prepare(
            "SELECT version, checksum FROM main._sqlx_migrations WHERE success ORDER BY version",
        )
        .map_err(failure)?;
    let rows = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(failure)?;
    rows.collect::<rusqlite::Result<_>>().map_err(failure)
}

fn sqlite_read_only_uri(path: &Path) -> Result<String, RehomeError> {
    let path = path
        .to_str()
        .ok_or_else(|| failure("temporary history path is not UTF-8"))?;
    let path = path
        .strip_prefix(r"\\?\")
        .unwrap_or(path)
        .replace('\\', "/");
    let mut uri = String::from("file:");
    if !path.starts_with('/') {
        uri.push('/');
    }
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~:".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri.push_str("?mode=ro");
    Ok(uri)
}

struct AppServer {
    child: Child,
    replies: mpsc::Receiver<Value>,
}

impl AppServer {
    fn start(executable: &Path, home: &Path) -> Result<Self, RehomeError> {
        let mut command = Command::new(executable);
        command
            .args(["app-server", "--stdio"])
            .current_dir(home)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for key in ["SystemRoot", "WINDIR", "COMSPEC", "PATH"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        for key in [
            "CODEX_HOME",
            "HOME",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
        ] {
            command.env(key, home);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000); // CREATE_NO_WINDOW
        }
        let mut child = command.spawn().map_err(failure)?;
        let stdout = child.stdout.take().expect("piped stdout");
        let (send, replies) = mpsc::sync_channel(16);
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut buffer = Vec::new();
            loop {
                buffer.clear();
                let Ok(count) = reader
                    .by_ref()
                    .take(1024 * 1024 + 1)
                    .read_until(b'\n', &mut buffer)
                else {
                    break;
                };
                if count == 0 || count > 1024 * 1024 {
                    break;
                }
                if let Ok(value) = serde_json::from_slice::<Value>(&buffer) {
                    if value.get("id").is_some() && send.send(value).is_err() {
                        break;
                    }
                }
            }
        });
        Ok(Self { child, replies })
    }

    fn send(&mut self, value: Value) -> Result<(), RehomeError> {
        let input = self.child.stdin.as_mut().expect("piped stdin");
        serde_json::to_writer(&mut *input, &value).map_err(failure)?;
        input.write_all(b"\n").map_err(failure)
    }

    fn request(&mut self, id: usize, method: &str, params: Value) -> Result<Value, RehomeError> {
        self.send(json!({"id":id,"method":method,"params":params}))?;
        let mut response = self
            .replies
            .recv_timeout(Duration::from_secs(120))
            .map_err(|_| {
                failure(format!(
                    "Codex did not reply to {method} while indexing linked history"
                ))
            })?;
        if response["id"].as_u64() != Some(id as u64) || response.get("error").is_some() {
            return Err(failure(format!(
                "Codex rejected {method} while indexing linked history"
            )));
        }
        response
            .get_mut("result")
            .map(Value::take)
            .ok_or_else(|| failure("Codex returned no history result"))
    }
}

impl Drop for AppServer {
    fn drop(&mut self) {
        self.child.stdin.take();
        // The history query has returned and its SQLite writes have committed.
        // Terminate only this isolated child, even if the server fails to exit.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn failure(error: impl std::fmt::Display) -> RehomeError {
    RehomeError::new(
        ErrorCode::RestoreFailed,
        format!("linked history index: {error}"),
    )
}
