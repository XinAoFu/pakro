#![allow(unknown_lints)]
#![deny(dead_code_pub_in_binary, unreachable_pub)]

use eyre::Result;
use std::env;

#[path = "lockfile_rollout.rs"]
mod lockfile_rollout;

fn main() -> Result<()> {
    let release = (
        env!("CARGO_PKG_VERSION_MAJOR").parse::<u32>()?,
        env!("CARGO_PKG_VERSION_MINOR").parse::<u32>()?,
    );
    lockfile_rollout::check_release(release.0, release.1);
    cfg_aliases::cfg_aliases! {
        macos: { target_os = "macos" },
        linux: { target_os = "linux" },
    }
    built::write_built_file()?;
    link_without_pie();
    Ok(())
}

fn link_without_pie() {
    println!("cargo:rerun-if-env-changed=PAKRO_NO_PIE");
    let linux_gnu = env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux")
        && env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu");
    if linux_gnu && env::var("PAKRO_NO_PIE").as_deref() == Ok("1") {
        println!("cargo:rustc-link-arg-bins=-no-pie");
    }
}
