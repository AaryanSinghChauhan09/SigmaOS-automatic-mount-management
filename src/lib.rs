#![forbid(unsafe_code)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! SigmaOS-automatic-mount-management: block-device mount automation
//! via `udisksctl` and `lsblk`.
//!
//! Enumerates mountable drives/filesystems, mounts/unmounts through
//! udisks2 (polkit-mediated, no root needed for active sessions),
//! and reports filesystem usage via findmnt/df-style parsing.
//! Binaries are env-overridable; fail-fast on backend errors.

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug)]
pub enum MountError {
    BackendNotFound(&'static str),
    BackendFailed { tool: &'static str, stderr: String },
    Parse(String),
    NotMounted(String),
}

impl fmt::Display for MountError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BackendNotFound(t) => write!(f, "{t} not found"),
            Self::BackendFailed { tool, stderr } => {
                write!(f, "{tool} failed: {}", stderr.trim())
            }
            Self::Parse(m) => write!(f, "parse error: {m}"),
            Self::NotMounted(d) => write!(f, "{d} is not mounted"),
        }
    }
}

impl std::error::Error for MountError {}

/// A block device or its mountable filesystem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockDevice {
    /// Kernel name, e.g. "sda1", "nvme0n1p2".
    pub name: String,
    /// Whole-disk parent if this is a partition (e.g. "sda").
    pub parent: Option<String>,
    /// Size in bytes.
    pub size: u64,
    /// Filesystem type ("" if unknown/none).
    pub fstype: String,
    /// Whether currently mounted.
    pub mounted: bool,
    /// Mount point if mounted.
    pub mountpoint: Option<PathBuf>,
    /// udisks2 object path suffix if resolvable, e.g. "/org/freedesktop/UDisks2/block_devices/sda1".
    pub udisks_path: Option<String>,
    /// Device model/label hints.
    pub label: Option<String>,
}

/// Mount automation backend.
pub struct MountManager {
    udisksctl: PathBuf,
    lsblk: PathBuf,
    findmnt: PathBuf,
}

impl MountManager {
    /// Env-overridable binaries: SIGMAOS_UDISKSCTL, SIGMAOS_LSBLK,
    /// SIGMAOS_FINDMNT.
    pub fn new() -> Self {
        Self {
            udisksctl: bin("SIGMAOS_UDISKSCTL", "udisksctl"),
            lsblk: bin("SIGMAOS_LSBLK", "lsblk"),
            findmnt: bin("SIGMAOS_FINDMNT", "findmnt"),
        }
    }

    fn run(&self, tool: &'static str, bin: &Path, args: &[&str]) -> Result<String, MountError> {
        let out = Command::new(bin)
            .args(args)
            .output()
            .map_err(|_| MountError::BackendNotFound(tool))?;
        if !out.status.success() {
            return Err(MountError::BackendFailed {
                tool,
                stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            });
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// List all block devices with fs/mount info:
    /// `lsblk -b -o NAME,PKNAME,SIZE,FSTYPE,MOUNTPOINTS,LABEL --json`-free
    /// approach — we use `-P` pairs output for robust parsing.
    pub fn devices(&self) -> Result<Vec<BlockDevice>, MountError> {
        // lsblk -P gives NAME="sda1" PKNAME="sda" SIZE="..." FSTYPE="ext4"
        // MOUNTPOINTS="/mnt/x" — parseable without JSON.
        let out = self.run(
            "lsblk",
            &self.lsblk,
            &[
                "-bP",
                "-o",
                "NAME,PKNAME,SIZE,FSTYPE,MOUNTPOINTS,LABEL,TYPE",
            ],
        )?;
        Ok(parse_lsblk_pairs(&out))
    }

    /// Mountable devices: partitions/disks with a filesystem, not mounted.
    pub fn mountable(&self) -> Result<Vec<BlockDevice>, MountError> {
        Ok(self
            .devices()?
            .into_iter()
            .filter(|d| {
                !d.fstype.is_empty() && d.fstype != "swap" && !d.mounted && d.mountpoint.is_none()
            })
            .collect())
    }

    /// Currently mounted filesystems under /media, /run/media, /mnt.
    pub fn mounted_removable(&self) -> Result<Vec<BlockDevice>, MountError> {
        Ok(self
            .devices()?
            .into_iter()
            .filter(|d| d.mounted && d.mountpoint.is_some())
            .collect())
    }

    /// Mount a device via udisks2: `udisksctl mount -b /dev/<name>`.
    pub fn mount(&self, device: &str) -> Result<PathBuf, MountError> {
        let dev = normalize_dev(device);
        let out = self.run("udisksctl", &self.udisksctl, &["mount", "-b", &dev])?;
        // Output: "Mounted /dev/sda1 at /run/media/user/UUID."
        parse_mount_point(&out).ok_or_else(|| {
            MountError::Parse(format!(
                "no mount point in udisksctl output: {}",
                out.trim()
            ))
        })
    }

    /// Unmount via udisks2: `udisksctl unmount -b /dev/<name>`.
    pub fn unmount(&self, device_or_mount: &str) -> Result<(), MountError> {
        let target = if device_or_mount.starts_with('/') && !device_or_mount.starts_with("/dev/") {
            // It's a mount point — resolve to device via findmnt.
            let out = self.run(
                "findmnt",
                &self.findmnt,
                &["-n", "-o", "SOURCE", device_or_mount],
            )?;
            let src = out.split_whitespace().next().unwrap_or("");
            if src.is_empty() {
                return Err(MountError::NotMounted(device_or_mount.to_string()));
            }
            src.to_string()
        } else {
            normalize_dev(device_or_mount)
        };
        self.run("udisksctl", &self.udisksctl, &["unmount", "-b", &target])
            .map(|_| ())
    }

    /// Filesystem usage for a mount point: `findmnt -o AVAIL,USE%,TARGET`.
    pub fn usage(&self, mountpoint: &str) -> Result<FilesystemUsage, MountError> {
        let out = self.run(
            "findmnt",
            &self.findmnt,
            &[
                "-n",
                "-b",
                "-o",
                "AVAIL,USE%,TARGET",
                "--target",
                mountpoint,
            ],
        )?;
        parse_usage(&out)
    }

    /// udisksctl info for a device path (JSON-ish output).
    pub fn info(&self, device: &str) -> Result<String, MountError> {
        let dev = normalize_dev(device);
        self.run("udisksctl", &self.udisksctl, &["info", "-b", &dev])
    }

    /// Smart/ATA status via udisksctl smart-simulate? Keep to
    /// `udisksctl info` — real ATA smart requires `udisksctl smart-update`.
    pub fn smart_update(&self, device: &str) -> Result<(), MountError> {
        let dev = normalize_dev(device);
        self.run("udisksctl", &self.udisksctl, &["smart-update", "-b", &dev])
            .map(|_| ())
    }
}

impl Default for MountManager {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilesystemUsage {
    pub avail_bytes: u64,
    pub use_percent: u32,
    pub target: String,
}

fn bin(env: &str, default: &str) -> PathBuf {
    std::env::var_os(env)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(default))
}

fn normalize_dev(device: &str) -> String {
    if device.starts_with("/dev/") {
        device.to_string()
    } else {
        format!("/dev/{device}")
    }
}

/// Parse `lsblk -bP` pairs output.
/// Lines look like: `NAME="sda1" PKNAME="sda" SIZE="512000000" FSTYPE="ext4" MOUNTPOINTS="/mnt/x" LABEL="data" TYPE="part"`
pub fn parse_lsblk_pairs(text: &str) -> Vec<BlockDevice> {
    let mut devs = Vec::new();
    for line in text.lines() {
        let mut name = String::new();
        let mut pkname = String::new();
        let mut size = 0u64;
        let mut fstype = String::new();
        let mut mountpoints = String::new();
        let mut label = String::new();
        let mut dtype = String::new();
        for tok in line.split_whitespace() {
            if let Some((k, v)) = tok.split_once('=') {
                let v = v.trim_matches('"');
                match k {
                    "NAME" => name = v.to_string(),
                    "PKNAME" => pkname = v.to_string(),
                    "SIZE" => size = v.parse().unwrap_or(0),
                    "FSTYPE" => fstype = v.to_string(),
                    "MOUNTPOINTS" => mountpoints = v.to_string(),
                    "LABEL" => label = v.to_string(),
                    "TYPE" => dtype = v.to_string(),
                    _ => {}
                }
            }
        }
        let _ = dtype; // TYPE column reserved for future filtering
        let mp = if mountpoints.is_empty() {
            None
        } else {
            // MOUNTPOINTS may list multiple; take first.
            Some(PathBuf::from(mountpoints.split(',').next().unwrap_or("")))
        };
        let mounted = mp.is_some();
        devs.push(BlockDevice {
            name: name.clone(),
            parent: if pkname.is_empty() {
                None
            } else {
                Some(pkname)
            },
            size,
            fstype,
            mounted,
            mountpoint: mp,
            udisks_path: Some(format!("/org/freedesktop/UDisks2/block_devices/{name}")),
            label: if label.is_empty() { None } else { Some(label) },
        });
    }
    devs
}

/// Parse "Mounted /dev/sda1 at /run/media/user/LABEL." → mountpoint.
pub fn parse_mount_point(out: &str) -> Option<PathBuf> {
    for line in out.lines() {
        if let Some(rest) = line.trim().strip_prefix("Mounted") {
            if let Some(at) = rest.rfind(" at ") {
                // udisksctl ends the line with a period.
                let mp = rest[at + 4..].trim().trim_end_matches('.');
                if !mp.is_empty() {
                    return Some(PathBuf::from(mp));
                }
            }
        }
    }
    None
}

/// Parse findmnt AVAIL/USE%/TARGET output.
pub fn parse_usage(text: &str) -> Result<FilesystemUsage, MountError> {
    let fields: Vec<&str> = text.split_whitespace().collect();
    if fields.len() < 3 {
        return Err(MountError::Parse(format!(
            "bad findmnt output: {}",
            text.trim()
        )));
    }
    let avail = fields[0]
        .parse::<u64>()
        .map_err(|_| MountError::Parse(format!("bad AVAIL in: {}", text.trim())))?;
    let pct = fields[1]
        .trim_end_matches('%')
        .parse::<u32>()
        .map_err(|_| MountError::Parse(format!("bad USE% in: {}", text.trim())))?;
    Ok(FilesystemUsage {
        avail_bytes: avail,
        use_percent: pct,
        target: fields[2..].join(" "),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_lsblk() {
        let text = "NAME=\"sda\" SIZE=\"1000204886016\" FSTYPE=\"\" MOUNTPOINTS=\"\" TYPE=\"disk\"\nNAME=\"sda1\" PKNAME=\"sda\" SIZE=\"104857600\" FSTYPE=\"vfat\" MOUNTPOINTS=\"/boot/efi\" LABEL=\"ESP\" TYPE=\"part\"\nNAME=\"sda2\" PKNAME=\"sda\" SIZE=\"999448288256\" FSTYPE=\"ext4\" MOUNTPOINTS=\"/\" TYPE=\"part\"\n";
        let devs = parse_lsblk_pairs(text);
        assert_eq!(devs.len(), 3);
        assert_eq!(devs[1].name, "sda1");
        assert_eq!(devs[1].parent.as_deref(), Some("sda"));
        assert!(devs[1].mounted);
        assert_eq!(devs[1].mountpoint.as_deref(), Some(Path::new("/boot/efi")));
        assert!(devs[2].mounted);
        assert_eq!(devs[2].fstype, "ext4");
    }

    #[test]
    fn test_parse_mount_point() {
        let out = "Mounted /dev/sdb1 at /run/media/user/USB.\n";
        assert_eq!(
            parse_mount_point(out),
            Some(PathBuf::from("/run/media/user/USB"))
        );
        assert_eq!(parse_mount_point("Error: not authorized"), None);
    }

    #[test]
    fn test_parse_usage() {
        let u = parse_usage("5368709120 45% /mnt/data\n").unwrap();
        assert_eq!(u.avail_bytes, 5368709120);
        assert_eq!(u.use_percent, 45);
        assert_eq!(u.target, "/mnt/data");
        assert!(parse_usage("garbage").is_err());
    }

    #[test]
    fn test_normalize_dev() {
        assert_eq!(normalize_dev("sda1"), "/dev/sda1");
        assert_eq!(normalize_dev("/dev/sda1"), "/dev/sda1");
    }

    #[test]
    fn test_backend_missing() {
        std::env::set_var("SIGMAOS_UDISKSCTL", "/nonexistent/udisksctl");
        std::env::set_var("SIGMAOS_LSBLK", "/nonexistent/lsblk");
        let m = MountManager::new();
        assert!(matches!(
            m.devices(),
            Err(MountError::BackendNotFound("lsblk"))
        ));
        std::env::remove_var("SIGMAOS_UDISKSCTL");
        std::env::remove_var("SIGMAOS_LSBLK");
    }
}
