use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context};

use super::{Task, Template};
use crate::graph::Capability;
use crate::packages::FileLock;
use crate::pathutil::expand_tilde;
use crate::releaseutil::{download, run, verify_checksum_str};

// Pin the bootstrap toolchain and its hashes from https://go.dev/dl/?mode=json.
// The official toolchain can download newer versions as projects need them.
const VERSION: &str = "go1.27.5";
const AMD64_SHA256: &str = "174b28eaedab04ef98bf14ee72d24122d14f66fcde618c76028b61d9f88fff91";
const ARM64_SHA256: &str = "6646f0fca41f88090aef3ebbfc2b93a80b33c329f16f8a140302809eea0ebbdb";

/// Installs Go into `~/.local/toolchains/go` and exposes its commands in
/// the Beam's user bin directory, `~/.local/bin`.
pub struct InstallToolchainGo;

impl InstallToolchainGo {
    pub(super) fn bin_dir() -> PathBuf {
        expand_tilde("~/.local/toolchains/go/bin")
    }
}

impl Task for InstallToolchainGo {
    fn id(&self) -> String {
        Self::NAME.to_string()
    }

    fn provides(&self) -> Vec<Capability> {
        vec!["go-toolchain-installed".into()]
    }

    fn run(&self) -> anyhow::Result<Option<String>> {
        install(&expand_tilde("~/.local"))
    }
}

impl Template for InstallToolchainGo {
    const NAME: &'static str = "install-toolchain-go";
}

fn install(local: &Path) -> anyhow::Result<Option<String>> {
    let toolchains = local.join("toolchains");
    let _lock = FileLock::acquire(&toolchains.join(".go.lock"))?;
    let dest = toolchains.join("go");
    let staging = toolchains.join(".go-install");
    let previous = toolchains.join(".go-previous");

    // An interruption between the two renames can leave only the old tree.
    if previous.symlink_metadata().is_ok()
        && dest.symlink_metadata().is_err_and(|err| err.kind() == ErrorKind::NotFound)
    {
        fs::rename(&previous, &dest)?;
    }
    remove_tree(&previous)?;
    remove_tree(&staging)?;

    let installed = !already_installed(&dest);
    if installed {
        let result = install_release(&staging, &dest, &previous);
        let cleanup = remove_tree(&staging);
        result?;
        cleanup?;
        remove_tree(&previous)?;
    }

    let bin = local.join("bin");
    fs::create_dir_all(&bin)?;
    let mut linked = false;
    for tool in ["go", "gofmt"] {
        let link = bin.join(tool);
        let target = dest.join("bin").join(tool);
        match symlink(target, &link) {
            Ok(()) => linked = true,
            // Preserve Go commands the user already placed in their bin.
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err).with_context(|| format!("creating {}", link.display())),
        }
    }

    Ok(if installed {
        Some(format!("installed {VERSION} to {}", dest.display()))
    } else if linked {
        Some(format!("linked Go commands in {}", bin.display()))
    } else {
        None
    })
}

fn already_installed(dest: &Path) -> bool {
    fs::read_to_string(dest.join("VERSION"))
        .is_ok_and(|version| version.lines().next() == Some(VERSION))
        && ["bin/go", "bin/gofmt"].iter().all(|tool| {
            dest.join(tool)
                .metadata()
                .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        })
}

fn install_release(staging: &Path, dest: &Path, previous: &Path) -> anyhow::Result<()> {
    let (arch, sha256) = match std::env::consts::ARCH {
        "x86_64" => ("amd64", AMD64_SHA256),
        "aarch64" => ("arm64", ARM64_SHA256),
        other => bail!("no known go release asset for architecture {other}"),
    };
    let url = format!("https://go.dev/dl/{VERSION}.linux-{arch}.tar.gz");

    fs::create_dir(staging)?;
    let archive = staging.join("go.tar.gz");
    download(&url, &archive)?;
    verify_checksum_str(&archive, sha256, "go toolchain")?;
    run(Command::new("tar").arg("-xzf").arg(archive).arg("-C").arg(staging))?;
    let extracted = staging.join("go");
    if !already_installed(&extracted) {
        bail!("archive did not contain the expected {VERSION} toolchain");
    }

    let had_previous = match fs::rename(dest, previous) {
        Ok(()) => true,
        Err(err) if err.kind() == ErrorKind::NotFound => false,
        Err(err) => return Err(err).context("moving the previous Go toolchain"),
    };
    if let Err(err) = fs::rename(extracted, dest) {
        if had_previous {
            fs::rename(previous, dest).context("restoring the previous Go toolchain")?;
        }
        return Err(err).context("moving the new Go toolchain into place");
    }
    Ok(())
}

fn remove_tree(path: &Path) -> anyhow::Result<()> {
    let result = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(err) => Err(err),
    };
    result.with_context(|| format!("removing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_install_gets_user_bin_links_without_replacing_user_commands() {
        let local = std::env::temp_dir().join(format!("beams-go-{}", uuid::Uuid::new_v4()));
        let dest = local.join("toolchains/go");
        let bin = local.join("bin");
        fs::create_dir_all(dest.join("bin")).unwrap();
        fs::create_dir_all(&bin).unwrap();
        fs::write(dest.join("VERSION"), format!("{VERSION}\ntime 2026-12-01T00:00:00Z\n")).unwrap();
        for tool in ["bin/go", "bin/gofmt"] {
            let path = dest.join(tool);
            fs::write(&path, "").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::write(bin.join("gofmt"), "user command").unwrap();

        assert!(install(&local).unwrap().is_some());
        assert_eq!(
            bin.join("go").canonicalize().unwrap(),
            dest.join("bin/go").canonicalize().unwrap()
        );
        assert_eq!(fs::read_to_string(bin.join("gofmt")).unwrap(), "user command");
        assert!(install(&local).unwrap().is_none());

        fs::remove_dir_all(local).unwrap();
    }
}
