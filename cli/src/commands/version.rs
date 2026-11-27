use crate::build_time::BUILD_TIME;
use crate::platform::{ARCH, OS};
use crate::ui::style;
use crate::version::VERSION;
use eyre::Result;

/// Display the version of pakro
///
/// Displays the version, os, architecture, and the date of the build.
#[derive(Debug, usage_rs::Args)]
#[usage(
    verbatim_doc_comment,
    visible_alias = "v",
    example(
        r###"pakro version
pakro --version
pakro -v
pakro -V"###
    )
)]
pub(crate) struct Version {
    /// Print the version information in JSON format
    #[usage(short = 'J', long)]
    json: bool,
}

impl Version {
    pub(crate) async fn run(self) -> Result<()> {
        if self.json {
            self.json()?;
        } else {
            show_version()?;
        }
        Ok(())
    }

    fn json(&self) -> Result<()> {
        let json = serde_json::json!({
            "version": *VERSION,
            "os": *OS,
            "arch": *ARCH,
            "build_time": BUILD_TIME.to_string(),
        });
        pakroprintln!("{}", serde_json::to_string_pretty(&json)?);
        Ok(())
    }
}

pub(crate) fn print_version_if_requested(args: &[String]) -> std::io::Result<bool> {
    if args.len() == 2 && !*crate::env::IS_RUNNING_AS_SHIM {
        let cmd = &args[1].to_lowercase();
        if cmd == "version" || cmd == "-v" || cmd == "--version" || cmd == "v" {
            show_version()?;
            return Ok(true);
        }
    }
    debug!("Version: {}", *VERSION);
    Ok(false)
}

fn show_version() -> std::io::Result<()> {
    if console::user_attended() {
        pakroprintln!("{}", style::nred("pakro"));
    }
    pakroprintln!("{}", *VERSION);
    Ok(())
}
