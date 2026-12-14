//! Background jobs. A small thread pool runs `git` and `gh` so that the UI never blocks.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;

use crate::cmd::Tools;
use crate::gh::{self, ListedPr, PrView};
use crate::ops::{self, DiffInfo, OpenOutcome, PushOutcome};
use crate::schema::PrRecord;

pub enum Job {
    /// Resolve the record, load its diff, and look for an existing PR if the record has none.
    Load {
        idx: usize,
        rec: PrRecord,
    },
    Status {
        idx: usize,
        url: String,
    },
    Open {
        idx: usize,
        rec: PrRecord,
        title: String,
        body: String,
    },
    /// Force push the branch. `expect` is the remote commit that the push may replace.
    Push {
        idx: usize,
        rec: PrRecord,
        expect: String,
    },
    Browse {
        url: String,
    },
}

pub enum Msg {
    Loaded {
        idx: usize,
        result: Result<Box<Loaded>, String>,
    },
    Status {
        idx: usize,
        result: Result<PrView, String>,
    },
    /// A progress line of opening a PR or pushing a branch.
    Log {
        idx: usize,
        line: String,
    },
    Opened {
        idx: usize,
        result: Result<OpenOutcome, String>,
    },
    Pushed {
        idx: usize,
        result: Result<PushOutcome, String>,
    },
    Browsed {
        result: Result<(), String>,
    },
}

pub struct Loaded {
    pub diff: DiffInfo,
    pub existing: Option<ListedPr>,
    /// An error from looking up existing PRs. The diff is still usable.
    pub existing_err: Option<String>,
}

pub struct Pool {
    jobs: Sender<Job>,
}

impl Pool {
    pub fn new(tools: Tools, threads: usize, out: Sender<Msg>) -> Pool {
        let (tx, rx) = channel::<Job>();
        let rx = Arc::new(Mutex::new(rx));
        for _ in 0..threads.max(1) {
            let rx: Arc<Mutex<Receiver<Job>>> = Arc::clone(&rx);
            let out = out.clone();
            let tools = tools.clone();
            thread::spawn(move || {
                loop {
                    let job = match rx.lock() {
                        Ok(guard) => guard.recv(),
                        Err(_) => return,
                    };
                    let Ok(job) = job else { return };
                    run(&tools, job, &out);
                }
            });
        }
        Pool { jobs: tx }
    }

    pub fn submit(&self, job: Job) {
        let _ = self.jobs.send(job);
    }
}

fn run(tools: &Tools, job: Job, out: &Sender<Msg>) {
    let msg = match job {
        Job::Load { idx, rec } => {
            Msg::Loaded { idx, result: load(tools, &rec).map(Box::new).map_err(|e| format!("{e:#}")) }
        }
        Job::Status { idx, url } => {
            Msg::Status { idx, result: gh::pr_view(tools, &url).map_err(|e| format!("{e:#}")) }
        }
        Job::Open { idx, rec, title, body } => {
            let mut log = logger(out, idx);
            let result = ops::open_pr(tools, &rec, &title, &body, &mut log).map_err(|e| format!("{e:#}"));
            Msg::Opened { idx, result }
        }
        Job::Push { idx, rec, expect } => {
            let mut log = logger(out, idx);
            let result = ops::force_push(tools, &rec, &expect, &mut log).map_err(|e| format!("{e:#}"));
            Msg::Pushed { idx, result }
        }
        Job::Browse { url } => Msg::Browsed { result: gh::browse(tools, &url).map_err(|e| format!("{e:#}")) },
    };
    let _ = out.send(msg);
}

fn logger(out: &Sender<Msg>, idx: usize) -> impl FnMut(String) {
    let out = out.clone();
    move |line| {
        let _ = out.send(Msg::Log { idx, line });
    }
}

fn load(tools: &Tools, rec: &PrRecord) -> anyhow::Result<Loaded> {
    let diff = ops::load_diff(tools, rec)?;
    let (mut existing, mut existing_err) = (None, None);
    if rec.pr.is_none()
        && let Some(owner) = &diff.resolved.head_owner
    {
        match gh::find_prs(tools, &diff.resolved.repo, &diff.resolved.remote_branch, owner) {
            // We prefer an open PR over closed or merged PRs
            Ok(prs) => existing = prs.iter().find(|p| p.state == "OPEN").or(prs.first()).cloned(),
            Err(e) => existing_err = Some(format!("{e:#}")),
        }
    }
    Ok(Loaded { diff, existing, existing_err })
}
