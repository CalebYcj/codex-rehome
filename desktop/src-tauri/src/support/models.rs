use crate::core::{
    error::{ErrorCode, RehomeError},
    models::{ContentCounts, RecoveryStatus, SourceOs, VerificationReport},
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use uuid::Uuid;

pub const KNOWLEDGE_REVISION: &str = "support-v1";
pub const MAX_SESSIONS: usize = 100;

// Public diagnostics must never carry arbitrary text, even after loading a
// locally saved incident. Unrecognized messages deliberately stay unknown.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FailureReason {
    #[default]
    Unknown,
    PackageSelectionLost,
    LocationSelectionLost,
    PackageChanged,
    PackageUnavailable,
    ArchiveUnreadable,
    ManifestInvalid,
    WrongPackageType,
    ChecksumMismatch,
    UnsupportedSchema,
    HistoryConflict,
    HistoryMissing,
    HistoryCycle,
    HistoryChainInvalid,
    DuplicateConversation,
    ConversationUnreadable,
    SourceChanging,
    DiskFull,
    StagingConflict,
    BundleSymlink,
}

impl FailureReason {
    pub fn affected_chat(self, error: &RehomeError) -> Option<Uuid> {
        if self != Self::HistoryChainInvalid {
            return None;
        }
        error
            .message
            .strip_prefix("invalid or ambiguous history chain for ")?
            .parse()
            .ok()
    }

    pub fn classify(error: &RehomeError) -> Self {
        use FailureReason::*;
        match error.code {
            ErrorCode::ChecksumMismatch => return ChecksumMismatch,
            ErrorCode::UnsupportedSchema => return UnsupportedSchema,
            ErrorCode::DiskSpaceInsufficient => return DiskFull,
            ErrorCode::PackageInvalid | ErrorCode::RestoreFailed => {}
            _ => return Unknown,
        }
        match error.message.as_str() {
            "package selection expired or was not found" => PackageSelectionLost,
            "restore location selection expired or was not found" => LocationSelectionLost,
            "selected package archive hash changed after inspection"
            | "selected package file identity changed after inspection"
            | "package changed while it was being inspected"
            | "package archive changed after restore planning" => PackageChanged,
            "selected package must use the .rehome extension"
            | "manifest format is not codex-rehome" => WrongPackageType,
            "manifest.json is missing" | "checksums.sha256 is missing" => ManifestInvalid,
            "inconsistent paginated history_base and fork reference"
            | "paginated fork reference has an incompatible history_mode"
            | "invalid paginated fork ordinal cutoff"
            | "paginated fork cutoff has no valid required source rollout ID" => HistoryConflict,
            "paginated history dependency cycle" => HistoryCycle,
            "linked history source file is missing or ambiguous" => HistoryMissing,
            s if s.starts_with("invalid ZIP container:")
                || s.starts_with("could not read ZIP entry:") =>
            {
                ArchiveUnreadable
            }
            s if s.starts_with("manifest.json is invalid:")
                || s.starts_with("legacy MANIFEST.json is invalid:") =>
            {
                ManifestInvalid
            }
            s if s.starts_with("could not open selected package identity:")
                || s.starts_with("could not inspect selected package identity:")
                || s.starts_with("could not inspect package:")
                || s.starts_with("could not open package:") =>
            {
                PackageUnavailable
            }
            s if s.starts_with("invalid paginated history_base ") => HistoryConflict,
            s if s.starts_with("required source rollout ") => HistoryMissing,
            s if s.starts_with("invalid or ambiguous history chain for ")
                || s.starts_with("linked history source ")
                || s.starts_with("paginated history_base source ") =>
            {
                HistoryChainInvalid
            }
            s if s.starts_with("target inventory contains duplicate conversation IDs") => {
                DuplicateConversation
            }
            s if s.starts_with("selected compressed Codex conversation cannot be read:")
                || s.starts_with("could not export compressed Codex conversation ") =>
            {
                ConversationUnreadable
            }
            s if s.starts_with("source file kept changing while being packaged") => SourceChanging,
            s if s.starts_with("private staging cannot be inside") => StagingConflict,
            s if s.starts_with("symbolic links are not allowed in selected Codex bundles") => {
                BundleSymlink
            }
            _ => Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Export,
    Inspect,
    Destinations,
    Plan,
    Apply,
    UserReported,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub enum Locale {
    #[serde(rename = "zh-CN")]
    ZhCn,
    #[serde(rename = "en")]
    En,
}
impl Locale {
    pub fn is_zh(self) -> bool {
        matches!(self, Self::ZhCn)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionTarget {
    pub id: Uuid,
    pub path: PathBuf,
    pub cwd: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupportSnapshot {
    pub schema_version: u32,
    pub knowledge_revision: String,
    pub support_id: Uuid,
    pub created_at: String,
    pub app_version: String,
    pub stage: Stage,
    pub source_os: Option<SourceOs>,
    pub package_schema: Option<u32>,
    pub counts: Option<ContentCounts>,
    pub error_code: Option<ErrorCode>,
    #[serde(default)]
    pub reason: FailureReason,
    pub local_error_excerpt: Option<String>,
    pub user_note: Option<String>,
    #[serde(default)]
    pub user_confirmed_failure: bool,
    pub transaction_id: Option<Uuid>,
    pub transaction_status: Option<RecoveryStatus>,
    pub backup_path: Option<PathBuf>,
    pub codex_home: Option<PathBuf>,
    pub package_path: Option<PathBuf>,
    pub project_paths: Vec<PathBuf>,
    #[serde(default)]
    pub projects_truncated: bool,
    pub sessions: Vec<SessionTarget>,
    pub omitted_sessions: usize,
    pub index_path: Option<PathBuf>,
    pub verification_at_import: Option<VerificationReport>,
}
impl SupportSnapshot {
    pub fn new(stage: Stage) -> Self {
        Self {
            schema_version: 1,
            knowledge_revision: KNOWLEDGE_REVISION.into(),
            support_id: Uuid::new_v4(),
            created_at: Utc::now().to_rfc3339(),
            app_version: env!("CARGO_PKG_VERSION").into(),
            stage,
            source_os: None,
            package_schema: None,
            counts: None,
            error_code: None,
            reason: FailureReason::Unknown,
            local_error_excerpt: None,
            user_note: None,
            user_confirmed_failure: false,
            transaction_id: None,
            transaction_status: None,
            backup_path: None,
            codex_home: None,
            package_path: None,
            project_paths: vec![],
            projects_truncated: false,
            sessions: vec![],
            omitted_sessions: 0,
            index_path: None,
            verification_at_import: None,
        }
    }
    pub fn record_error(&mut self, error: &RehomeError) {
        self.error_code = Some(error.code);
        self.reason = FailureReason::classify(error);
        self.local_error_excerpt = Some(super::render::private_excerpt(&error.message));
    }
    pub fn can_handoff(&self) -> bool {
        self.error_code.is_some() || self.user_confirmed_failure
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SupportFailure {
    // The UI may offer to deselect this chat. Never include it in public_text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub affected_chat_id: Option<Uuid>,
    #[serde(flatten)]
    pub error: RehomeError,
    pub reason: FailureReason,
    pub support_id: Uuid,
}

#[derive(Debug, Clone, Serialize)]
pub struct SupportPreview {
    pub support_id: Uuid,
    pub codex_text: String,
    pub github_text: String,
    pub reveal_id: Option<Uuid>,
    pub saved: bool,
    pub can_recheck: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SupportSource {
    Incident { support_id: Uuid },
    Transaction { transaction_id: Uuid },
}
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrepareSelection {
    pub source: SupportSource,
    pub locale: Locale,
    pub user_note: Option<String>,
    #[serde(default)]
    pub failure_confirmed: bool,
}
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextKind {
    Codex,
    Github,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CopySelection {
    pub support_id: Uuid,
    pub kind: TextKind,
    pub locale: Locale,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IssueSelection {
    pub support_id: Uuid,
    pub locale: Locale,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecheckSelection {
    pub support_id: Uuid,
}
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueOpenResult {
    Opened,
    CopyRequired,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Pass,
    Fail,
    Unknown,
    NotApplicable,
}
#[derive(Debug, Clone, Serialize)]
pub struct Check {
    pub subject: String,
    pub code: String,
    pub status: CheckStatus,
}
#[derive(Debug, Clone, Serialize)]
pub struct RecheckReport {
    pub checked_at: String,
    pub checks: Vec<Check>,
    pub omitted_sessions: usize,
}
