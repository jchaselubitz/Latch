use std::collections::BTreeMap;
use std::fs::{Metadata, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use super::{files, Report};
use crate::cli::update::sha256::hex_of_file;

pub(crate) const RECEIPT: &str = ".latch-install-receipt.json";
const MEMBERS: [&str; 3] = ["latch-remote", "latchd", "latch"];

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Receipt {
    format_version: u32,
    directory: PathBuf,
    entry: String,
    sha256: BTreeMap<String, String>,
}

pub(crate) fn stage_receipt(unpacked: &Path, target: &Path, receipt_path: &Path) -> Result<()> {
    let entry = target
        .file_name()
        .and_then(|name| name.to_str())
        .context("invalid installed CLI name")?;
    if MEMBERS[..2].contains(&entry) || entry == RECEIPT {
        bail!("CLI name collides with an installed payload member");
    }
    let mut sha256 = BTreeMap::new();
    for member in MEMBERS {
        let installed = if member == "latch" { entry } else { member };
        sha256.insert(installed.to_owned(), hex_of_file(&unpacked.join(member))?);
    }
    let receipt = Receipt {
        format_version: 1,
        directory: target
            .parent()
            .context("missing installation directory")?
            .to_owned(),
        entry: entry.to_owned(),
        sha256,
    };
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(receipt_path)?;
    file.write_all(&serde_json::to_vec_pretty(&receipt)?)?;
    file.sync_all()?;
    Ok(())
}

pub(super) struct Payload {
    parent: Metadata,
    receipt: (PathBuf, Metadata),
    entries: Vec<(PathBuf, Metadata, String)>,
    incomplete: bool,
}

impl Payload {
    pub fn load(executable: &Path, report: &mut Report) -> Result<Option<Self>> {
        let parent = executable
            .parent()
            .context("missing installation directory")?;
        let name = executable
            .file_name()
            .and_then(|name| name.to_str())
            .context("invalid executable filename")?;
        let paths = ["latch-remote", "latchd", name].map(|member| parent.join(member));
        let managed = crate::cli::update::refuse_managed_location(executable).err();
        let package_paths = [
            "/usr/bin",
            "/bin",
            "/usr/sbin",
            "/sbin",
            "/opt/homebrew/bin",
            "/opt/local",
            "/nix/store",
        ];
        let reason = if managed.is_some()
            || package_paths
                .iter()
                .any(|prefix| parent.starts_with(prefix))
        {
            Some(
                if parent.starts_with("/opt/homebrew") || parent.starts_with("/usr/local/Cellar") {
                    "Managed installation. Use Homebrew to remove its payload."
                } else if parent.starts_with("/nix/store") {
                    "Managed installation. Use Nix to remove its payload."
                } else {
                    "System or app installation. Use its installer or package manager to remove the payload."
                },
            )
        } else {
            None
        };
        let parent_meta = files::directory(parent)?.metadata()?;
        let receipt_path = parent.join(RECEIPT);
        let receipt_meta = files::metadata(&receipt_path)?;
        let validated = if reason.is_none() && files::owned(&parent_meta, false) {
            receipt_meta
                .as_ref()
                .filter(|meta| files::owned(meta, true) && meta.is_file())
                .and_then(|meta| files::read(&receipt_path, meta, 8192).ok())
                .and_then(|bytes| serde_json::from_slice::<Receipt>(&bytes).ok())
                .filter(|receipt| {
                    receipt.format_version == 1
                        && receipt.directory == parent
                        && receipt.entry == name
                        && receipt.sha256.len() == 3
                        && !MEMBERS[..2].contains(&name)
                        && [name, MEMBERS[0], MEMBERS[1]]
                            .iter()
                            .all(|member| receipt.sha256.contains_key(*member))
                })
        } else {
            None
        };
        let (Some(receipt), Some(receipt_meta)) = (validated, receipt_meta) else {
            for path in &paths {
                if files::metadata(path)?.is_some() {
                    report.local_path("payload.unproven", "retained", reason.unwrap_or(
                        "No matching installer or updater receipt. Use the original installation method to remove this file."
                    ), path);
                }
            }
            return Ok(None);
        };
        let mut payload = Self {
            parent: parent_meta,
            receipt: (receipt_path, receipt_meta),
            entries: Vec::new(),
            incomplete: false,
        };
        for path in paths {
            let hash = &receipt.sha256[path.file_name().and_then(|name| name.to_str()).unwrap()];
            if let Some(meta) = files::metadata(&path)? {
                if meta.is_file() && files::owned(&meta, false) && matches_hash(&path, &meta, hash)
                {
                    payload.entries.push((path, meta, hash.clone()));
                } else {
                    payload.incomplete = true;
                    report.local_path(
                        "payload.changed",
                        "failed",
                        "Entry no longer matches the install receipt. Preserved for a safe retry.",
                        &path,
                    );
                }
            } else {
                report.local_path(
                    "payload.absent",
                    "not_applicable",
                    "Previously installed member is already absent.",
                    &path,
                );
            }
        }
        Ok(Some(payload))
    }

    pub fn paths(&self) -> impl Iterator<Item = &Path> {
        self.entries.iter().map(|(path, _, _)| path.as_path())
    }

    pub fn remove(&self, executable: &Path, report: &mut Report) {
        let mut failed = self.incomplete || report.local_failed();
        for (path, meta, hash) in &self.entries {
            if path == executable && failed {
                report.local_path(
                    "payload.cli",
                    "retained",
                    "Kept the CLI to retry incomplete local cleanup.",
                    path,
                );
                continue;
            }
            let result = if matches_hash(path, meta, hash) {
                files::remove(path, meta, &self.parent)
            } else {
                bail_changed()
            };
            match result {
                Ok(()) => report.local_path(
                    "payload.member",
                    "removed",
                    "Removed the verified payload member.",
                    path,
                ),
                Err(error) => {
                    failed = true;
                    report.local_path("payload.member", "failed", &error.to_string(), path);
                }
            }
        }
        if failed {
            report.local_path(
                "payload.receipt",
                "retained",
                "Kept the receipt for local retry.",
                &self.receipt.0,
            );
        } else if let Err(error) = files::remove(&self.receipt.0, &self.receipt.1, &self.parent) {
            report.local_path(
                "payload.receipt",
                "failed",
                &format!("{error}. Reinstall a verified copy to retry local cleanup."),
                &self.receipt.0,
            );
        } else {
            report.local_path(
                "payload.receipt",
                "removed",
                "Removed the payload receipt.",
                &self.receipt.0,
            );
        }
    }
}

fn bail_changed() -> Result<()> {
    bail!("payload identity or contents changed since inventory")
}

fn matches_hash(path: &Path, meta: &Metadata, hash: &str) -> bool {
    use sha2::{Digest, Sha256};
    let read = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path);
    let Ok(mut file) = read else { return false };
    if !file
        .metadata()
        .is_ok_and(|opened| files::same(meta, &opened))
    {
        return false;
    }
    let mut digest = Sha256::new();
    if std::io::copy(&mut file, &mut digest).is_err() {
        return false;
    }
    crate::hex::encode(&digest.finalize()) == hash
}
