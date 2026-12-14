use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

use gh_pr_maker::app::App;
use gh_pr_maker::cmd::Tools;
use gh_pr_maker::ops;
use gh_pr_maker::schema::PrFile;

/// Review, edit, and open a batch of GitHub pull requests described in a JSON file.
#[derive(Parser)]
#[command(version, args_conflicts_with_subcommands = true)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    /// The JSON file of PRs. See SCHEMA.md.
    file: Option<PathBuf>,
    /// Log the push and `gh pr create` commands instead of running them.
    #[arg(long)]
    dry_run: bool,
}

#[derive(Subcommand)]
enum Command {
    /// Check the file and resolve every record without starting the TUI.
    Validate { file: PathBuf },
}

fn tools(dry_run: bool) -> Tools {
    let mut tools = Tools { dry_run, ..Tools::default() };
    if let Some(gh) = std::env::var_os("GH_PR_MAKER_GH") {
        tools.gh = gh.into();
    }
    if let Some(git) = std::env::var_os("GH_PR_MAKER_GIT") {
        tools.git = git.into();
    }
    tools
}

fn load(path: &Path) -> Result<PrFile> {
    let file = PrFile::load(path)?;
    let errors = file.validate();
    if !errors.is_empty() {
        anyhow::bail!("{} is invalid:\n  {}", path.display(), errors.join("\n  "));
    }
    Ok(file)
}

fn validate(path: &Path) -> Result<bool> {
    let file = load(path)?;
    let tools = tools(true);
    let mut ok = true;
    for rec in &file.prs {
        match ops::load_diff(&tools, rec) {
            Ok(d) => {
                let r = &d.resolved;
                println!(
                    "ok    {}: {} commit(s), {} <- {} on {} (push to {})",
                    rec.key(),
                    d.commits.len(),
                    r.base,
                    r.head,
                    r.repo,
                    r.push_remote
                );
            }
            Err(e) => {
                ok = false;
                println!("error {}: {e:#}", rec.key());
            }
        }
    }
    Ok(ok)
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match (cli.command, cli.file) {
        (Some(Command::Validate { file }), _) => validate(&file),
        (None, Some(path)) => load(&path)
            .and_then(|file| {
                let path = std::fs::canonicalize(&path).with_context(|| path.display().to_string())?;
                gh_pr_maker::tui::run(App::new(path, file, tools(cli.dry_run)))
            })
            .map(|()| true),
        (None, None) => {
            eprintln!("usage: gh-pr-maker [--dry-run] <FILE>  or  gh-pr-maker validate <FILE>");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}
