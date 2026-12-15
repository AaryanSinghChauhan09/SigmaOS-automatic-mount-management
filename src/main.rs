#![forbid(unsafe_code)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! sigmaos-mountd — manage block-device mounts via udisks2/lsblk.
//!
//! usage: sigmaos-mountd <command>
//!   devices                 all block devices
//!   mountable               unmounted filesystems
//!   mounted                 mounted devices
//!   mount <dev>             mount via udisksctl
//!   unmount <dev|mountpoint>
//!   usage <mountpoint>      space usage
//!   info <dev>              udisksctl info
//!   smart-update <dev>      refresh SMART data

use std::process::ExitCode;

use automatic_mount_management::MountManager;

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("sigmaos-mountd: {msg}");
    ExitCode::FAILURE
}

const USAGE: &str = "usage: sigmaos-mountd <command>\n\
         \n\
         commands:\n\
         \x20 devices | mountable | mounted\n\
         \x20 mount <dev>\n\
         \x20 unmount <dev|mountpoint>\n\
         \x20 usage <mountpoint>\n\
         \x20 info <dev>\n\
         \x20 smart-update <dev>";

fn usage() -> ! {
    eprintln!("{USAGE}");
    std::process::exit(2);
}

fn help() -> ! {
    println!("{USAGE}");
    std::process::exit(0);
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        help();
    }
    let mgr = MountManager::new();
    let Some(cmd) = args.first().map(String::as_str) else {
        usage()
    };
    let rest = &args[1..];

    match cmd {
        "devices" | "mountable" | "mounted" => {
            let res = match cmd {
                "devices" => mgr.devices(),
                "mountable" => mgr.mountable(),
                _ => mgr.mounted_removable(),
            };
            match res {
                Ok(devs) => {
                    for d in &devs {
                        println!(
                            "{}\t{}\t{}\t{}\t{}",
                            d.name,
                            d.fstype,
                            d.size,
                            if d.mounted { "mounted" } else { "-" },
                            d.mountpoint
                                .as_ref()
                                .map(|p| p.display().to_string())
                                .unwrap_or_default()
                        );
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        "mount" => match rest.first() {
            Some(dev) => match mgr.mount(dev) {
                Ok(mp) => {
                    println!("mounted at {}", mp.display());
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            },
            None => usage(),
        },
        "unmount" => match rest.first() {
            Some(t) => match mgr.unmount(t) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => fail(e),
            },
            None => usage(),
        },
        "usage" => match rest.first() {
            Some(mp) => match mgr.usage(mp) {
                Ok(u) => {
                    println!("target: {}", u.target);
                    println!("avail: {} bytes", u.avail_bytes);
                    println!("used: {}%", u.use_percent);
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            },
            None => usage(),
        },
        "info" => match rest.first() {
            Some(dev) => match mgr.info(dev) {
                Ok(t) => {
                    print!("{t}");
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            },
            None => usage(),
        },
        "smart-update" => match rest.first() {
            Some(dev) => match mgr.smart_update(dev) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => fail(e),
            },
            None => usage(),
        },
        _ => usage(),
    }
}
