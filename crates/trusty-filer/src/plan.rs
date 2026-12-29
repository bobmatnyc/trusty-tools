//! `plan`: decides every move and writes nothing.

use std::collections::HashSet;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::error::FilerError;
use crate::facts::{Facts, NoStamp, Place};
use crate::host::{Host, Os};
use crate::model::{
    Confidence, Job, Method, Op, Organize, PLAN_FORMAT, Plan, Skip, SkipReason, Stamp, Warning,
};
use crate::rules::{Compiled, Subject, Verdict, compile, decide};
use crate::scope::Scope;
use crate::view::View;
use crate::walk::{Found, skip, walk};

/// Decides what a job would do. Reads the tree and writes nothing.
///
/// Why: the user reads the plan before anything changes.
/// What: refuses when a folder of the job is outside `scope`, protected, on a
/// volume that is not usable, or across a volume or cloud edge from the
/// target, and when one of those checks has no answer. Every other obstacle
/// leaves the file where it is, with the reason in [`Plan::skipped`].
/// Test: `plan_writes_nothing`, `plan_refuses_a_source_that_escapes_by_symlink`,
/// `a_rerun_on_the_result_is_empty`.
pub fn plan(scope: &Scope, job: &Job) -> Result<Plan, FilerError> {
    plan_on(&Os, scope, job)
}

pub(crate) fn plan_on(host: &dyn Host, scope: &Scope, job: &Job) -> Result<Plan, FilerError> {
    match job {
        Job::Organize(organize) => plan_organize(&Facts::new(host, scope), organize),
    }
}

fn plan_organize(facts: &Facts<'_>, job: &Organize) -> Result<Plan, FilerError> {
    let rules = compile(&job.rules)?;
    let target = facts.scope.resolve(facts.host, &job.target)?;
    let home = facts.folder(&target)?;
    let mut sources: Vec<PathBuf> = Vec::new();
    for source in &job.sources {
        let source = facts.scope.resolve(facts.host, source)?;
        let place = facts.folder(&source)?;
        if place.volume != home.volume {
            return Err(FilerError::refused(
                &source,
                "on another volume than the target",
            ));
        }
        if place.cloud != home.cloud {
            return Err(FilerError::refused(
                &source,
                "a move to the target would cross the edge of a cloud-synced folder",
            ));
        }
        if !sources.contains(&source) {
            sources.push(source);
        }
    }

    let mut skipped = Vec::new();
    let mut wanted = Vec::new();
    let mut seen = HashSet::new();
    for source in &sources {
        let mut stays = Vec::new();
        for file in walk(facts, source, &home, &mut stays)? {
            // One source may lie in another; the first one named decides.
            if seen.insert(file.path.clone()) {
                match want(&rules, file, &target) {
                    Ok(w) => wanted.push(w),
                    Err(s) => skipped.push(s),
                }
            }
        }
        stays.retain(|s| seen.insert(s.path.clone()));
        skipped.append(&mut stays);
    }

    let warnings = home
        .cloud
        .iter()
        .map(|root| Warning::CloudSynced { root: root.clone() })
        .collect();
    let mut builder = Builder {
        facts,
        rules: &rules,
        target: &target,
        home,
        view: View::default(),
        made: HashSet::new(),
        ops: Vec::new(),
    };
    skipped.extend(builder.add_all(wanted));
    skipped.sort_by(|a, b| a.path.cmp(&b.path));
    let ops = builder.ops;
    let mut folders = sources;
    if !folders.contains(&target) {
        folders.push(target);
    }
    Ok(Plan {
        format: PLAN_FORMAT,
        folders,
        ops,
        skipped,
        warnings,
    })
}

/// A file that a rule sends to another folder.
struct Wanted {
    file: Found,
    rule: usize,
    parts: Vec<String>,
    runner_up: Option<usize>,
}

fn want(rules: &[Compiled], file: Found, target: &Path) -> Result<Wanted, Skip> {
    let Some(modified) = Subject::day(file.meta.mtime()) else {
        let detail = "its modification date is out of range".to_string();
        return Err(skip(&file.path, SkipReason::Unreadable { detail }));
    };
    let folder: Option<Vec<String>> = file
        .path
        .parent()
        .and_then(|p| p.strip_prefix(target).ok())
        .map(|rel| {
            rel.iter()
                .map(|c| c.to_string_lossy().into_owned())
                .collect()
        });
    let subject = Subject {
        rel: &file.rel,
        name: &file.name,
        modified,
    };
    match decide(rules, &subject, folder.as_deref()) {
        Verdict::NoRule => Err(skip(&file.path, SkipReason::NoRule)),
        Verdict::InPlace => Err(skip(&file.path, SkipReason::InPlace)),
        Verdict::Into {
            rule,
            parts,
            runner_up,
        } => Ok(Wanted {
            file,
            rule,
            parts,
            runner_up,
        }),
    }
}

/// Turns wanted moves into ordered steps.
struct Builder<'a> {
    facts: &'a Facts<'a>,
    rules: &'a [Compiled],
    target: &'a Path,
    home: Place,
    view: View,
    /// Folders that an earlier step creates.
    made: HashSet<PathBuf>,
    ops: Vec<Op>,
}

impl Builder<'_> {
    /// Adds what can be added and returns the rest.
    ///
    /// Why: a name can be free only after another file left it. Without the
    /// extra rounds, that move would appear in the next plan instead, and a
    /// rerun would not be empty.
    /// Test: `a_name_freed_by_an_earlier_move_is_used`.
    fn add_all(&mut self, mut wanted: Vec<Wanted>) -> Vec<Skip> {
        let mut skipped = Vec::new();
        loop {
            let before = wanted.len();
            let mut blocked = Vec::new();
            for w in wanted {
                match self.add(&w) {
                    Ok(()) => {}
                    Err(reason @ SkipReason::DestinationTaken { .. }) => blocked.push((w, reason)),
                    Err(reason) => skipped.push(skip(&w.file.path, reason)),
                }
            }
            if blocked.is_empty() || blocked.len() == before {
                skipped.extend(blocked.into_iter().map(|(w, r)| skip(&w.file.path, r)));
                return skipped;
            }
            wanted = blocked.into_iter().map(|(w, _)| w).collect();
        }
    }

    fn add(&mut self, w: &Wanted) -> Result<(), SkipReason> {
        let (dir, new) = self.destination(&w.parts)?;
        let name = &w.file.name;
        if new.is_empty()
            && let Some(entry) = self.view.find(&dir, name).map_err(io_reason)?
        {
            return Err(SkipReason::DestinationTaken {
                by: dir.join(entry.name),
            });
        }
        let stamp = self.facts.stamp(&w.file.path).map_err(|e| match e {
            NoStamp::Dataless => SkipReason::Dataless,
            NoStamp::NotAFile => SkipReason::NotAFile,
            NoStamp::Unreadable(detail) => SkipReason::Unreadable { detail },
        })?;
        for (parent, name) in new {
            self.view.add(&parent, &name, true).map_err(io_reason)?;
            let path = parent.join(&name);
            self.made.insert(path.clone());
            self.ops.push(Op::MakeDir { path });
        }
        if let Some(parent) = w.file.path.parent() {
            self.view.remove(parent, name).map_err(io_reason)?;
        }
        self.view.add(&dir, name, false).map_err(io_reason)?;
        let step = self.step(w, dir.join(name), stamp);
        self.ops.push(step);
        Ok(())
    }

    /// The folder for `parts`, and the parts of it that must be created.
    ///
    /// What: an existing folder with an equal name is used under its own name.
    fn destination(
        &mut self,
        parts: &[String],
    ) -> Result<(PathBuf, Vec<(PathBuf, String)>), SkipReason> {
        let mut dir = self.target.to_path_buf();
        let mut new: Vec<(PathBuf, String)> = Vec::new();
        for part in parts {
            let entry = if new.is_empty() {
                self.view.find(&dir, part).map_err(io_reason)?
            } else {
                None
            };
            match entry {
                Some(e) if e.is_dir => {
                    dir.push(e.name);
                    self.check_existing(&dir)?;
                }
                Some(e) => {
                    return Err(SkipReason::DestinationTaken {
                        by: dir.join(e.name),
                    });
                }
                None => {
                    new.push((dir.clone(), part.clone()));
                    dir.push(part);
                }
            }
        }
        Ok((dir, new))
    }

    fn check_existing(&self, dir: &Path) -> Result<(), SkipReason> {
        if self.made.contains(dir) {
            return Ok(());
        }
        match self.facts.folder(dir) {
            Ok(place) if place.volume != self.home.volume => Err(SkipReason::OtherVolume),
            Ok(place) if place.cloud != self.home.cloud => Err(SkipReason::CloudEdge),
            Ok(_) => Ok(()),
            Err(e) => Err(SkipReason::DestinationProtected {
                folder: dir.to_path_buf(),
                detail: e.to_string(),
            }),
        }
    }

    fn step(&self, w: &Wanted, to: PathBuf, stamp: Stamp) -> Op {
        let rule = &self.rules[w.rule];
        let label = |i: usize| format!("rule {}: \"{}\"", i + 1, self.rules[i].folder());
        let mut checks = Vec::new();
        if rule.uses_date() {
            checks.push("a download or a copy can set the modification date".to_string());
        }
        if w.runner_up.is_some() {
            checks.push("a later rule matches too; check the order of the rules".to_string());
        }
        Op::Move {
            from: w.file.path.clone(),
            to,
            stamp,
            why: Box::new(Confidence {
                claim: format!("\"{}\" belongs in \"{}\"", w.file.rel, w.parts.join("/")),
                method: Method::Rule,
                score: None,
                reasons: std::iter::once(label(w.rule))
                    .chain(rule.reasons())
                    .collect(),
                runner_up: w.runner_up.map(label),
                margin: None,
                missing: vec!["the content was not used for the decision".to_string()],
                conflicting: Vec::new(),
                checks,
            }),
        }
    }
}

fn io_reason(e: std::io::Error) -> SkipReason {
    SkipReason::Unreadable {
        detail: e.to_string(),
    }
}
