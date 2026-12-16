//! Inventory, quiesce and remove one Latch home and its verified CLI payload.

#[cfg(target_os = "macos")]
mod desktop;
mod files;
mod inventory;
mod payload;
mod remote;
mod sessions;

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use clap::Args;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::session::{
    lifecycle::{self, OWNER_LEASE, REMOVAL_REQUEST},
    paths::LatchHome,
};

pub(crate) use payload::{stage_receipt, RECEIPT};

/// Flags shared by the standalone CLI and Desktop's CLI handoff.
#[derive(Args, Clone, Copy, Default)]
pub struct Options {
    /// Inventory only, without contacting the control plane or changing anything.
    #[arg(long)]
    pub dry_run: bool,
    /// Keep nonsecret settings and history. Still remove credentials and revoke the host.
    #[arg(long)]
    pub keep_data: bool,
    /// Print the versioned uninstall result as JSON.
    #[arg(long)]
    pub json: bool,
    /// Explicitly allow stopping running sessions in the selected Latch home.
    #[arg(long)]
    pub stop_sessions: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Report {
    version: u8,
    operation: String,
    dry_run: bool,
    keep_data: bool,
    status: String,
    local_status: String,
    remote_status: String,
    host: Option<remote::Host>,
    steps: Vec<Step>,
    #[serde(skip)]
    previously_inventoried: bool,
}

#[derive(Deserialize, Serialize)]
struct Step {
    id: String,
    scope: String,
    status: String,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    recovery: Option<String>,
}

impl Report {
    fn new(options: Options) -> Self {
        Self {
            version: 1,
            operation: "uninstall".into(),
            dry_run: options.dry_run,
            keep_data: options.keep_data,
            status: "complete".into(),
            local_status: "complete".into(),
            remote_status: "not_applicable".into(),
            host: None,
            steps: Vec::new(),
            previously_inventoried: false,
        }
    }

    fn local(&mut self, id: &str, status: &str, message: &str) {
        self.local_path_or_empty(id, status, message, None);
    }

    fn local_path(&mut self, id: &str, status: &str, message: &str, path: &Path) {
        self.local_path_or_empty(id, status, message, Some(path.to_owned()));
    }

    fn local_path_or_empty(
        &mut self,
        id: &str,
        status: &str,
        message: &str,
        path: Option<PathBuf>,
    ) {
        self.steps.push(Step {
            id: id.into(),
            scope: "local".into(),
            status: status.into(),
            message: message.into(),
            path: path.map(|path| {
                path.to_str()
                    .map_or_else(|| format!("{path:?}"), str::to_owned)
            }),
            recovery: None,
        });
    }

    fn remote(&mut self, id: &str, status: &str, message: &str, recovery: Option<String>) {
        self.steps.push(Step {
            id: id.into(),
            scope: "remote".into(),
            status: status.into(),
            message: message.into(),
            path: None,
            recovery,
        });
    }

    fn local_failed(&self) -> bool {
        self.steps
            .iter()
            .any(|step| step.scope == "local" && step.status == "failed")
    }

    fn finish(&mut self) -> i32 {
        if self.status == "refused" {
            self.local_status = "unverified".into();
            self.remote_status = "unverified".into();
            return if self.dry_run && self.local_failed() {
                1
            } else {
                2
            };
        }
        let remote_has = |status| {
            self.steps
                .iter()
                .any(|step| step.scope == "remote" && step.status == status)
        };
        self.remote_status = if remote_has("failed") {
            "partial"
        } else if remote_has("unverified") {
            "unverified"
        } else if remote_has("removed") {
            "complete"
        } else {
            "not_applicable"
        }
        .into();
        self.local_status = if self.local_failed() {
            "partial"
        } else {
            "complete"
        }
        .into();
        if self.local_status == "partial" || self.remote_status == "partial" {
            self.status = "partial".into();
            1
        } else {
            self.status = "complete".into();
            0
        }
    }

    fn refuse(&mut self, id: &str, message: &str) {
        self.status = "refused".into();
        self.local(id, "failed", message);
    }
}

/// Runs uninstall and emits one machine-readable object or its human equivalent.
pub fn run(options: Options) -> Result<i32> {
    let mut report = Report::new(options);
    if let Err(error) = execute(options, &mut report) {
        report.local("uninstall", "failed", &error.to_string());
    }
    let code = report.finish();
    let mut output = io::stdout().lock();
    if options.json {
        serde_json::to_writer_pretty(&mut output, &report)?;
        writeln!(output)?;
    } else {
        writeln!(
            output,
            "Latch uninstall{} {} (local {}, remote {})",
            if options.dry_run { " dry run" } else { "" },
            report.status,
            report.local_status,
            report.remote_status
        )?;
        if let Some(host) = &report.host {
            writeln!(
                output,
                "Host {} at {}",
                host.device_id, host.control_plane_origin
            )?;
        }
        for step in &report.steps {
            write!(output, "[{}] {}", step.status, step.message)?;
            if let Some(path) = &step.path {
                write!(output, " {path}")?;
            }
            writeln!(output)?;
            if let Some(recovery) = &step.recovery {
                writeln!(output, "  {recovery}")?;
            }
        }
    }
    Ok(code)
}

fn execute(options: Options, report: &mut Report) -> Result<()> {
    let home = LatchHome::from_env()?;
    let root = home.root();
    let user_home = PathBuf::from(std::env::var_os("HOME").context("HOME is unset")?);
    let executable = std::env::current_exe()?.canonicalize()?;
    let default_home = user_home.join(".latch");
    if root == user_home
        || user_home.starts_with(root)
        || executable.starts_with(root)
        || root
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
        || root.ancestors().any(|part| {
            part.file_name().is_some_and(|name| {
                [".git", ".latch-attachments", ".codex", ".claude"]
                    .iter()
                    .any(|entry| name == *entry)
            })
        })
    {
        report.refuse("state.root", "The selected Latch home overlaps the login home, executable, repository metadata or agent data.");
        return Ok(());
    }
    let result_file = ResultFile::new(&user_home, root)?;
    let previous = result_file.read()?;
    report.previously_inventoried = previous.is_some();
    let mut inventory = match inventory::Inventory::load(root, options.keep_data, report) {
        Ok(inventory) => inventory,
        Err(error) => {
            report.refuse("state.root", &error.to_string());
            return Ok(());
        }
    };
    let active = match sessions::discover(root, &inventory) {
        Ok(sessions) => sessions,
        Err(error) => {
            report.refuse("sessions.inventory", &error.to_string());
            return Ok(());
        }
    };
    if default_home != root && files::metadata(&default_home)?.is_some() {
        report.local_path(
            "state.other_home",
            "retained",
            "Other Latch home detected.",
            &default_home,
        );
    }
    let payload = payload::Payload::load(&executable, report)?;
    if options.dry_run {
        report.remote(
            "host.revoke",
            "unverified",
            "Dry run does not contact the control plane or open the Keychain.",
            None,
        );
        report.host = remote::preview_host(root, &inventory)
            .or_else(|| previous.as_ref().and_then(|report| report.host.clone()));
        for session in active {
            report.local(
                "session.inventory",
                "unverified",
                &format!(
                    "Session {} is {}.",
                    session.id,
                    if session.running { "running" } else { "exited" }
                ),
            );
        }
        for entry in &inventory.entries {
            report.local_path(
                "state.plan",
                if entry.remove {
                    "unverified"
                } else {
                    "retained"
                },
                if entry.remove {
                    "Would remove this entry after safety checks."
                } else {
                    "Keep-data preserves this entry."
                },
                &entry.path,
            );
        }
        if let Some(payload) = &payload {
            for path in payload.paths() {
                report.local_path(
                    "payload.plan",
                    "unverified",
                    "Would remove the receipt-verified file.",
                    path,
                );
            }
        }
        return Ok(());
    }

    if refuse_live(&active, options, report) || !desktop_quiescent(root, report) {
        return Ok(());
    }
    // Read-only flock acquisition. Services do not receive a stop request
    // until the second inventory and the durable recovery checkpoint succeed.
    let _gate = if let Some(expected) = &inventory.root {
        match lifecycle::directory_lock(root, libc::LOCK_EX) {
            Ok(gate) if files::same(expected, &gate.metadata()?) => Some(gate),
            _ => {
                report.refuse("state.busy", "The Latch home is busy or changed during inventory. Wait for in-flight creates and retry.");
                return Ok(());
            }
        }
    } else {
        None
    };
    drop(active);
    let active = match sessions::discover(root, &inventory) {
        Ok(sessions) => sessions,
        Err(error) => {
            report.refuse("sessions.recheck", &error.to_string());
            return Ok(());
        }
    };
    if refuse_live(&active, options, report) {
        return Ok(());
    }
    match probe_lock(root, "create.lock") {
        Ok(true) => {}
        _ => {
            report.refuse(
                "state.create",
                "Another creator owns this Latch home. Retry after it finishes.",
            );
            return Ok(());
        }
    }
    if _gate.is_none() && files::metadata(root)?.is_some() {
        report.refuse(
            "state.race",
            "The Latch home appeared during inventory. Retry with a fresh inventory.",
        );
        return Ok(());
    }

    let recovery_lock = result_file.reserve()?;
    let previous = result_file.read()?;
    let mut credentials = remote::Credentials::load(
        root,
        &inventory,
        default_home == root,
        previous.as_ref().and_then(|report| report.host.as_ref()),
        report,
    );
    if previous
        .as_ref()
        .and_then(|report| report.host.as_ref())
        .zip(credentials.host())
        .is_some_and(|(previous, current)| previous != current)
    {
        report.refuse("recovery.previous_host", "The saved result belongs to a different enrollment. Archive the prior result before uninstalling this enrollment.");
        return Ok(());
    }
    report.host = credentials
        .host()
        .cloned()
        .or_else(|| previous.as_ref()?.host.clone());
    if let Some(host) = report.host.clone() {
        if previous
            .as_ref()
            .is_some_and(|report| report.remote_status == "complete")
            && credentials.host().is_none()
        {
            report.remote(
                "recovery.checkpoint",
                "removed",
                "The saved result confirms host revocation.",
                None,
            );
        } else {
            report.remote(
                "recovery.checkpoint",
                "unverified",
                "Host revocation has not been confirmed in this invocation.",
                Some(host.recovery()),
            );
        }
    } else if credentials.issue.is_some() {
        report.remote(
            "recovery.checkpoint",
            "failed",
            "Remote identity may need to be recovered from deployment enrollment records.",
            None,
        );
    }
    result_file.save_checkpoint(report)?;
    report.steps.retain(|step| step.id != "recovery.checkpoint");
    report.local_path(
        "recovery.result",
        "retained",
        "Private uninstall result and recovery details.",
        &result_file.path,
    );

    let _request = if inventory.root.is_some() {
        let request = result_request(root)?;
        if let Err(error) = wait_for_owners(root) {
            report.local("owners.quiesce", "failed", &error.to_string());
            report.remote(
                "host.revoke",
                "unverified",
                "Cleanup stopped before revocation.",
                report.host.as_ref().map(remote::Host::recovery),
            );
            return result_file.save_finished(report);
        }
        report.local(
            "owners.quiesce",
            "removed",
            "Selected home's service owners are quiescent.",
        );
        Some(request)
    } else {
        None
    };

    for session in active {
        let id = session.id.clone();
        if let Err(error) = session.close(options.stop_sessions) {
            report.local(&format!("session.{id}"), "failed", &error.to_string());
            report.remote(
                "host.revoke",
                "unverified",
                "Cleanup stopped before revocation.",
                report.host.as_ref().map(remote::Host::recovery),
            );
            return result_file.save_finished(report);
        }
        report.local(
            &format!("session.{id}"),
            "removed",
            "Verified latchd session owner and socket are absent.",
        );
    }
    // Capture shutdown-time files and check for a concurrently published
    // session before revoking anything. The creation gate still belongs to us.
    let mut refreshed = Report::new(options);
    refreshed.previously_inventoried = true;
    let latest = inventory::Inventory::load(root, options.keep_data, &mut refreshed)?;
    for relative in [
        "remote-access/identity.json",
        "remote-access/host-credentials.json",
    ] {
        let path = root.join(relative);
        let identical = match (inventory.file(&path), latest.file(&path)) {
            (Some(before), Some(after)) => files::same(before, after),
            (None, None) => true,
            _ => false,
        };
        if !identical {
            report.local(
                "state.credentials",
                "failed",
                "Enrollment state changed while services shut down. Retry with a fresh inventory.",
            );
            report.remote(
                "host.revoke",
                "unverified",
                "Cleanup stopped before revocation.",
                report.host.as_ref().map(remote::Host::recovery),
            );
            return result_file.save_finished(report);
        }
    }
    inventory = latest;
    report
        .steps
        .retain(|step| !matches!(step.id.as_str(), "state.unknown" | "state.ownership"));
    report.steps.extend(refreshed.steps);
    let remaining = sessions::discover(root, &inventory)?;
    if remaining.iter().any(|session| session.running) || !desktop_quiescent(root, report) {
        report.status = "partial".into();
        report.local(
            "owners.recheck",
            "failed",
            "A session or Desktop owner appeared during cleanup. Retry after it exits.",
        );
        report.remote(
            "host.revoke",
            "unverified",
            "Cleanup stopped before revocation.",
            report.host.as_ref().map(remote::Host::recovery),
        );
        return result_file.save_finished(report);
    }

    if credentials.host().is_some() || credentials.issue.is_some() {
        credentials.revoke(report);
    } else if let Some(previous) = &previous {
        match previous.remote_status.as_str() {
            "complete" => report.remote(
                "host.revoke",
                "removed",
                "The saved result confirms host revocation.",
                None,
            ),
            "partial" | "unverified" => report.remote(
                "host.revoke",
                "failed",
                "A prior attempt left remote revocation unconfirmed.",
                report.host.as_ref().map(remote::Host::recovery),
            ),
            _ => {}
        }
    }
    if !report.steps.iter().any(|step| step.scope == "remote") {
        report.remote(
            "host.revoke",
            "not_applicable",
            "No control-plane enrollment was found for this home.",
            None,
        );
    }
    // Save the remote outcome before destroying credentials or identifiers.
    result_file.save_checkpoint(report)?;
    if !desktop_quiescent(root, report) {
        report.status = "partial".into();
        return result_file.save_finished(report);
    }
    credentials.remove_keychain(report);
    for entry in inventory.entries.iter().filter(|entry| entry.path != root) {
        if entry.path == root.join("remote-access/identity.json") {
            if credentials.protect_identity {
                report.local_path(
                    "state.identity",
                    "retained",
                    "Kept identity evidence for a credential retry.",
                    &entry.path,
                );
                continue;
            }
            if options.keep_data {
                retire_identity(entry, report);
                continue;
            }
        }
        remove_state(entry, report);
    }
    if let Some(payload) = payload {
        // Any partial or interrupted executable removal has a durable result
        // and can use a newly installed, verified CLI for local retry.
        result_file.save_checkpoint(report)?;
        payload.remove(&executable, report);
    }
    if let Some(entry) = inventory.entries.last().filter(|entry| entry.path == root) {
        remove_state(entry, report);
    }
    result_file.save_finished(report)?;
    drop(recovery_lock);
    Ok(())
}

fn refuse_live(sessions: &[sessions::Session], options: Options, report: &mut Report) -> bool {
    let running = sessions
        .iter()
        .filter(|session| session.running)
        .map(|session| session.id.as_str())
        .collect::<Vec<_>>();
    if options.stop_sessions
        && crate::cli::create::enclosing_session_id()
            .is_some_and(|id| running.contains(&id.as_str()))
    {
        report.refuse(
            "sessions.enclosing",
            "Run uninstall from a terminal outside the session being stopped.",
        );
        return true;
    }
    if !running.is_empty() && !options.stop_sessions {
        report.refuse("sessions.running", &format!(
            "Running sessions: {}. Leave them running, or explicitly authorize stopping them with --stop-sessions.", running.join(", ")
        ));
        return true;
    }
    false
}

fn desktop_quiescent(root: &Path, report: &mut Report) -> bool {
    #[cfg(target_os = "macos")]
    match desktop::is_running(root) {
        Ok(false) => {}
        Ok(true) => {
            report.refuse("owners.desktop", "Quit Latch Desktop for the selected home to disable helper supervision, then retry uninstall.");
            return false;
        }
        Err(_) => {
            report.refuse(
                "owners.desktop",
                "Could not verify that Latch Desktop is quiescent for the selected home.",
            );
            return false;
        }
    }
    let _ = (root, report);
    true
}

fn probe_lock(root: &Path, relative: &str) -> Result<bool> {
    let path = root.join(relative);
    let Some(meta) = files::metadata(&path)? else {
        return Ok(true);
    };
    let dir = files::directory(path.parent().context("missing lock parent")?)?;
    if !files::owned(&dir.metadata()?, true) || !files::owned(&meta, false) || !meta.is_file() {
        bail!("an owner lock is unsafe: {relative}");
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !files::same(&meta, &file.metadata()?) {
        bail!("an owner lock changed: {relative}");
    }
    match lifecycle::try_lock(&file, libc::LOCK_EX) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn result_request(root: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(root.join(REMOVAL_REQUEST))?;
    let meta = file.metadata()?;
    if !meta.is_file() || !files::owned(&meta, true) {
        bail!("unsafe uninstall request lock");
    }
    lifecycle::try_lock(&file, libc::LOCK_EX)?;
    Ok(file)
}

fn wait_for_owners(root: &Path) -> Result<()> {
    let locks = [
        OWNER_LEASE,
        crate::session::paths::GATEWAY_LOCK,
        "remote-access/runtime/remote-link-gateway-owner.lock",
        "remote-access/runtime/attention-forwarder.lock",
    ];
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let mut busy = None;
        for lock in locks {
            if !probe_lock(root, lock)? {
                busy = Some(lock);
                break;
            }
        }
        match busy {
            None => return Ok(()),
            Some(lock) if Instant::now() >= deadline => {
                bail!("A service still owns {lock}. Stop the selected home's gateway, helper or watchdog and retry.");
            }
            Some(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

fn remove_state(entry: &inventory::Entry, report: &mut Report) {
    if !entry.remove {
        report.local_path(
            "state.data",
            "retained",
            "Kept nonsecret Latch data.",
            &entry.path,
        );
        return;
    }
    let result = (|| -> Result<bool> {
        if entry.metadata.is_dir() {
            if files::metadata(&entry.path)?.is_none() {
                return Ok(true);
            }
            if !files::same(&entry.metadata, &files::directory(&entry.path)?.metadata()?) {
                bail!("directory changed since inventory");
            }
            if fs::read_dir(&entry.path)?.next().transpose()?.is_some() {
                return Ok(false);
            }
        }
        files::remove(&entry.path, &entry.metadata, &entry.parent)?;
        Ok(true)
    })();
    match result {
        Ok(true) => report.local_path(
            "state.remove",
            "removed",
            "Verified Latch entry is absent.",
            &entry.path,
        ),
        Ok(false) => report.local_path(
            "state.directory",
            "retained",
            "Directory still contains retained or failed entries.",
            &entry.path,
        ),
        Err(error) => report.local_path("state.remove", "failed", &error.to_string(), &entry.path),
    }
}

fn retire_identity(entry: &inventory::Entry, report: &mut Report) {
    use zeroize::Zeroizing;
    let result = (|| -> Result<()> {
        let bytes = Zeroizing::new(files::read(&entry.path, &entry.metadata, 8192)?);
        #[derive(Serialize, Deserialize)]
        struct PublicIdentity {
            device_id: String,
            public_key: String,
            #[serde(default = "first_generation")]
            key_generation: u64,
        }
        fn first_generation() -> u64 {
            1
        }
        let public: PublicIdentity = serde_json::from_slice(&bytes)?;
        if public.device_id.len() != 32 || !public.device_id.bytes().all(|c| c.is_ascii_hexdigit())
        {
            bail!("invalid local identity account");
        }
        let archive = entry
            .path
            .with_file_name(format!("retired-identity-{}.json", public.device_id));
        files::write_private(&archive, &entry.parent, &serde_json::to_vec(&public)?)?;
        files::remove(&entry.path, &entry.metadata, &entry.parent)
    })();
    match result {
        Ok(()) => report.local_path("state.identity", "removed", "Retired the active identity and archived its public metadata for keep-data.", &entry.path),
        Err(_) => report.local_path("state.identity", "failed", "Could not archive and retire the identity. Retry while the identity file remains available.", &entry.path),
    }
}

struct ResultFile {
    path: PathBuf,
    lock: PathBuf,
}

impl ResultFile {
    fn new(user_home: &Path, root: &Path) -> Result<Self> {
        files::directory(user_home)?;
        let directory = user_home.join(".latch-uninstall");
        if root.starts_with(&directory) || directory.starts_with(root) {
            bail!("The uninstall result directory overlaps the selected state root.");
        }
        let hash = crate::hex::encode(&Sha256::digest(root.as_os_str().as_encoded_bytes()));
        Ok(Self {
            path: directory.join(format!("{hash}.json")),
            lock: directory.join(format!("{hash}.lock")),
        })
    }

    fn check(&self) -> Result<bool> {
        let path = self.path.parent().unwrap();
        let Some(meta) = files::metadata(path)? else {
            return Ok(false);
        };
        if !meta.is_dir()
            || !files::owned(&meta, true)
            || !files::same(&meta, &files::directory(path)?.metadata()?)
        {
            bail!("The uninstall result directory is unsafe.");
        }
        Ok(true)
    }

    fn read(&self) -> Result<Option<Report>> {
        if !self.check()? {
            return Ok(None);
        }
        let Some(meta) = files::metadata(&self.path)? else {
            return Ok(None);
        };
        if !meta.is_file() || !files::owned(&meta, true) {
            bail!("The existing uninstall result is unsafe.");
        }
        let report: Report =
            serde_json::from_slice(&files::read(&self.path, &meta, 16 * 1024 * 1024)?)?;
        if report.version != 1 || report.operation != "uninstall" || report.dry_run {
            bail!("The existing uninstall result has an unexpected format.");
        }
        Ok(Some(report))
    }

    fn reserve(&self) -> Result<File> {
        if !self.check()? {
            let path = self.path.parent().unwrap();
            if let Err(error) = fs::DirBuilder::new().mode(0o700).create(path) {
                if error.kind() != std::io::ErrorKind::AlreadyExists {
                    return Err(error.into());
                }
            }
        }
        if !self.check()? {
            bail!("The uninstall result directory vanished.");
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&self.lock)?;
        let meta = file.metadata()?;
        if !meta.is_file() || !files::owned(&meta, true) {
            bail!("The uninstall result lock is unsafe.");
        }
        lifecycle::try_lock(&file, libc::LOCK_EX)?;
        Ok(file)
    }

    fn save(&self, report: &Report) -> Result<()> {
        if !self.check()? {
            bail!("The uninstall result directory vanished.");
        }
        let parent = files::directory(self.path.parent().unwrap())?.metadata()?;
        files::write_private(&self.path, &parent, &serde_json::to_vec_pretty(report)?)
            .context("could not preserve the private uninstall result")
    }

    fn save_checkpoint(&self, report: &mut Report) -> Result<()> {
        report.finish();
        report.status = "partial".into();
        if !report.local_failed() {
            report.local_status = "unverified".into();
        }
        self.save(report)
    }

    fn save_finished(&self, report: &mut Report) -> Result<()> {
        report.finish();
        self.save(report)
    }
}

#[cfg(target_os = "macos")]
fn login_home() -> Option<PathBuf> {
    use std::{ffi::CStr, os::unix::ffi::OsStrExt};
    let mut account = std::mem::MaybeUninit::uninit();
    let mut result = std::ptr::null_mut();
    let mut buffer = vec![0_u8; 64 * 1024];
    // SAFETY: all pointers are valid for the duration of the call; the
    // directory pointer returned on success refers to the supplied buffer.
    unsafe {
        let code = libc::getpwuid_r(
            files::uid(),
            account.as_mut_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut result,
        );
        if code != 0 || result.is_null() || (*result).pw_dir.is_null() {
            return None;
        }
        Some(PathBuf::from(std::ffi::OsStr::from_bytes(
            CStr::from_ptr((*result).pw_dir).to_bytes(),
        )))
    }
}

#[cfg(not(target_os = "macos"))]
fn login_home() -> Option<PathBuf> {
    None
}

fn using_login_home() -> bool {
    login_home().is_some_and(|home| {
        std::env::var_os("HOME").is_some_and(|configured| Path::new(&configured) == home)
    })
}
