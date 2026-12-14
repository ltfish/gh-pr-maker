//! Running external commands.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

/// The external programs and the dry-run setting.
#[derive(Debug, Clone)]
pub struct Tools {
    pub git: PathBuf,
    pub gh: PathBuf,
    /// Log the commands that push branches or create PRs instead of running them.
    pub dry_run: bool,
}

impl Default for Tools {
    fn default() -> Self {
        Tools { git: "git".into(), gh: "gh".into(), dry_run: false }
    }
}

#[derive(Debug, Clone)]
pub struct Output {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    /// Return stdout on success, or an error with stderr otherwise.
    pub fn ok(self, what: &str) -> Result<String> {
        if self.success {
            Ok(self.stdout)
        } else {
            let msg = if self.stderr.trim().is_empty() { &self.stdout } else { &self.stderr };
            bail!("{what} failed: {}", msg.trim())
        }
    }
}

pub fn run(program: &Path, args: &[&str], cwd: Option<&Path>, stdin: Option<&str>) -> Result<Output> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // We disable the prompts of gh and git because the TUI cannot show them
        .env("GH_PROMPT_DISABLED", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("NO_COLOR", "1")
        .env("GH_PAGER", "")
        .env("GIT_PAGER", "");
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let mut child = cmd.spawn().with_context(|| format!("running {}", display(program, args)))?;
    if let Some(input) = stdin {
        let mut pipe = child.stdin.take().expect("stdin is piped");
        pipe.write_all(input.as_bytes())?;
    }
    let out = child.wait_with_output()?;
    Ok(Output {
        success: out.status.success(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

/// A shell-like rendering of a command line for logs.
pub fn display(program: &Path, args: &[&str]) -> String {
    let mut s = program.display().to_string();
    for a in args {
        s.push(' ');
        if a.is_empty() || a.contains(|c: char| c.is_whitespace() || "'\"$`\\".contains(c)) {
            s.push('\'');
            s.push_str(&a.replace('\'', r"'\''"));
            s.push('\'');
        } else {
            s.push_str(a);
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_quotes_args() {
        assert_eq!(
            display(Path::new("gh"), &["pr", "create", "--title", "Fix it's bug", ""]),
            r"gh pr create --title 'Fix it'\''s bug' ''"
        );
    }

    #[test]
    fn run_passes_stdin() {
        let out = run(Path::new("cat"), &[], None, Some("hello")).unwrap();
        assert_eq!(out.ok("cat").unwrap(), "hello");
        let err =
            run(Path::new("sh"), &["-c", "echo boom >&2; exit 1"], None, None).unwrap().ok("sh").unwrap_err();
        assert!(err.to_string().contains("boom"));
    }
}
