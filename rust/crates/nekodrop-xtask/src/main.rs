// SPDX-License-Identifier: GPL-2.0-only
//! Build-time source patchers, release note extraction, and integration test
//! runners for NekoDrop (replaces the legacy Python scripts in `scripts/`).

mod patch_appleid;
mod patch_awdl;
mod patch_radio_c822;
mod patch_radio_rtl;
mod patch_radio_usb;
mod release_notes;
mod test_airdrop_loopback;
mod test_rust_transports;
mod util;

use std::path::PathBuf;
use std::process::ExitCode;

fn usage() {
    println!(
        "Usage: nekodrop-xtask <command> [args...]\n\
         \n\
         Patchers:\n\
           patch-appleid <third_party/WirDrop>\n\
           patch-awdl <third_party/winawdl> [--repo-root <repo>]\n\
           patch-radio-rtl <third_party/winawdl>\n\
           patch-radio-usb <third_party/winawdl>\n\
           patch-radio-c822 <third_party/winawdl>\n\
         \n\
         Release & tests:\n\
           release-notes <tag> [--changelog PATH] [--notes-out PATH] [--github-output PATH]\n\
           test-airdrop-loopback [path/to/nekodrop-airdrop.exe]\n\
           test-rust-transports [--localsend] [--desktop]"
    );
}

fn require_arg<'a>(args: &'a [String], name: &str) -> util::Result<&'a str> {
    args.first()
        .map(String::as_str)
        .ok_or_else(|| format!("missing required argument: {name}"))
}

fn dispatch(args: &[String]) -> util::Result<()> {
    let Some((cmd, rest)) = args.split_first() else {
        usage();
        return Ok(());
    };
    match cmd.as_str() {
        "-h" | "--help" | "help" => {
            usage();
            Ok(())
        }
        "patch-appleid" => {
            let dir = PathBuf::from(require_arg(rest, "<third_party/WirDrop>")?);
            patch_appleid::run(&dir)
        }
        "patch-awdl" => {
            let dir = PathBuf::from(require_arg(rest, "<third_party/winawdl>")?);
            let repo_root = if let Some(pos) = rest.iter().position(|a| a == "--repo-root") {
                PathBuf::from(
                    rest.get(pos + 1)
                        .ok_or("--repo-root requires a path argument")?,
                )
            } else {
                util::find_repo_root()?
            };
            patch_awdl::run(&dir, &repo_root)
        }
        "patch-radio-rtl" => {
            let dir = PathBuf::from(require_arg(rest, "<third_party/winawdl>")?);
            patch_radio_rtl::run(&dir)
        }
        "patch-radio-usb" => {
            let dir = PathBuf::from(require_arg(rest, "<third_party/winawdl>")?);
            patch_radio_usb::run(&dir)
        }
        "patch-radio-c822" => {
            let dir = PathBuf::from(require_arg(rest, "<third_party/winawdl>")?);
            patch_radio_c822::run(&dir)
        }
        "release-notes" => release_notes::run(rest),
        "test-airdrop-loopback" => test_airdrop_loopback::run(rest),
        "test-rust-transports" => test_rust_transports::run(rest),
        other => Err(format!("unknown nekodrop-xtask command: {other}")),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match dispatch(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("nekodrop-xtask error: {e}");
            ExitCode::FAILURE
        }
    }
}
