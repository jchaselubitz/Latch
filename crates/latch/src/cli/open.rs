//! Open a local viewer attached to an existing session.
//!
//! Viewer opening is deliberately separate from session creation: a successful
//! worker spawn is the durable launch boundary, while a GUI viewer is optional
//! presentation that may be closed and reopened without affecting the process.

#[cfg(target_os = "macos")]
use std::time::Duration;

use anyhow::bail;
use anyhow::Context;

use crate::cli::json::OpenReport;
use crate::cli::manage;
use crate::session::paths::{LatchHome, SessionId, SessionPaths};
use crate::session::{timing, viewer};
#[cfg(any(target_os = "macos", test))]
use crate::util::shell_quote;

/// How long `latch open` waits for proof that the viewer arrived before
/// returning and leaving it to finish on its own.
///
/// Opening a window is presentation, but the caller is Overlord's runner: it
/// spawns this command synchronously and cannot report the launch until the
/// command exits. A cold or busy terminal application can hold an AppleScript
/// call for minutes, which used to hold the execution request in `launching`
/// for exactly as long — long enough to run into the launch TTL. The session is
/// already durable by this point, so a viewer that is still starting is
/// reported as pending rather than waited out.
#[cfg(target_os = "macos")]
const VIEWER_CONFIRMATION_TIMEOUT: Duration = Duration::from_secs(8);
/// Gap between checks for an attached viewer. Each check queries latchd,
/// so this trades a little latency for far fewer processes.
#[cfg(target_os = "macos")]
const VIEWER_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// The config key holding the default viewer-opening shape.
pub const OPEN_BEHAVIOR_KEY: &str = "open.behavior";

/// How the viewer should present the attachment.
///
/// The caller may state this per invocation; otherwise it comes from
/// `open.behavior` in `~/.latch/config.toml`. Overlord and Latch Desktop both
/// hold their own window-or-tab preference, and neither could reach this code
/// path while the AppleScript was fixed at `create window`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OpenBehavior {
    /// A new viewer window.
    #[default]
    NewWindow,
    /// A new tab in the viewer's current window, falling back to a window when
    /// the viewer has none open.
    NewTab,
}

impl OpenBehavior {
    /// The canonical wire and config spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NewWindow => "new-window",
            Self::NewTab => "new-tab",
        }
    }

    /// Parses a caller- or config-supplied spelling.
    ///
    /// Both the bare noun and the `new-` form are accepted because the flag
    /// reads as `--as tab` while the stored key reads as `new-tab`.
    pub fn parse(value: &str) -> anyhow::Result<Self> {
        match value.trim().to_ascii_lowercase().replace('_', "-").as_str() {
            "window" | "new-window" => Ok(Self::NewWindow),
            "tab" | "new-tab" => Ok(Self::NewTab),
            other => bail!("unsupported open behavior `{other}`; expected `window` or `tab`"),
        }
    }
}

/// The config key holding the default for opening a viewer without focus.
pub const OPEN_BACKGROUND_KEY: &str = "open.background";

/// Parses a stored `open.background` value.
///
/// A malformed value is an error for the same reason a malformed
/// `open.behavior` is: a typo should surface where it can be fixed.
pub fn parse_background(value: &str) -> anyhow::Result<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Ok(true),
        "false" | "no" | "off" | "0" => Ok(false),
        other => bail!("unsupported value `{other}`; expected `true` or `false`"),
    }
}

/// A request to open one session in a local terminal viewer.
#[derive(Debug, Clone)]
pub struct OpenRequest {
    /// Where sessions live for this invocation.
    pub home: LatchHome,
    /// Existing session id or display name.
    pub session: String,
    /// Viewer identifier. The initial local integration supports `iterm`.
    pub viewer: String,
    /// Caller-stated shape; `None` defers to the stored preference.
    pub behavior: Option<OpenBehavior>,
    /// Caller-stated focus: `Some(true)` opens the viewer without bringing it
    /// to the front. `None` defers to `open.background`, then to foreground.
    pub background: Option<bool>,
}

/// How far a viewer open got before this command returned.
///
/// Only the macOS viewer can reach `Arrived`; elsewhere `open_iterm` refuses
/// outright, so the variant is unconstructed rather than unreachable.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ViewerArrival {
    /// The viewer attached, or its launcher exited successfully.
    Arrived,
    /// The launcher is still working; the window has not been seen yet.
    Pending,
}

impl ViewerArrival {
    fn as_str(self) -> &'static str {
        match self {
            Self::Arrived => "arrived",
            Self::Pending => "pending",
        }
    }
}

/// Everything the platform viewer needs to present one session.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct ViewerRequest<'a> {
    home: &'a LatchHome,
    id: &'a SessionId,
    paths: &'a SessionPaths,
    behavior: OpenBehavior,
    background: bool,
}

/// Opens a terminal viewer attached to a session without changing that
/// session's lifecycle.
pub fn open(request: OpenRequest) -> anyhow::Result<OpenReport> {
    let mut watch = timing::Stopwatch::start();
    let viewer_kind = request.viewer.to_ascii_lowercase();
    if viewer_kind != "iterm" {
        bail!(
            "unsupported viewer `{}`; supported viewers: iterm",
            request.viewer
        );
    }
    let behavior = match request.behavior {
        Some(behavior) => behavior,
        None => configured_behavior(&request.home)?,
    };
    let background = match request.background {
        Some(background) => background,
        None => configured_background(&request.home)?,
    };
    let id = manage::resolve_existing(&request.home, &request.session)?;
    let paths = request.home.session(&id);
    timing::record(&paths, "open.resolve", watch.lap(), None);

    // Announced before the viewer is asked for, so the session's launcher can
    // tell a terminal that is on its way from one that is never coming.
    let _ = viewer::announce(&paths, &viewer_kind, behavior.as_str());
    let arrival = match open_iterm(ViewerRequest {
        home: &request.home,
        id: &id,
        paths: &paths,
        behavior,
        background,
    }) {
        Ok(arrival) => arrival,
        Err(error) => {
            timing::record(&paths, "open.viewer", watch.lap(), Some("failed"));
            viewer::clear(&paths);
            return Err(error);
        }
    };
    timing::record(&paths, "open.viewer", watch.lap(), Some(arrival.as_str()));
    Ok(OpenReport {
        id: id.to_string(),
        viewer: viewer_kind,
        opened: true,
        pending: arrival == ViewerArrival::Pending,
        behavior: behavior.as_str().to_owned(),
        background,
    })
}

/// Reads the stored default. A malformed value is an error rather than a silent
/// fallback, so a typo in the config surfaces where it can be fixed.
fn configured_behavior(home: &LatchHome) -> anyhow::Result<OpenBehavior> {
    match manage::config_value(home, OPEN_BEHAVIOR_KEY)? {
        Some(value) => OpenBehavior::parse(&value)
            .with_context(|| format!("`{OPEN_BEHAVIOR_KEY}` in {}", home.config_file().display())),
        None => Ok(OpenBehavior::default()),
    }
}

/// Reads the stored focus default; absent means foreground.
fn configured_background(home: &LatchHome) -> anyhow::Result<bool> {
    match manage::config_value(home, OPEN_BACKGROUND_KEY)? {
        Some(value) => parse_background(&value).with_context(|| {
            format!(
                "`{OPEN_BACKGROUND_KEY}` in {}",
                home.config_file().display()
            )
        }),
        None => Ok(false),
    }
}

/// The AppleScript run for each shape.
///
/// iTerm can create a tab directly, but only in a window that exists; a first
/// launch has none, so the tab script opens a window in that case rather than
/// failing after the session is already running.
///
/// A background open never sends `activate`, but iTerm still takes focus when
/// it creates a window, so the script notes the frontmost application first
/// and hands focus back afterwards. `path to frontmost application` is a
/// Standard Additions call and needs no System Events permission; the restore
/// is wrapped in `try` because the window already exists by then and a refused
/// `activate` must not turn a successful open into a failure.
#[cfg(any(target_os = "macos", test))]
fn iterm_script(behavior: OpenBehavior, background: bool) -> String {
    let create = match behavior {
        OpenBehavior::NewWindow => "create window with default profile command (item 1 of argv)\n",
        OpenBehavior::NewTab => {
            "if (count of windows) is 0 then\n\
             create window with default profile command (item 1 of argv)\n\
             else\n\
             tell current window to create tab with default profile command (item 1 of argv)\n\
             end if\n"
        }
    };
    if background {
        format!(
            "on run argv\n\
             set previousApp to missing value\n\
             try\n\
             set previousApp to (path to frontmost application as text)\n\
             end try\n\
             tell application \"iTerm\"\n\
             {create}\
             end tell\n\
             try\n\
             if previousApp is not missing value and \
             (path to frontmost application as text) is not previousApp then\n\
             tell application previousApp to activate\n\
             end if\n\
             end try\n\
             end run"
        )
    } else {
        format!(
            "on run argv\n\
             tell application \"iTerm\"\n\
             activate\n\
             {create}\
             end tell\n\
             end run"
        )
    }
}

#[cfg(target_os = "macos")]
fn open_iterm(request: ViewerRequest<'_>) -> anyhow::Result<ViewerArrival> {
    use std::fs::OpenOptions;
    use std::os::unix::fs::OpenOptionsExt;
    use std::process::{Command, Stdio};
    use std::time::Instant;

    let shell = std::env::var_os("SHELL")
        .filter(|value| std::path::Path::new(value).is_absolute())
        .unwrap_or_else(|| "/bin/zsh".into());
    // A noninteractive login shell may omit the CLI install directory from PATH.
    let latch = std::env::current_exe().context("cannot locate Latch for iTerm")?;
    let command = host_attach_command(shell, &latch, request.id.as_str());
    // osascript keeps running after this command returns on the pending path,
    // so its diagnostics go to a file rather than a pipe this process owns:
    // a failure that happens later is still readable beside the session, and
    // no write of ours can be lost to a closed pipe.
    let log = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(crate::session::paths::FILE_MODE)
        .open(request.paths.viewer_log())
        .ok();
    let mut child = Command::new("osascript")
        .arg("-e")
        .arg(iterm_script(request.behavior, request.background))
        // Passing the command as an argv item avoids interpolating session ids
        // or executable paths into AppleScript source.
        .arg(&command)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log.map_or_else(Stdio::null, Stdio::from))
        .spawn()
        .context("cannot invoke osascript to open iTerm")?;

    let deadline = Instant::now() + VIEWER_CONFIRMATION_TIMEOUT;
    loop {
        if let Some(status) = child
            .try_wait()
            .context("cannot wait for the viewer to open")?
        {
            if status.success() {
                return Ok(ViewerArrival::Arrived);
            }
            bail!(
                "iTerm did not open the Latch session: {}",
                viewer_diagnostic(request.paths)
            );
        }
        // An attached client is better evidence than the launcher's exit: the
        // viewer is already showing the session, whatever osascript is still
        // finishing.
        if crate::engine::surface_attached(request.home, request.id) {
            return Ok(ViewerArrival::Arrived);
        }
        if Instant::now() >= deadline {
            return Ok(ViewerArrival::Pending);
        }
        std::thread::sleep(VIEWER_POLL_INTERVAL);
    }
}

/// The last thing the viewer launcher wrote, trimmed for a one-line error.
#[cfg(target_os = "macos")]
fn viewer_diagnostic(paths: &SessionPaths) -> String {
    let text = std::fs::read_to_string(paths.viewer_log()).unwrap_or_default();
    let detail = text.trim().lines().next_back().unwrap_or("").trim();
    if detail.is_empty() {
        format!("see {}", paths.viewer_log().display())
    } else {
        detail.to_owned()
    }
}

#[cfg(any(target_os = "macos", test))]
fn host_attach_command(
    shell: impl AsRef<std::ffi::OsStr>,
    latch: &std::path::Path,
    session_id: &str,
) -> String {
    let attach = format!(
        "exec {} attach {}",
        shell_quote(latch),
        shell_quote(session_id)
    );
    // iTerm's AppleScript `command` replaces the profile's login command; it
    // is not itself a shell script. Put the real executable first so iTerm's
    // launcher can exec it directly. The login shell interprets the inner
    // command, where `exec` is useful because it leaves `latch attach` as the
    // terminal's foreground process.
    format!("{} -lc {}", shell_quote(shell), shell_quote(attach))
}

#[cfg(not(target_os = "macos"))]
fn open_iterm(_request: ViewerRequest<'_>) -> anyhow::Result<ViewerArrival> {
    bail!("opening iTerm is only supported on macOS")
}

#[cfg(test)]
mod tests {
    use super::{host_attach_command, iterm_script, shell_quote, OpenBehavior};

    #[test]
    fn open_behavior_accepts_both_the_flag_and_config_spellings() {
        for value in ["window", "new-window", "New-Window", " new_window "] {
            assert_eq!(OpenBehavior::parse(value).unwrap(), OpenBehavior::NewWindow);
        }
        for value in ["tab", "new-tab", "NEW_TAB"] {
            assert_eq!(OpenBehavior::parse(value).unwrap(), OpenBehavior::NewTab);
        }
        assert_eq!(OpenBehavior::default(), OpenBehavior::NewWindow);
        assert_eq!(OpenBehavior::NewTab.as_str(), "new-tab");
        assert_eq!(
            OpenBehavior::parse(OpenBehavior::NewTab.as_str()).unwrap(),
            OpenBehavior::NewTab
        );
    }

    #[test]
    fn an_unknown_open_behavior_is_rejected_rather_than_silently_defaulted() {
        let error = OpenBehavior::parse("split").expect_err("`split` is not a shape");
        assert!(error.to_string().contains("split"), "{error}");
    }

    /// The tab script has to survive a first launch with no iTerm window, which
    /// `create tab` alone cannot: it targets `current window`.
    #[test]
    fn the_tab_script_still_opens_a_window_when_iterm_has_none() {
        let script = iterm_script(OpenBehavior::NewTab, false);

        assert!(
            script.contains("if (count of windows) is 0 then"),
            "{script}"
        );
        assert!(
            script.contains("tell current window to create tab with default profile command"),
            "{script}"
        );
        assert!(
            script.contains("create window with default profile command"),
            "{script}"
        );
    }

    #[test]
    fn the_window_script_never_creates_a_tab() {
        let script = iterm_script(OpenBehavior::NewWindow, false);

        assert!(!script.contains("create tab"), "{script}");
        assert!(
            script.contains("create window with default profile command"),
            "{script}"
        );
    }

    /// A background open must never raise iTerm, and must hand focus back to
    /// whatever was frontmost; a foreground open keeps today's `activate`.
    #[test]
    fn a_background_script_never_activates_iterm_and_restores_focus() {
        for behavior in [OpenBehavior::NewWindow, OpenBehavior::NewTab] {
            let foreground = iterm_script(behavior, false);
            assert!(
                foreground.contains("tell application \"iTerm\"\nactivate\n"),
                "{foreground}"
            );

            let background = iterm_script(behavior, true);
            assert!(
                !background.contains("tell application \"iTerm\"\nactivate"),
                "{background}"
            );
            assert!(
                background.contains("set previousApp to (path to frontmost application as text)"),
                "{background}"
            );
            assert!(
                background.contains("tell application previousApp to activate"),
                "{background}"
            );
            assert!(!background.contains("System Events"), "{background}");
        }
    }

    #[test]
    fn the_background_preference_parses_strictly() {
        for value in ["true", " YES ", "on", "1"] {
            assert!(super::parse_background(value).unwrap());
        }
        for value in ["false", "No", "off", "0"] {
            assert!(!super::parse_background(value).unwrap());
        }
        assert!(super::parse_background("sometimes").is_err());
    }

    /// Both scripts read the attach command from `argv`, never from interpolated
    /// AppleScript source; a session id must not be able to become script text.
    #[test]
    fn neither_script_interpolates_the_attach_command() {
        for behavior in [OpenBehavior::NewWindow, OpenBehavior::NewTab] {
            for background in [false, true] {
                let script = iterm_script(behavior, background);
                assert!(script.starts_with("on run argv\n"), "{script}");
                assert!(script.contains("(item 1 of argv)"), "{script}");
            }
        }
    }

    #[test]
    fn shell_quote_preserves_spaces_and_single_quotes() {
        assert_eq!(
            shell_quote("/Applications/Latch's App/latch"),
            "'/Applications/Latch'\"'\"'s App/latch'"
        );
    }

    /// Splits a command string into words the way a POSIX shell does.
    ///
    /// The construction bug this file guards against produced a command whose
    /// *substrings* all looked right while its *words* were wrong, so the tests
    /// have to tokenize rather than match text.
    fn split_shell_words(input: &str) -> Vec<String> {
        #[derive(PartialEq)]
        enum Quote {
            None,
            Single,
            Double,
        }

        let mut words = Vec::new();
        let mut current = String::new();
        let mut started = false;
        let mut quote = Quote::None;
        let mut escaped = false;

        for character in input.chars() {
            if escaped {
                current.push(character);
                started = true;
                escaped = false;
                continue;
            }
            match (&quote, character) {
                (Quote::None, '\\') | (Quote::Double, '\\') => escaped = true,
                (Quote::None, '\'') => {
                    quote = Quote::Single;
                    started = true;
                }
                (Quote::Single, '\'') => quote = Quote::None,
                (Quote::None, '"') => {
                    quote = Quote::Double;
                    started = true;
                }
                (Quote::Double, '"') => quote = Quote::None,
                (Quote::None, character) if character.is_ascii_whitespace() => {
                    if started {
                        words.push(std::mem::take(&mut current));
                        started = false;
                    }
                }
                (_, character) => {
                    current.push(character);
                    started = true;
                }
            }
        }
        assert!(quote == Quote::None, "unbalanced quotes in `{input}`");
        assert!(!escaped, "trailing backslash in `{input}`");
        if started {
            words.push(current);
        }
        words
    }

    #[test]
    fn the_session_id_survives_iterm_and_the_login_shell_unaltered() {
        // Two rounds of parsing stand between this string and `latch attach`:
        // iTerm splits the AppleScript `command` into argv, then the login
        // shell parses argv[2] as a script. A quoting error in either round
        // reaches `latch attach` as a corrupted session id, which resolves to
        // no session and exits — an immediately-closing window, not an error
        // anyone can read.
        let argv = split_shell_words(&host_attach_command(
            "/bin/zsh",
            std::path::Path::new("/opt/Jake's Tools/latch"),
            "ses_01JTEST",
        ));

        assert_eq!(argv.len(), 3, "iTerm should see exactly `shell -lc script`");
        assert_eq!(argv[0], "/bin/zsh");
        assert_eq!(argv[1], "-lc");
        assert_eq!(
            split_shell_words(&argv[2]),
            ["exec", "/opt/Jake's Tools/latch", "attach", "ses_01JTEST"]
        );
    }

    #[test]
    fn a_shell_path_with_a_space_and_an_apostrophe_stays_one_word() {
        let argv = split_shell_words(&host_attach_command(
            "/opt/jake's tools/zsh",
            std::path::Path::new("/opt/Jake's Tools/latch"),
            "ses_01JTEST",
        ));

        assert_eq!(argv[0], "/opt/jake's tools/zsh");
        assert_eq!(
            split_shell_words(&argv[2]),
            ["exec", "/opt/Jake's Tools/latch", "attach", "ses_01JTEST"]
        );
    }

    #[test]
    fn iterm_attach_works_without_latch_on_path() {
        let directory = tempfile::tempdir().unwrap();
        let latch = directory.path().join("Jake's latch");
        // A script stub rather than a symlink to /bin/echo: multi-call
        // coreutils builds dispatch on argv[0] and reject an unknown name.
        std::fs::write(&latch, "#!/bin/sh\nprintf '%s\\n' \"$*\"\n").unwrap();
        std::fs::set_permissions(&latch, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let argv = split_shell_words(&host_attach_command("/bin/sh", &latch, "ses_01JTEST"));
        let output = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(&argv[2])
            .env("PATH", "/nonexistent")
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"attach ses_01JTEST\n");
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn non_macos_builds_report_that_iterm_cannot_be_opened() {
        let directory = tempfile::tempdir().unwrap();
        let home = crate::session::paths::LatchHome::new(directory.path().join("latch"));
        let id = crate::session::paths::SessionId::parse("ses_01JTEST").unwrap();
        let paths = home.session(&id);

        let error = super::open_iterm(super::ViewerRequest {
            home: &home,
            id: &id,
            paths: &paths,
            behavior: super::OpenBehavior::NewWindow,
            background: false,
        })
        .expect_err("iTerm is macOS-only");

        assert!(error.to_string().contains("only supported on macOS"));
    }

    /// A viewer that never appears must not leave the session's launcher
    /// waiting on an announcement nobody will follow through on.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_refused_viewer_open_clears_the_in_flight_marker() {
        use crate::session::viewer;

        let directory = tempfile::tempdir().unwrap();
        let home = crate::session::paths::LatchHome::new(directory.path().join("latch"));
        home.ensure().unwrap();
        let id = crate::session::paths::SessionId::parse("ses_01JTEST").unwrap();
        let paths = home.session(&id);
        paths.ensure().unwrap();
        crate::session::meta::write_once(
            &paths,
            &crate::session::meta::derive(crate::session::meta::MetaRequest {
                id: id.as_str(),
                launch: &crate::session::manifest::LaunchManifest::new(
                    crate::session::manifest::LaunchRequest {
                        argv: vec!["/bin/sh".to_owned()],
                        cwd: directory.path().to_path_buf(),
                        size: crate::session::manifest::TerminalSize { cols: 80, rows: 24 },
                    },
                )
                .launch,
                display: &crate::session::manifest::DisplayMetadata::default(),
                created_at: "2026-08-18T12:00:00Z",
            }),
        )
        .unwrap();

        let error = super::open(super::OpenRequest {
            home: home.clone(),
            session: id.to_string(),
            viewer: "iterm".to_owned(),
            behavior: Some(super::OpenBehavior::NewWindow),
            background: None,
        })
        .expect_err("iTerm is macOS-only");

        assert!(error.to_string().contains("only supported on macOS"));
        assert!(
            !viewer::is_pending(&paths),
            "the marker outlived the refusal"
        );
        let phases = crate::session::timing::read(&paths);
        assert_eq!(
            phases
                .iter()
                .find(|phase| phase.phase == "open.viewer")
                .and_then(|phase| phase.outcome.as_deref()),
            Some("failed")
        );
    }
}
