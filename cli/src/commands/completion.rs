use crate::cli::Cli;
use eyre::Result;
use std::ffi::OsString;
use strum::EnumString;

/// Answer pakro's hidden completion protocol with its runtime completion metadata.
///
/// The tables compiled by usage-rs cover static commands, flags, choices, and path hints. pakro
/// uses the retained command definitions from [`super::usage::completion_spec`]. Try that
/// spec first, preserving its path fallback marker, then leave only unsupported requests to the
/// compiled usage-rs tables.
pub(crate) fn completion_request(argv: &[OsString]) -> Option<String> {
    let argv = split_line_option(argv);
    let argv = argv.as_slice();
    let request = usage_rs::complete::CompletionRequest::parse(argv)?;
    if request.candidates_for.is_some() || at_typed_completer(&request) {
        return Cli::completion_request(argv);
    }

    let spec = super::usage::completion_spec();
    complete_spec(&spec, &request)
        .ok()
        .or_else(|| Cli::completion_request(argv))
}

/// Whether the cursor is on a value a `#[usage(complete = …)]` function answers.
///
/// Those are compiled into the binary, so answer them from the compiled tables directly. The
/// runtime spec only has the `run=` usage-rs writes for them, which calls back into pakro for
/// values alone — its answer drops the descriptions, so a value containing a colon cannot be
/// misread as `value:description`.
fn at_typed_completer(request: &usage_rs::complete::CompletionRequest) -> bool {
    fn meta_for<'a>(
        meta: &'a usage_rs::spec::CommandMeta<'a>,
        cmd: &usage_rs::Command<'_>,
    ) -> Option<&'a usage_rs::spec::CommandMeta<'a>> {
        if std::ptr::eq(meta.cmd, cmd) {
            return Some(meta);
        }
        meta.subcommands.iter().find_map(|sub| meta_for(sub, cmd))
    }

    let spec = Cli::spec();
    let position = usage_rs::complete::walk(spec.root.cmd, request.split.argv());
    let Some(meta) = meta_for(spec.root, position.cmd) else {
        return false;
    };
    match (position.awaiting_value, position.next_arg) {
        (Some(flag), _) => meta
            .flags
            .iter()
            .any(|f| std::ptr::eq(f.flag, flag) && f.complete.is_some()),
        (None, Some(arg)) => meta
            .args
            .iter()
            .any(|a| std::ptr::eq(a.arg, arg) && a.complete.is_some()),
        (None, None) => false,
    }
}

/// Rewrite `--line=LINE` as `--line LINE`.
///
/// The `run=` usage-rs emits for a typed completer (`#[usage(complete = …)]`) passes the line as
/// `--line={{ words | … }}`, but `CompletionRequest::parse` only reads `--line` followed by a
/// separate word and skips the joined form. The completer would then see an empty line: no
/// prefix, and none of its command's flags. Remove once usage-rs includes jdx/usage#1487.
fn split_line_option(argv: &[OsString]) -> Vec<OsString> {
    argv.iter()
        .flat_map(
            |arg| match arg.to_str().and_then(|a| a.strip_prefix("--line=")) {
                Some(line) => vec![OsString::from("--line"), OsString::from(line)],
                None => vec![arg.clone()],
            },
        )
        .collect()
}

/// Answer one completion request from `spec`, in the shape `request`'s shell reads.
///
/// Rendered with [`usage_rs::complete::render_request`] rather than plain `render`, because the
/// answer has to carry more than its candidates. Bash's default `COMP_WORDBREAKS` contains `:`,
/// so Readline replaces only the fragment after the last colon and keeps what precedes it;
/// `render_request` names that preserved prefix so the generated wrapper can trim it from full
/// candidates. Task names are the reason this matters here: `update:deps:no-cooldown` completed
/// after `update:deps:` is otherwise inserted whole, behind the prefix Readline kept.
fn complete_spec(
    spec: &usage::Spec,
    request: &usage_rs::complete::CompletionRequest,
) -> Result<String> {
    let answer = usage_cli::complete_answer(
        spec,
        &request.split.words,
        request.split.cword,
        request.shell.as_str(),
    )
    .map_err(|err| eyre::eyre!("{err}"))?;
    let candidates = if answer.files {
        vec![]
    } else {
        answer
            .candidates
            .into_iter()
            .map(|(value, description)| {
                if description.is_empty() {
                    usage_rs::complete::Candidate::new(value)
                } else {
                    usage_rs::complete::Candidate::described(value, description)
                }
            })
            .collect()
    };
    let answer = usage_rs::complete::Completions {
        candidates,
        files: answer.files.then_some(usage_rs::complete::Files::Any),
    };
    Ok(usage_rs::complete::render_request(&answer, request))
}

/// Generate shell completions
#[derive(Debug, usage_rs::Args)]
#[usage(aliases = ["complete", "completions"], verbatim_doc_comment, example(r###"pakro completion zsh --install
pakro completion bash --install
pakro completion fish --install
pakro completion powershell --install"###, help = r###"Install for your shell; follow any printed one-time setup instructions"###),
    example(r###"pakro completion zsh"###, help = r###"Print a completion script to inspect or save at a custom path"###),
    example(r###"pakro completion zsh --tool rg
pakro completion zsh --tool rg --install"###, help = r###"For a tool installed through Packslip with completion resources"###))]
pub(crate) struct Completion {
    /// Shell type to generate completions for
    #[usage(required_unless = "shell_type", value_enum)]
    shell: Option<Shell>,

    /// Shell type to generate completions for
    #[usage(long = "shell", short = 's', hide = true, value_enum)]
    shell_type: Option<Shell>,

    /// Retained for compatibility with older completion generators.
    ///
    /// usage-rs's built-in bash script is self-contained, so this is now a no-op.
    #[usage(long, verbatim_doc_comment)]
    include_bash_completion_lib: bool,

    /// Retained for compatibility with older completion generators.
    ///
    /// Completions now always use usage-rs's built-in protocol, so this is a no-op.
    #[usage(long, verbatim_doc_comment, hide = true)]
    usage: bool,

    /// Install the script where this shell looks for it, instead of printing it
    ///
    /// Writes the script file and nothing else: no shell rc file and no PowerShell profile is
    /// edited. Where a shell needs a one-time line of its own — zsh's `fpath+=`, PowerShell's
    /// dot-source — it is printed for you to add.
    #[usage(long, verbatim_doc_comment, effect = "write")]
    install: bool,

    /// Replace a file at the target path that pakro did not write
    #[usage(long, requires = "--install", effect = "write")]
    force: bool,
}

impl Completion {
    pub(crate) async fn run(self) -> Result<()> {
        let shell = self.shell.or(self.shell_type).unwrap();
        if self.install {
            return self.install_script(shell.into());
        }
        let script = Cli::completion_script(shell.into());
        pakroprintln!("{}", script.trim());

        Ok(())
    }

    /// Say where a script went and what, if anything, is left to do. Everything goes to
    /// stderr, so stdout stays empty under `--install`.
    fn report_install(done: &usage_rs::install::Installed) {
        use usage_rs::install::{self, Wrote};
        eprintln!(
            "installing to {}",
            crate::file::display_path(&done.plan.path)
        );
        if done.wrote == Wrote::Unchanged {
            eprintln!("already up to date");
        }
        if let Some(line) = done.plan.loading.instruction() {
            let file = match &done.plan.loading {
                install::Loading::Manual { file, .. } => file.as_str(),
                _ => "your shell's startup file",
            };
            eprintln!("\nadd this to {file}, once:\n\n{line}\n");
        }
        if let Some(note) = done.plan.note {
            eprintln!("note: {note}");
        }
    }

    /// Put the script where this shell looks for it, and say what is left to do.
    ///
    /// The location comes from usage rather than from a table here, so `pakro completion zsh
    /// --install` and `usage g completion zsh pakro --install` cannot disagree about where a pakro
    /// completion lives.
    fn install_script(&self, shell: usage_rs::complete::Shell) -> Result<()> {
        use usage_rs::install::{self, OnForeign};

        let on_foreign = if self.force {
            OnForeign::Overwrite
        } else {
            OnForeign::Refuse
        };
        // The environment is described from this process rather than reached for inside the
        // resolver, which is what lets a test point the same code path somewhere harmless.
        let done = Cli::install_completion(shell, &install::Env::from_process(), on_foreign)
            .map_err(|err| match &err {
                install::Error::Foreign { .. } => eyre::eyre!(
                    "{err}\n\nPass --force to replace it, or redirect the script yourself."
                ),
                _ => eyre::Report::new(err),
            })?;

        // The examples below document `pakro completion zsh > …`, and prose on stdout would land
        // in that file, so the report goes to stderr.
        Self::report_install(&done);
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, EnumString, strum::Display, usage_rs::ValueEnum)]
#[strum(serialize_all = "snake_case")]
#[usage(rename_all = "snake_case")]
enum Shell {
    Bash,
    Fish,
    #[strum(serialize = "powershell")]
    #[usage(name = "powershell", visible_alias = "pwsh")]
    Powershell,
    Zsh,
}

impl From<Shell> for usage_rs::complete::Shell {
    fn from(shell: Shell) -> Self {
        match shell {
            Shell::Bash => Self::Bash,
            Shell::Fish => Self::Fish,
            Shell::Powershell => Self::PowerShell,
            Shell::Zsh => Self::Zsh,
        }
    }
}

#[cfg(test)]
mod shell_name_tests {
    use super::*;
    use usage_rs::spec::ValueEnum;

    #[test]
    fn pwsh_is_accepted_as_powershell() {
        assert!(matches!(
            <Shell as ValueEnum>::from_choice("pwsh"),
            Some(Shell::Powershell)
        ));
        assert!(matches!(
            <Shell as ValueEnum>::from_choice("powershell"),
            Some(Shell::Powershell)
        ));
    }

    #[test]
    fn the_primary_names_are_unchanged() {
        // Only the *names* -- the alias is rendered into the CLI docs, so asserting it absent
        // here would state something false. This pins that adding it renamed nothing.
        let listed: Vec<&str> = Shell::DETAILS.iter().map(|choice| choice.value).collect();
        assert_eq!(listed, ["bash", "fish", "powershell", "zsh"]);
    }

    #[test]
    fn a_typed_completer_reads_the_joined_line_option() {
        // The form the `run=` of a `#[usage(complete = …)]` field passes back.
        let argv: Vec<OsString> = [
            "__complete_word__",
            "--candidates",
            "key",
            "--line=pakro config set settings.pyth",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        let answer = completion_request(&argv).unwrap();
        assert!(answer.lines().any(|l| l == "settings.python"), "{answer}");
        assert!(!answer.contains("settings.jobs"), "{answer}");
    }

    #[test]
    fn a_typed_completer_keeps_its_descriptions() {
        let argv: Vec<OsString> = [
            "__complete_word__",
            "--shell",
            "fish",
            "--line",
            "pakro config get tools.node.v",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        let answer = completion_request(&argv).unwrap();
        assert!(
            answer.contains("tools.node.version\tversion of the tool to install\n"),
            "{answer}"
        );
    }

    #[test]
    fn completion_script_calls_back_into_pakro() {
        let script = Cli::completion_script(usage_rs::complete::Shell::Bash);
        assert!(script.contains("pakro' __complete_word__"), "{script}");
        assert!(!script.contains("command usage"), "{script}");
    }
}
