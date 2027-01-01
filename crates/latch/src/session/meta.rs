//! Small metadata sidecar for display and launch fields the kernel does not own.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::manifest::{AgentKind, DisplayMetadata, LaunchSpec, SourceInfo, TerminalSize};
use super::paths::{SessionPaths, FILE_MODE};

/// Metadata schema version.
pub const META_FORMAT_VERSION: u32 = 1;
/// Maximum persisted display length.
pub const MAX_DISPLAY_CHARS: usize = 200;

/// Persisted display metadata for a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMeta {
    /// Schema version.
    pub format_version: u32,
    /// Session identifier.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Optional human title.
    pub title: Option<String>,
    /// Working directory.
    pub cwd: PathBuf,
    /// Redacted program label.
    pub command_label: String,
    /// Hosted harness Latch recognized from launch argv, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    /// RFC 3339 creation time.
    pub created_at: String,
    /// Initial geometry.
    pub initial_size: TerminalSize,
    /// Integration provenance.
    #[serde(default = "unknown_source")]
    pub source: SourceInfo,
}

// New CLI launches have a known source. Old sidecars without one do not.
fn unknown_source() -> SourceInfo {
    SourceInfo {
        kind: String::new(),
        ..SourceInfo::default()
    }
}

/// Exit information derived from latchd's retained child status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExitRecord {
    /// Shell-compatible exit status, including `128 + signal`.
    pub code: Option<i32>,
    /// Signal reported by the session kernel.
    pub signal: Option<String>,
    /// Best available RFC 3339 exit observation time.
    pub exited_at: String,
}

/// Named arguments used to derive safe metadata.
pub struct MetaRequest<'a> {
    /// Session id.
    pub id: &'a str,
    /// Launch details.
    pub launch: &'a LaunchSpec,
    /// Display details.
    pub display: &'a DisplayMetadata,
    /// Creation timestamp.
    pub created_at: &'a str,
}

struct AtomicWrite<'a, T> {
    path: &'a Path,
    value: &'a T,
    exclusive: bool,
}

/// Metadata read/write failures.
#[derive(Debug, thiserror::Error)]
pub enum MetaError {
    /// Filesystem failure.
    #[error("{path}: {source}")]
    Io {
        /// Path being accessed.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: std::io::Error,
    },
    /// Metadata already exists.
    #[error("{path} already exists; meta.json is written once")]
    AlreadyWritten {
        /// Existing metadata path.
        path: PathBuf,
    },
    /// Metadata was malformed.
    #[error("{path} is malformed: {detail}")]
    Malformed {
        /// Metadata path.
        path: PathBuf,
        /// Parser detail.
        detail: String,
    },
    /// Metadata schema is unsupported.
    #[error("{path} has format version {found}; this build reads {supported}")]
    UnsupportedVersion {
        /// Metadata path.
        path: PathBuf,
        /// Found version.
        found: u32,
        /// Supported version.
        supported: u32,
    },
}

/// Derives bounded, non-secret metadata from launch material.
pub fn derive(request: MetaRequest<'_>) -> SessionMeta {
    let command_label = request
        .display
        .command_label
        .as_deref()
        .map(sanitize_display)
        .filter(|label| !label.is_empty())
        .unwrap_or_else(|| redact_command(&request.launch.argv));
    let name = request
        .display
        .name
        .as_deref()
        .map(sanitize_display)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| derive_name(&request.launch.cwd, &command_label));
    SessionMeta {
        format_version: META_FORMAT_VERSION,
        id: sanitize_display(request.id),
        name,
        title: request
            .display
            .title
            .as_deref()
            .map(sanitize_display)
            .filter(|title| !title.is_empty()),
        cwd: request.launch.cwd.clone(),
        command_label,
        harness: launch_harness(request.launch).map(str::to_owned),
        created_at: request.created_at.to_owned(),
        initial_size: request.launch.size,
        source: SourceInfo {
            kind: sanitize_display(&request.display.source.kind),
            external_run_id: request
                .display
                .source
                .external_run_id
                .as_deref()
                .map(sanitize_display)
                .filter(|value| !value.is_empty()),
            request_id: request
                .display
                .source
                .request_id
                .as_deref()
                .map(sanitize_display)
                .filter(|value| !value.is_empty()),
        },
    }
}

/// Writes metadata exactly once.
pub fn write_once(paths: &SessionPaths, meta: &SessionMeta) -> Result<(), MetaError> {
    if paths.meta().exists() {
        return Err(MetaError::AlreadyWritten { path: paths.meta() });
    }
    write_atomic(AtomicWrite {
        path: &paths.meta(),
        value: meta,
        exclusive: true,
    })
}

/// Atomically updates display metadata.
pub fn update(paths: &SessionPaths, meta: &SessionMeta) -> Result<(), MetaError> {
    if !paths.meta().is_file() {
        return Err(MetaError::Io {
            path: paths.meta(),
            source: std::io::Error::new(std::io::ErrorKind::NotFound, "meta.json is missing"),
        });
    }
    write_atomic(AtomicWrite {
        path: &paths.meta(),
        value: meta,
        exclusive: false,
    })
}

/// Reads and validates metadata.
pub fn read(paths: &SessionPaths) -> Result<SessionMeta, MetaError> {
    let path = paths.meta();
    let bytes = fs::read(&path).map_err(|source| MetaError::Io {
        path: path.clone(),
        source,
    })?;
    let meta: SessionMeta =
        serde_json::from_slice(&bytes).map_err(|error| MetaError::Malformed {
            path: path.clone(),
            detail: error.to_string(),
        })?;
    if meta.format_version != META_FORMAT_VERSION {
        return Err(MetaError::UnsupportedVersion {
            path,
            found: meta.format_version,
            supported: META_FORMAT_VERSION,
        });
    }
    Ok(meta)
}

/// Sanitizes untrusted display text.
pub fn sanitize_display(raw: &str) -> String {
    raw.chars()
        .filter(|character| !character.is_control())
        .take(MAX_DISPLAY_CHARS)
        .collect()
}

/// Hosted harness a launch runs: the agent the launcher declared, or — for a
/// manifest that predates the declaration — the one argv starts directly.
///
/// A shell wrapper is never looked inside. A launcher that starts an agent
/// through a shell declares it with `launch.agent` and `launch.login_shell`.
pub fn launch_harness(launch: &LaunchSpec) -> Option<&'static str> {
    launch
        .agent
        .or_else(|| harness_kind(&launch.argv))
        .map(AgentKind::harness)
}

/// Hosted agent Latch recognizes from launch argv's executable basename.
pub fn harness_kind(argv: &[String]) -> Option<AgentKind> {
    match redact_command(argv).as_str() {
        "claude" => Some(AgentKind::Claude),
        "codex" => Some(AgentKind::Codex),
        "agent" | "cursor-agent" => Some(AgentKind::Cursor),
        _ => None,
    }
}

/// Reduces argv to the executable basename.
pub fn redact_command(argv: &[String]) -> String {
    argv.first()
        .and_then(|program| Path::new(program).file_name())
        .and_then(|program| program.to_str())
        .map(sanitize_display)
        .unwrap_or_default()
}

/// Derives a recognizable default name.
pub fn derive_name(cwd: &Path, command_label: &str) -> String {
    let directory = cwd
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("session");
    let directory = sanitize_display(directory);
    if command_label.is_empty() {
        directory
    } else {
        sanitize_display(&format!("{directory}-{command_label}"))
    }
}

fn write_atomic<T: Serialize>(request: AtomicWrite<'_, T>) -> Result<(), MetaError> {
    let bytes = serde_json::to_vec(request.value).map_err(|error| MetaError::Malformed {
        path: request.path.to_owned(),
        detail: error.to_string(),
    })?;
    let io_error = |source| MetaError::Io {
        path: request.path.to_owned(),
        source,
    };
    // The temporary is created exclusively, never through a symlink, and has
    // its final mode before it is published under the real name.
    let temp =
        crate::fsio::write_private_temp(request.path, &bytes, FILE_MODE).map_err(io_error)?;
    let result = if request.exclusive {
        fs::hard_link(&temp, request.path).map_err(|source| {
            if source.kind() == std::io::ErrorKind::AlreadyExists {
                MetaError::AlreadyWritten {
                    path: request.path.to_owned(),
                }
            } else {
                io_error(source)
            }
        })
    } else {
        fs::rename(&temp, request.path).map_err(io_error)
    };
    let _ = fs::remove_file(&temp);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::manifest::LaunchSpec;

    fn launch(argv: Vec<String>) -> LaunchSpec {
        LaunchSpec {
            argv,
            cwd: PathBuf::from("/tmp/app"),
            env: Default::default(),
            inherit_env: true,
            size: TerminalSize::new(80, 24),
            term: "xterm-256color".to_owned(),
            agent: None,
            login_shell: None,
        }
    }

    fn derive_argv(argv: Vec<String>) -> SessionMeta {
        let launch = launch(argv);
        let display = DisplayMetadata::default();
        derive(MetaRequest {
            id: "ses_test",
            launch: &launch,
            display: &display,
            created_at: "2026-08-13T00:00:00Z",
        })
    }

    #[test]
    fn writes_are_private_exclusive_and_leave_no_temporary() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let paths = SessionPaths::new(temp.path());
        let mut meta = derive_argv(vec!["/bin/zsh".to_owned()]);
        write_once(&paths, &meta).unwrap();
        assert!(matches!(
            write_atomic(AtomicWrite {
                path: &paths.meta(),
                value: &meta,
                exclusive: true,
            }),
            Err(MetaError::AlreadyWritten { .. })
        ));
        meta.name = "renamed".to_owned();
        update(&paths, &meta).unwrap();
        assert_eq!(read(&paths).unwrap().name, "renamed");
        let mode = fs::metadata(paths.meta()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, FILE_MODE);
        let names: Vec<_> = fs::read_dir(temp.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, ["meta.json"]);
        // A crash between staging and publishing leaves a name uninstall's
        // inventory recognises as this file's temporary.
        let staged = crate::fsio::write_private_temp(&paths.meta(), b"{}", FILE_MODE).unwrap();
        let staged = staged.file_name().unwrap().to_str().unwrap();
        assert!(crate::fsio::is_temp_for(staged, "meta.json"), "{staged}");
    }

    #[test]
    fn claude_argv_persists_a_harness_marker() {
        let meta = derive_argv(vec!["/usr/local/bin/claude".to_owned(), "-p".to_owned()]);
        assert_eq!(meta.harness.as_deref(), Some("claude"));
        assert_eq!(meta.command_label, "claude");
    }

    #[test]
    fn codex_argv_persists_a_harness_marker() {
        let meta = derive_argv(vec!["/usr/local/bin/codex".to_owned(), "exec".to_owned()]);
        assert_eq!(meta.harness.as_deref(), Some("codex"));
        assert_eq!(meta.command_label, "codex");
    }

    #[test]
    fn shell_argv_does_not_mark_a_harness() {
        let meta = derive_argv(vec!["/bin/zsh".to_owned(), "-il".to_owned()]);
        assert_eq!(meta.harness, None);
        assert_eq!(meta.command_label, "zsh");
    }

    /// The desktop and Overlord launches that could not open in Chat: the
    /// agent is text inside a shell command, which Latch never parses.
    #[test]
    fn a_shell_command_that_runs_an_agent_is_not_marked() {
        let meta = derive_argv(vec![
            "/bin/zsh".to_owned(),
            "-lc".to_owned(),
            "claude".to_owned(),
        ]);
        assert_eq!(meta.harness, None);
    }

    #[test]
    fn a_declared_agent_is_marked_even_when_a_login_shell_starts_it() {
        for (agent, program) in [
            (crate::session::manifest::AgentKind::Claude, "claude"),
            (crate::session::manifest::AgentKind::Codex, "codex"),
        ] {
            let mut launch = launch(vec![program.to_owned()]);
            launch.agent = Some(agent);
            launch.login_shell = Some(crate::session::manifest::LoginShell {
                path: PathBuf::from("/bin/zsh"),
                prelude: None,
            });
            let display = DisplayMetadata::default();
            let meta = derive(MetaRequest {
                id: "ses_test",
                launch: &launch,
                display: &display,
                created_at: "2026-08-13T00:00:00Z",
            });
            assert_eq!(meta.harness.as_deref(), Some(program));
            assert_eq!(meta.command_label, program);
        }
    }
}
