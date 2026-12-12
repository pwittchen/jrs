//! Commands over a workspace (`specs/WORKSPACES.md` §6).
//!
//! The workspace's graph is resolved once, by a session over the aggregate
//! manifest that owns the root's `jrs.lock`; each member then gets a session
//! of its own, given its share of that graph and the members it depends on,
//! and the command runs member by member in build order. The members' phase
//! lines name them and come in that fixed order, so `--progress never` reads
//! the same on every run.
//!
//! Members whose upstream members have built build at once, up to `--jobs`
//! of them, each on a thread of its own with its own session ([`Driver::build_all`]).
//! Each writes through a `Ui` of its own ([`Ui::deferred`]): the earliest
//! unfinished member in build order writes to the terminal, every other
//! one to a buffer, released in build order — so the transcript is line
//! for line the one `--jobs 1` prints.

use std::cell::{OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::session::{MemberContext, ResolvedWithTools, Session, deps_row};
use super::watch::wait_for_change;
use super::{CacheCommand, Cli, Command, InstallArgs, PackageArgs, TestArgs, counted, report};
use crate::compile::Language;
use crate::compile::worker::Worker;
use crate::config::Config;
use crate::error::{JrsError, Result, exit};
use crate::timings::{self, Timings};
use crate::ui::Ui;
use crate::workspace::Workspace;
use crate::{install, runner, test as junit, toolchain};

/// One command over a workspace.
struct Driver<'a> {
    cli: &'a Cli,
    ui: &'a Ui,
    /// Each member's own `Ui` ([`Ui::deferred`]), by index; a member past
    /// its end (a workspace reloaded under `--watch`) writes through `ui`.
    member_uis: &'a [Ui],
    workspace: Workspace,
    /// The member the command was run from inside, if any.
    location: Option<usize>,
    config: Config,
    started: Instant,
    worker: Option<Arc<Worker>>,
    /// The session over the aggregate manifest, which resolves and pins the
    /// workspace's graph.
    aggregate: OnceCell<Session<'a>>,
    graph: OnceCell<ResolvedWithTools>,
    /// Each member's session, once it is needed: a member is built at most
    /// once per command, however many others depend on it.
    sessions: RefCell<HashMap<usize, Rc<Session<'a>>>>,
    /// The wall time of each member built at once with others, for
    /// `--timings`.
    member_times: RefCell<Vec<(usize, Duration)>>,
    /// [`Driver::parallel_jobs`], once worked out.
    parallel: OnceCell<usize>,
    /// Whether the workspace's members depend on each other in a cycle.
    cyclic: OnceCell<bool>,
}

/// Run the command `cli` names over `workspace`; `location` is the member
/// it was run from inside.
pub(super) fn dispatch(
    cli: &Cli,
    ui: &Ui,
    workspace: Workspace,
    location: Option<usize>,
) -> Result<i32> {
    for warning in &workspace.warnings {
        ui.warn(warning);
    }
    for member in &workspace.members {
        for warning in &member.manifest.warnings {
            ui.warn(format!("{}: {warning}", member.manifest.name));
        }
    }
    ui.verbose(format!(
        "workspace at {}:\n{}",
        workspace.root.display(),
        crate::workspace::describe(&workspace).trim_end()
    ));
    let config = Config::load()?;
    for warning in &config.warnings {
        ui.warn(warning);
    }
    let member_uis: Vec<Ui> = workspace.members.iter().map(|_| ui.deferred()).collect();
    // A command that compiles member after member compiles in warm `javac`
    // JVMs it holds until it exits (`specs/BEATING_THE_DAEMON.md` §6):
    // the JIT the first member warmed serves the rest.
    let compiles = matches!(
        cli.command,
        Command::Build { .. }
            | Command::Test(_)
            | Command::Run { .. }
            | Command::Package(_)
            | Command::Install(_)
            | Command::Doc
            | Command::Task(_)
    );
    let worker = (compiles && workspace.members.len() > 1)
        .then(crate::resolve::cache::Cache::discover)
        .and_then(std::result::Result::ok)
        .map(|cache| Arc::new(Worker::javac_only(cache.root().join("worker"))));
    let driver = Driver {
        cli,
        ui,
        member_uis: &member_uis,
        workspace,
        location,
        config,
        started: Instant::now(),
        worker,
        aggregate: OnceCell::new(),
        graph: OnceCell::new(),
        sessions: RefCell::new(HashMap::new()),
        member_times: RefCell::new(Vec::new()),
        parallel: OnceCell::new(),
        cyclic: OnceCell::new(),
    };
    driver.command()
}

impl<'a> Driver<'a> {
    #[allow(
        clippy::too_many_lines,
        reason = "one arm per command, each a call into the driver or a member's session"
    )]
    fn command(self) -> Result<i32> {
        let cli = self.cli;
        match &cli.command {
            Command::Build { watch: true, .. } => self.watch(true, Driver::build),
            Command::Build { .. } => self.build(),
            Command::Test(args) if args.watch => self.watch(true, |d| d.test(args)),
            Command::Test(args) => self.test(args),
            Command::Task(args) if args.watch => self.watch(true, |d| d.task(args)),
            Command::Task(args) => self.task(args),
            Command::Run {
                watch: true,
                args,
                debug,
                ..
            } => self.run_watch(args, debug.as_ref()),
            Command::Run { args, debug, .. } => self.run(args, debug.as_ref()),
            Command::Package(args) => self.package(args),
            Command::Install(args) => self.install(args),
            Command::Doc => self.doc(),
            Command::Clean => {
                for i in self.selected()? {
                    self.plain(i).clean_command()?;
                }
                Ok(exit::SUCCESS)
            }
            Command::Tree {
                depth,
                why,
                tool,
                task,
            } => self.tree(*depth, why.as_deref(), tool.as_deref(), task.as_deref()),
            Command::Classpath { test, runtime } => {
                let i = self.one("classpath")?;
                self.session(i)?.classpath_command(*test, *runtime)
            }
            Command::Metadata { no_deps } => self.metadata(*no_deps),
            Command::Update => self.aggregate()?.update_command(),
            Command::Verify => self.aggregate()?.verify_command(),
            Command::Outdated => self.aggregate()?.outdated_command(),
            Command::Licenses { runtime } => self.aggregate()?.licenses_command(*runtime),
            Command::Audit { runtime, ignore } => self.aggregate()?.audit_command(*runtime, ignore),
            Command::Fetch { sources } => {
                let code = self.aggregate()?.fetch_command(*sources)?;
                // The members' own tasks' tools, which the aggregate pins
                // under other names.
                for i in self.selected()? {
                    let session = self.session(i)?;
                    for def in session
                        .manifest
                        .tasks
                        .iter()
                        .filter(|t| !t.dependencies.is_empty())
                    {
                        session.task_classpath(def)?;
                    }
                }
                Ok(code)
            }
            Command::Add {
                coordinates,
                dev,
                compile_only,
                runtime_only,
            } => {
                let i = self.editing("add")?;
                super::add::add_to(
                    cli,
                    self.ui,
                    &self.plain(i),
                    coordinates,
                    *dev,
                    (*compile_only, *runtime_only),
                )
            }
            Command::Remove { keys, dev } => {
                let i = self.editing("remove")?;
                super::add::remove_from(cli, self.ui, &self.plain(i), keys, *dev)
            }
            Command::Init { .. }
            | Command::Migrate { .. }
            | Command::Completions { .. }
            | Command::Cache {
                action: CacheCommand::Path | CacheCommand::Prune { .. },
            }
            | Command::SelfCmd { .. }
            | Command::Jdk { .. }
            | Command::Wrapper { .. } => unreachable!("dispatched before a workspace is loaded"),
        }
    }

    fn elapsed(&self) -> String {
        crate::ui::format_duration(self.started.elapsed())
    }

    // ---- members ----------------------------------------------------------

    /// The members the command acts on: `-p`'s, the one it was run from
    /// inside, or all of them.
    fn selected(&self) -> Result<Vec<usize>> {
        self.workspace
            .selected(&self.cli.global.modules, self.location)
    }

    /// Whether `-p` or the working directory chose the members, rather
    /// than the command acting on all of them.
    fn chosen(&self) -> bool {
        !self.cli.global.modules.is_empty() || self.location.is_some()
    }

    /// The one member a command that acts on one acts on: the chosen one,
    /// or the workspace's only member.
    fn one(&self, command: &str) -> Result<usize> {
        let selected = self.selected()?;
        if selected.len() == 1 {
            return Ok(selected[0]);
        }
        Err(JrsError::usage(format!(
            "`jrs {command}` acts on one member, and the workspace has {}\n\nname it with \
             `-p <member>`; the members are {}",
            self.workspace.members.len(),
            self.workspace.names()
        )))
    }

    /// The member `jrs add` or `jrs remove` edits: the chosen one, or the
    /// root when it is a member itself. A pure aggregator's root has no
    /// dependencies to edit, so the member has to be named.
    fn editing(&self, command: &str) -> Result<usize> {
        if self.chosen() {
            return self.one(command);
        }
        if let Some(root) = self.workspace.members.iter().position(|m| m.dir == ".") {
            return Ok(root);
        }
        Err(JrsError::usage(format!(
            "which member should `jrs {command}` edit? The workspace root has no \
             [project] of its own\n\nname it with `-p <member>`, or run it from inside the \
             member's directory; the members are {}",
            self.workspace.names()
        )))
    }

    /// A session over member `i`'s manifest that knows nothing of the
    /// workspace's graph: for what needs none (`clean`, editing).
    fn plain(&self, i: usize) -> Session<'a> {
        Session::new(
            self.cli,
            self.ui,
            self.workspace.members[i].manifest.clone(),
            self.config.clone(),
        )
    }

    /// The session over the aggregate manifest.
    fn aggregate(&self) -> Result<&Session<'a>> {
        if let Some(session) = self.aggregate.get() {
            return Ok(session);
        }
        let (manifest, warnings) = self.workspace.aggregate()?;
        for warning in warnings {
            self.ui.warn(warning);
        }
        let mut session = Session::new(self.cli, self.ui, manifest, self.config.clone());
        session.workspace_members = self.workspace.member_dirs();
        Ok(self.aggregate.get_or_init(|| session))
    }

    /// The workspace's graph and its tools' graphs, resolved (or read from
    /// `jrs.lock`) and downloaded once.
    fn graph(&self) -> Result<&ResolvedWithTools> {
        if let Some(graph) = self.graph.get() {
            return Ok(graph);
        }
        self.warm_up();
        let aggregate = self.aggregate()?;
        let resolution = aggregate.dependencies(false)?;
        let graph = (
            resolution,
            aggregate.tools.get().cloned().unwrap_or_default(),
            aggregate.task_tools.get().cloned().unwrap_or_default(),
            aggregate.obfuscator.get().cloned().flatten(),
            aggregate.agents.get().cloned().unwrap_or_default(),
        );
        Ok(self.graph.get_or_init(|| graph))
    }

    /// Start the command's first `javac` worker, so that its JVM starts
    /// while the lockfile is read and the classpath assembled rather than
    /// on the first member's compile (`specs/BEATING_THE_DAEMON_2.md`
    /// §3), and ask for as many as the members that can compile at once,
    /// up to `--jobs`, the rest to start beside the first member's compile
    /// (`specs/BEATING_THE_DAEMON_4.md` §4); and, when this JDK has no
    /// `javac` cache, train one beside the build
    /// (`specs/BEATING_THE_DAEMON_3.md` §2). On the first member's
    /// JDK, and only one already installed: one still to be downloaded is
    /// the member's own build's to report.
    fn warm_up(&self) {
        let Some(worker) = &self.worker else {
            return;
        };
        let manifest = &self.workspace.members[self.workspace.order[0]].manifest;
        let toolchain = match toolchain::project_pin(manifest.java.jdk, &manifest.root) {
            None => toolchain::Toolchain::discover().ok(),
            Some(pin) => toolchain::Toolchain::select_installed(&pin, &self.config.jdks)
                .ok()
                .flatten(),
        };
        if let Some(toolchain) = toolchain {
            let members = self.selected().map_or_else(
                |_| self.workspace.order.clone(),
                |selected| self.workspace.with_upstream(&selected),
            );
            let workers = self
                .workspace
                .widest_level(&members)
                .min(self.parallel_jobs());
            worker.prestart(&toolchain, self.ui, workers);
            if let Ok(cache) = crate::resolve::cache::Cache::discover()
                && crate::compile::share::train_javac(&cache.root().join("cds"), &toolchain, false)
            {
                self.ui.verbose(format!(
                    "training javac's class-data cache for JDK {} beside the build",
                    toolchain.version
                ));
            }
        }
    }

    /// Stop the command's `javac` workers now: it has nothing left for them
    /// to compile, and their exits, dumps and assemblies overlap the rest
    /// of it (`specs/BEATING_THE_DAEMON_3.md` §2).
    fn retire_workers(&self) {
        if let Some(worker) = &self.worker {
            worker.retire();
        }
    }

    /// Member `i`'s session: its share of the graph, its tools, and the
    /// members it depends on.
    fn session(&self, i: usize) -> Result<Rc<Session<'a>>> {
        if let Some(session) = self.sessions.borrow().get(&i) {
            return Ok(Rc::clone(session));
        }
        let session = Rc::new(self.new_session(i)?);
        self.sessions.borrow_mut().insert(i, Rc::clone(&session));
        Ok(session)
    }

    /// Member `i`'s own `Ui`.
    fn member_ui(&self, i: usize) -> &'a Ui {
        self.member_uis.get(i).unwrap_or(self.ui)
    }

    /// A new session for member `i`, which [`Driver::session`] keeps.
    fn new_session(&self, i: usize) -> Result<Session<'a>> {
        let graph = self.graph()?;
        let member = &self.workspace.members[i];
        let manifest = member.manifest.clone();
        let languages: Vec<Language> = manifest.languages.iter().map(|c| c.language).collect();
        let tools = graph
            .1
            .iter()
            .filter(|t| languages.contains(&t.language))
            .cloned()
            .collect();
        let task_tools = manifest
            .tasks
            .iter()
            .filter_map(|t| {
                let name = crate::workspace::task_tool(&manifest.name, &t.name);
                let (_, graph) = graph.2.iter().find(|(n, _)| *n == name)?;
                Some((t.name.clone(), graph.clone()))
            })
            .collect();
        let obfuscator = manifest.obfuscate.as_ref().and_then(|_| graph.3.clone());
        let agent_names: Vec<String> = manifest
            .pinned_agents()
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        let agents = graph
            .4
            .iter()
            .filter(|(n, _)| agent_names.contains(n))
            .cloned()
            .collect();
        let preset = (
            self.workspace.project(i, &graph.0),
            tools,
            task_tools,
            obfuscator,
            agents,
        );
        let mut session = Session::new(self.cli, self.member_ui(i), manifest, self.config.clone())
            .with_worker(self.worker.clone());
        session.member = Some(MemberContext {
            preset,
            upstream: self.workspace.upstream_of(i),
            root: self.workspace.root.clone(),
        });
        Ok(session)
    }

    /// Member `i`'s session, once the other members' tasks its hooks (and
    /// `named`, the task `jrs task` runs) depend on have run in theirs
    /// (`specs/WORKSPACES.md` §6.3). Each runs once per command.
    fn prepared(&self, i: usize, named: Option<&str>) -> Result<Rc<Session<'a>>> {
        for (other, task) in self.workspace.member_tasks(i, named) {
            if other == i {
                continue;
            }
            self.build_upstream(&[other])?;
            self.session(other)?
                .step(&crate::manifest::TaskRef::Task(task), None)?;
        }
        self.session(i)
    }

    /// Build every member `members` depends on, in build order, so that
    /// their classes are there to compile against.
    fn build_upstream(&self, members: &[usize]) -> Result<()> {
        let upstream: Vec<usize> = self
            .workspace
            .with_upstream(members)
            .into_iter()
            .filter(|i| !members.contains(i))
            .collect();
        self.build_all(&upstream)
    }

    /// How many members may build at once: `--jobs`, or one when a member's
    /// task runs in another member's session, which lives on one thread.
    fn parallel_jobs(&self) -> usize {
        *self.parallel.get_or_init(|| self.work_out_parallel_jobs())
    }

    fn work_out_parallel_jobs(&self) -> usize {
        let jobs = super::effective_jobs(self.cli.global.jobs, self.config.jobs);
        if jobs <= 1 {
            return 1;
        }
        let crossing = (0..self.workspace.members.len()).find(|i| {
            self.workspace
                .member_tasks(*i, None)
                .iter()
                .any(|(other, _)| other != i)
        });
        if let Some(i) = crossing {
            self.ui.verbose(format!(
                "members build one at a time: `{}` runs another member's task",
                self.workspace.members[i].manifest.name
            ));
            return 1;
        }
        jobs
    }

    /// Whether member `i` has built in this command already.
    fn is_built(&self, i: usize) -> bool {
        self.sessions
            .borrow()
            .get(&i)
            .is_some_and(|s| s.built.get().is_some())
    }

    /// Build `members` that have not built yet, as [`Driver::at_once`] runs
    /// work.
    ///
    /// A member of a cycle compiles against the others' classes as they are,
    /// and the first round may find some not compiled yet. A failed member is
    /// therefore retried while another member it depends on built in the
    /// meantime; when nothing is left to retry, the first failure is the
    /// command's.
    fn build_all(&self, members: &[usize]) -> Result<()> {
        let mut pending: Vec<usize> = members
            .iter()
            .copied()
            .filter(|i| !self.is_built(*i))
            .collect();
        let mut round = 0;
        let mut failed_once: HashSet<usize> = HashSet::new();
        loop {
            if pending.is_empty() {
                return Ok(());
            }
            // The first round of a cyclic workspace starts a member once its
            // upstream is done, whatever the outcome, since one of them may
            // only compile after it. Later rounds are strict: a member whose
            // upstream failed waits for it to succeed.
            // Only a pending set that itself has a main-scope cycle needs the
            // best-effort start: with an acyclic one, a failed member's
            // dependents must not compile against classes that are missing.
            let best_effort = round == 0 && self.main_cycle(&pending);
            // A member that failed once goes last: an unattempted one may be
            // what it needs, and in a cycle the order is otherwise arbitrary.
            let mut ordered = pending.clone();
            ordered.sort_by_key(|i| failed_once.contains(i));
            let result = self
                .at_once_until(
                    &ordered,
                    "Compiling",
                    false,
                    best_effort,
                    &|session| session.build().map(|_| ()),
                    &|_| false,
                )
                .map(|_| ());
            for i in &ordered {
                if !self.is_built(*i) {
                    failed_once.insert(*i);
                }
            }
            round += 1;
            let built_any = pending.iter().any(|i| self.is_built(*i));
            pending.retain(|i| !self.is_built(*i));
            // A round that built nothing leaves every member as it found it,
            // so the next would repeat it. One that built something may have
            // unblocked a member that failed early, which the next retries.
            if !built_any {
                return result;
            }
        }
    }

    /// Run `work` — a build, and whatever the command does with a member
    /// once it is built — over `members`, which are in build order with what
    /// they depend on among them or built already, and return what it gave
    /// for each, in that order. Up to [`Driver::parallel_jobs`] run at once,
    /// each as soon as its upstream members' work is done, the one with the
    /// most members still to build after it first; their output
    /// comes out in build order, as if one had run after the other
    /// (`specs/WORKSPACES.md` §6.2). When one fails, no other starts, the
    /// running ones finish, and the first failure in build order is the
    /// command's.
    fn at_once<T: Send>(
        &self,
        todo: &[usize],
        work: &(dyn Fn(&Session<'a>) -> Result<T> + Sync),
    ) -> Result<Vec<T>> {
        self.at_once_until(
            todo,
            "Compiling",
            false,
            self.cyclic_workspace(),
            work,
            &|_| false,
        )
    }

    /// Whether `members` depend on each other on their main classpaths: a
    /// cycle that a build cannot order away.
    fn main_cycle(&self, members: &[usize]) -> bool {
        let set: HashSet<usize> = members.iter().copied().collect();
        let mut state = vec![0u8; self.workspace.members.len()];
        fn visit(
            i: usize,
            members: &[crate::workspace::Member],
            set: &HashSet<usize>,
            state: &mut [u8],
        ) -> bool {
            state[i] = 1;
            for (up, classpath) in &members[i].modules {
                if !set.contains(up) || !(classpath.compiles() || classpath.runs()) {
                    continue;
                }
                match state[*up] {
                    1 => return true,
                    0 => {
                        if visit(*up, members, set, state) {
                            return true;
                        }
                    }
                    _ => {}
                }
            }
            state[i] = 2;
            false
        }
        members
            .iter()
            .any(|i| state[*i] == 0 && visit(*i, &self.workspace.members, &set, &mut state))
    }

    /// Whether any members depend on each other: then a member's build waits
    /// for its upstream ones to be done, not to have succeeded, since one of
    /// them may only compile after it.
    fn cyclic_workspace(&self) -> bool {
        *self
            .cyclic
            .get_or_init(|| !crate::workspace::cycles(&self.workspace.members).is_empty())
    }

    /// [`Driver::at_once`], with `verb` for the live region, where a result
    /// `stop` holds for also starts no other member, as a failure does:
    /// `jrs test --fail-fast`'s failing suite. With `independent`, a member
    /// does not wait for its upstream members' work, which is for work over
    /// members that have all built: their tests. A member whose session has
    /// built already keeps it.
    #[allow(
        clippy::too_many_lines,
        reason = "the schedule, the release in build order and the results, one loop's state"
    )]
    fn at_once_until<T: Send>(
        &self,
        todo: &[usize],
        verb: &str,
        independent: bool,
        best_effort: bool,
        work: &(dyn Fn(&Session<'a>) -> Result<T> + Sync),
        stop: &(dyn Fn(&T) -> bool + Sync),
    ) -> Result<Vec<T>> {
        let jobs = if todo.len() > 1 {
            self.parallel_jobs()
        } else {
            1
        };
        let best_effort = best_effort && self.cyclic_workspace();
        if jobs <= 1 {
            let mut out = Vec::new();
            let mut first_error = None;
            for i in todo {
                let value = match self.prepared(*i, None).and_then(|session| work(&session)) {
                    Ok(value) => value,
                    // Best effort: a member that failed does not end the
                    // round, since the ones after it may be what it needs.
                    Err(e) if best_effort => {
                        first_error.get_or_insert(e);
                        continue;
                    }
                    Err(e) => return Err(e),
                };
                let stopping = stop(&value);
                out.push(value);
                if stopping {
                    break;
                }
            }
            return match first_error {
                Some(e) => Err(e),
                None => Ok(out),
            };
        }

        // The graph, and every jar, before the fan-out: two members never
        // race for one download.
        self.graph()?;
        // Every member but the first in build order holds its lines back
        // from here on, its JDK's included.
        for (k, i) in todo.iter().enumerate() {
            if k > 0 {
                self.member_ui(*i).hold();
            }
        }
        let mut waiting: Vec<Option<Session<'a>>> = Vec::new();
        for i in todo {
            let kept = self
                .sessions
                .borrow_mut()
                .remove(i)
                .map(Rc::try_unwrap)
                .and_then(|kept| match kept {
                    Ok(session) => Some(session),
                    Err(shared) => {
                        // Still in use: it stays, and a new one does the work.
                        self.sessions.borrow_mut().insert(*i, shared);
                        None
                    }
                });
            let session = match kept.map_or_else(|| self.new_session(*i), Ok) {
                Ok(session) => session,
                Err(e) => {
                    for i in todo {
                        self.member_ui(*i).release();
                    }
                    return Err(e);
                }
            };
            // The JDK too, one member after the other: a pinned JDK that
            // has to be downloaded is downloaded once. What it says goes
            // to the member's own lines; a failure is the member's build's
            // to report, in its turn.
            let _ = session.toolchain();
            waiting.push(Some(session));
        }
        let upstream: Vec<Vec<usize>> = todo
            .iter()
            .map(|i| {
                if independent {
                    return Vec::new();
                }
                self.workspace
                    .upstream(*i)
                    .into_iter()
                    // A build needs only what is on the members' main
                    // classpath: a test dependency orders the tests, which
                    // Gradle also runs after every member is built. That is
                    // what keeps a cycle made of test edges (silo's api
                    // core) from leaving every member waiting on the
                    // others' classes.
                    .filter(|(_, classpath)| {
                        independent || classpath.compiles() || classpath.runs()
                    })
                    .filter_map(|(u, _)| todo.iter().position(|t| *t == u))
                    .collect()
            })
            .collect();
        let remaining = remaining_paths(&upstream);

        let names = |running: &[usize]| {
            running
                .iter()
                .map(|k| self.workspace.members[todo[*k]].manifest.name.clone())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let fan = self.ui.fan_out(verb, "");
        let mut finished: Vec<Option<(Session<'a>, Result<T>, Duration)>> =
            todo.iter().map(|_| None).collect();
        std::thread::scope(|scope| {
            let (tx, rx) = std::sync::mpsc::channel();
            let mut running: Vec<usize> = Vec::new();
            let mut done: HashSet<usize> = HashSet::new();
            let mut failed = false;
            let mut head = 0;
            loop {
                while !failed && running.len() < jobs {
                    let ready = (0..todo.len())
                        .filter(|k| {
                            waiting[*k].is_some()
                                && upstream[*k].iter().all(|u| {
                                    done.contains(u)
                                        && (best_effort
                                            || finished[*u].as_ref().is_some_and(|f| f.1.is_ok()))
                                })
                        })
                        .max_by_key(|k| (remaining[*k], std::cmp::Reverse(*k)));
                    // A cycle leaves every one of its members waiting for
                    // another, so nothing is ever ready. The first round
                    // starts the waiting member with the fewest upstream
                    // members still pending, so providers of a cycle compile
                    // before their consumers wherever the order allows it.
                    let ready = ready.or_else(|| {
                        best_effort
                            .then(|| {
                                (0..todo.len())
                                    .filter(|k| waiting[*k].is_some())
                                    .min_by_key(|k| {
                                        upstream[*k].iter().filter(|u| !done.contains(u)).count()
                                    })
                            })
                            .flatten()
                    });
                    let Some(k) = ready else { break };
                    let Some(session) = waiting[k].take() else {
                        break;
                    };
                    let tx = tx.clone();
                    running.push(k);
                    scope.spawn(move || {
                        let started = std::time::Instant::now();
                        let result = work(&session);
                        let _ = tx.send((k, session, result, started.elapsed()));
                    });
                }
                if running.is_empty() {
                    break;
                }
                fan.say(format!(
                    "{} ({} of {} modules)",
                    names(&running),
                    done.len() + running.len(),
                    todo.len()
                ));
                let Ok((k, session, result, took)) = rx.recv() else {
                    break;
                };
                running.retain(|r| *r != k);
                done.insert(k);
                failed |= !best_effort && (result.as_ref().map_or(true, stop));
                finished[k] = Some((session, result, took));
                // The earliest unfinished member in build order writes to
                // the terminal from now on, after what it held back.
                while head < todo.len() && done.contains(&head) {
                    head += 1;
                    if head < todo.len() {
                        self.member_ui(todo[head]).release();
                    }
                }
            }
        });
        drop(fan);
        // After a failure, whatever finished comes out too, in build order,
        // so that nothing that ran is hidden.
        for (k, i) in todo.iter().enumerate() {
            if finished[k].is_some() {
                self.member_ui(*i).release();
            }
        }

        let mut first_error = None;
        let mut out = Vec::new();
        for (k, i) in todo.iter().enumerate() {
            let Some((session, result, took)) = finished[k].take() else {
                // Never started: its gate opens for whatever runs next.
                self.member_ui(*i).release();
                continue;
            };
            self.member_times.borrow_mut().push((*i, took));
            self.sessions.borrow_mut().insert(*i, Rc::new(session));
            match result {
                Ok(value) => out.push(value),
                Err(e) => {
                    first_error.get_or_insert(e);
                }
            }
        }
        match first_error {
            Some(e) => Err(e),
            None => Ok(out),
        }
    }

    // ---- commands ---------------------------------------------------------

    fn build(&self) -> Result<i32> {
        let members = self.workspace.with_upstream(&self.selected()?);
        self.build_all(&members)?;
        self.retire_workers();
        let mut classes = 0;
        for i in &members {
            classes += self.prepared(*i, None)?.build()?.classes;
        }
        self.ui
            .phase("Finished", format!("build in {}", self.elapsed()));
        self.ui.summary(&[
            (
                "build",
                format!(
                    "ok      {classes} classes in {}",
                    counted(members.len(), "module")
                ),
            ),
            ("deps", deps_row(&self.graph()?.0)),
            ("time", self.elapsed()),
        ]);
        self.report_timings("build", &members)?;
        Ok(exit::SUCCESS)
    }

    /// Test the chosen members, every member at the root, once what they
    /// depend on is built. A member whose tests fail does not stop the
    /// others: the command fails at the end, with every member's count.
    fn test(&self, args: &TestArgs) -> Result<i32> {
        let selected = self.selected()?;
        let mut total = junit::TestOutcome::default();
        let mut failed: Vec<String> = Vec::new();
        let mut shortfalls: Vec<String> = Vec::new();
        let mut tested = 0;
        // The build part first, members at once; the tests then run member
        // by member, since a test JVM already takes the cores it is given —
        // or at once too, when `workspace.parallel-tests` says the suites
        // share nothing.
        let parallel = self.parallel_jobs() > 1;
        if parallel {
            self.build_all(&self.workspace.with_upstream(&selected))?;
        }
        let outcomes: Vec<(String, junit::TestOutcome)> =
            if parallel && self.workspace.parallel_tests {
                let todo: Vec<usize> = self
                    .workspace
                    .with_upstream(&selected)
                    .into_iter()
                    .filter(|i| selected.contains(i))
                    .collect();
                self.at_once_until(
                    &todo,
                    "Testing",
                    true,
                    false,
                    &|session| {
                        Ok(session
                            .test(args)?
                            .map(|outcome| (session.manifest.name.clone(), outcome)))
                    },
                    &|tested| args.fail_fast && tested.as_ref().is_some_and(|(_, o)| !o.ok()),
                )?
                .into_iter()
                .flatten()
                .collect()
            } else {
                let mut outcomes = Vec::new();
                for i in self.workspace.with_upstream(&selected) {
                    let session = self.prepared(i, None)?;
                    if !selected.contains(&i) {
                        session.build()?;
                        continue;
                    }
                    let Some(outcome) = session.test(args)? else {
                        continue;
                    };
                    let ok = outcome.ok();
                    outcomes.push((session.manifest.name.clone(), outcome));
                    if args.fail_fast && !ok {
                        break;
                    }
                }
                outcomes
            };
        for (name, outcome) in outcomes {
            tested += 1;
            total.found += outcome.found;
            total.passed += outcome.passed;
            total.failed += outcome.failed;
            total.skipped += outcome.skipped;
            total.flaky += outcome.flaky;
            total.stopped_early |= outcome.stopped_early;
            if !outcome.ok() {
                if total.exit_code == 0 {
                    total.exit_code = outcome.exit_code;
                }
                failed.push(name);
            } else if !outcome.coverage_shortfalls.is_empty() {
                for s in &outcome.coverage_shortfalls {
                    shortfalls.push(format!("    {name}: {s}"));
                }
            }
        }
        self.report_timings("test", &self.workspace.with_upstream(&selected))?;
        if tested == 0 {
            return Ok(exit::SUCCESS);
        }
        self.ui.phase(
            "Finished",
            format!(
                "{} in {} in {}",
                total.describe(),
                counted(tested, "module"),
                self.elapsed()
            ),
        );
        if !failed.is_empty() {
            return Err(JrsError::test(format!(
                "tests failed in {}",
                failed
                    .iter()
                    .map(|n| format!("`{n}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
        if !shortfalls.is_empty() {
            return Err(JrsError::test(format!(
                "coverage is below `test.coverage-minimum`\n\n{}",
                shortfalls.join("\n")
            )));
        }
        Ok(exit::SUCCESS)
    }

    /// The member `jrs run` starts: the chosen one, or the only member with
    /// a main class.
    fn runnable(&self) -> Result<usize> {
        if self.chosen() {
            return self.one("run");
        }
        let with_main: Vec<usize> = self
            .workspace
            .order
            .iter()
            .copied()
            .filter(|i| self.workspace.members[*i].manifest.main_class.is_some())
            .collect();
        match with_main.as_slice() {
            [one] => Ok(*one),
            [] => Err(JrsError::manifest(format!(
                "`jrs run` needs a member with a main class, and none of the workspace's \
                 members ({}) names one\n\nadd it to the application's jrs.toml:\n\n    \
                 [project]\n    main-class = \"com.example.Main\"",
                self.workspace.names()
            ))),
            several => Err(JrsError::usage(format!(
                "more than one member has a main class ({}); name the one to run with \
                 `-p <member>`",
                several
                    .iter()
                    .map(|i| format!("`{}`", self.workspace.members[*i].manifest.name))
                    .collect::<Vec<_>>()
                    .join(", ")
            ))),
        }
    }

    fn run(&self, args: &[String], debug: Option<&runner::DebugAddress>) -> Result<i32> {
        let target = self.runnable()?;
        self.build_upstream(&[target])?;
        let session = self.prepared(target, None)?;
        session.manifest.require_main_class("run")?;
        session.build()?;
        self.retire_workers();
        session.run_command(args, debug)
    }

    /// `jrs package`: a jar for every chosen member and what it depends on.
    /// At the root, a library member gets its jar whatever the flags that
    /// need a main class ask of the applications beside it, and the portable
    /// layout where they get a fat jar.
    fn package(&self, args: &PackageArgs) -> Result<i32> {
        let members = self.workspace.with_upstream(&self.selected()?);
        let chosen = self.chosen();
        let packaged = self.at_once(&members, &|session| {
            let mut member_args = args.clone();
            if !chosen && session.manifest.main_class.is_none() {
                // A library is not run with `java -jar`: the portable layout
                // stands in for a fat jar, and, unlike a thin jar's absolute
                // `Class-Path`, it is the same on every machine.
                if member_args.fat {
                    member_args.fat = false;
                    member_args.portable = true;
                }
                member_args.jlink = false;
                member_args.jpackage = None;
                member_args.dist = false;
                member_args.native_image = false;
            }
            let classes = session.build()?.classes;
            let rows: Vec<(&'static str, String)> = session
                .package(&member_args)?
                .into_iter()
                .filter(|(key, _)| !matches!(*key, "build" | "deps"))
                .collect();
            Ok((classes, rows))
        })?;
        let classes: usize = packaged.iter().map(|(classes, _)| classes).sum();
        let rows: Vec<(&'static str, String)> =
            packaged.into_iter().flat_map(|(_, rows)| rows).collect();
        self.ui
            .phase("Finished", format!("build in {}", self.elapsed()));
        let mut summary = vec![
            (
                "build",
                format!(
                    "ok      {classes} classes in {}",
                    counted(members.len(), "module")
                ),
            ),
            ("deps", deps_row(&self.graph()?.0)),
        ];
        summary.extend(rows);
        summary.push(("time", self.elapsed()));
        self.ui.summary(&summary);
        self.report_timings("package", &members)?;
        Ok(exit::SUCCESS)
    }

    /// `jrs install`: every chosen member and what it depends on, each with
    /// its own POM, upstream members first. Whatever would refuse a member
    /// refuses the command before anything is built.
    fn install(&self, args: &InstallArgs) -> Result<i32> {
        let members = self.workspace.with_upstream(&self.selected()?);
        for &i in &members {
            install::check(&self.workspace.members[i].manifest)?;
        }
        let repo = install::repository(args.repo.as_deref())?;
        let installed = self.at_once(&members, &|session| {
            let classes = session.build()?.classes;
            let rows: Vec<(&'static str, String)> = session
                .install(args, &repo)?
                .into_iter()
                .filter(|(key, _)| !matches!(*key, "build" | "deps"))
                .collect();
            Ok((classes, rows))
        })?;
        let classes: usize = installed.iter().map(|(classes, _)| classes).sum();
        let rows = installed.into_iter().flat_map(|(_, rows)| rows);
        self.ui
            .phase("Finished", format!("install in {}", self.elapsed()));
        let mut summary = vec![
            (
                "build",
                format!(
                    "ok      {classes} classes in {}",
                    counted(members.len(), "module")
                ),
            ),
            ("deps", deps_row(&self.graph()?.0)),
        ];
        summary.extend(rows);
        summary.push(("time", self.elapsed()));
        self.ui.summary(&summary);
        Ok(exit::SUCCESS)
    }

    fn doc(&self) -> Result<i32> {
        let selected = self.selected()?;
        self.build_upstream(&selected)?;
        let mut indexes = Vec::new();
        for i in self.workspace.with_upstream(&selected) {
            if selected.contains(&i) {
                indexes.push(self.prepared(i, None)?.doc()?);
            }
        }
        let shown: Vec<String> = indexes.iter().map(|p| p.display().to_string()).collect();
        self.ui.phase(
            "Finished",
            format!("{} in {}", shown.join(", "), self.elapsed()),
        );
        Ok(exit::SUCCESS)
    }

    /// `jrs task <name>` in every chosen member that declares it; `--list`
    /// lists each member's tasks under its name.
    fn task(&self, args: &super::TaskArgs) -> Result<i32> {
        let selected = self.selected()?;
        let Some(name) = args.name.as_deref().filter(|_| !args.list) else {
            self.ui.suspend();
            for i in &selected {
                let manifest = &self.workspace.members[*i].manifest;
                let lines = crate::task::list(manifest);
                if lines.is_empty() {
                    continue;
                }
                if selected.len() > 1 {
                    self.ui.println_out(format!("{}:", manifest.name));
                }
                for line in lines {
                    self.ui.println_out(if selected.len() > 1 {
                        format!("  {line}")
                    } else {
                        line
                    });
                }
            }
            return Ok(exit::SUCCESS);
        };
        let declaring: Vec<usize> = selected
            .iter()
            .copied()
            .filter(|i| self.workspace.members[*i].manifest.task(name).is_some())
            .collect();
        if declaring.is_empty() {
            return Err(JrsError::usage(format!(
                "no member declares a task `{name}`\n\n`jrs task --list` shows the tasks \
                 there are"
            )));
        }
        let mut code = exit::SUCCESS;
        for i in self.workspace.with_upstream(&declaring) {
            let named = declaring.contains(&i).then_some(name);
            let session = self.prepared(i, named)?;
            if declaring.contains(&i) {
                code = session.task_command(args)?;
                if code != exit::SUCCESS {
                    break;
                }
            } else {
                session.build()?;
            }
        }
        Ok(code)
    }

    fn tree(
        &self,
        depth: Option<usize>,
        why: Option<&str>,
        tool: Option<&str>,
        task: Option<&str>,
    ) -> Result<i32> {
        if let Some(name) = tool {
            let aggregate = self.aggregate()?;
            aggregate.dependencies(false)?;
            let tree = aggregate.tool_tree(name, depth)?;
            self.ui.suspend();
            self.ui.tree(&tree);
            return Ok(exit::SUCCESS);
        }
        let mut selected = self.selected()?;
        if let Some(name) = task {
            selected.retain(|i| self.workspace.members[*i].manifest.task(name).is_some());
        }
        let mut first_error = None;
        let mut shown = 0;
        for i in selected {
            match self.session(i)?.tree_command(depth, why, tool, task) {
                Ok(_) => shown += 1,
                // `--why` looks in every member; one without the artifact
                // has nothing to say.
                Err(e) if why.is_some() => {
                    first_error.get_or_insert(e);
                }
                Err(e) => return Err(e),
            }
        }
        match first_error {
            Some(e) if shown == 0 => Err(e),
            _ if shown == 0 => Err(JrsError::usage(format!(
                "no member declares a task `{}` with dependencies of its own",
                task.unwrap_or_default()
            ))),
            _ => Ok(exit::SUCCESS),
        }
    }

    /// `jrs metadata`: a member's model when one is chosen, and otherwise
    /// the workspace's, which holds every member's.
    fn metadata(&self, no_deps: bool) -> Result<i32> {
        let toolchain = match self.plain(self.workspace.order[0]).toolchain() {
            Ok(toolchain) => Some(toolchain),
            Err(e) => {
                self.ui.warn(format!(
                    "{}; the model has no `jdk`",
                    e.to_string().lines().next().unwrap_or_default()
                ));
                None
            }
        };
        let cache = crate::resolve::cache::Cache::discover().ok();
        let mut documents = Vec::new();
        let members = if self.chosen() {
            self.selected()?
        } else {
            self.workspace
                .members
                .iter()
                .enumerate()
                .map(|(i, _)| i)
                .collect()
        };
        for i in &members {
            let resolution = if no_deps {
                None
            } else {
                Some(self.session(*i)?.dependencies(false)?)
            };
            let upstream = self.workspace.upstream_of(*i);
            documents.push(crate::model::metadata(&crate::model::Inputs {
                manifest: &self.workspace.members[*i].manifest,
                toolchain: toolchain.as_ref(),
                resolution: resolution.as_ref(),
                cache: cache.as_ref(),
                workspace: Some(crate::model::WorkspaceInputs {
                    root: &self.workspace.root,
                    upstream: &upstream,
                }),
            })?);
        }
        let document = if self.chosen() && documents.len() == 1 {
            documents.remove(0)
        } else {
            crate::model::workspace(&self.workspace, documents)
        };
        self.ui.suspend();
        for line in document.render().lines() {
            self.ui.println_out(line);
        }
        Ok(exit::SUCCESS)
    }

    /// `--timings` over every member's phases, each row named after its
    /// member: the table, and its copy in the root's `target/.jrs/`.
    fn report_timings(&self, command: &str, members: &[usize]) -> Result<()> {
        if !self.cli.command.timings() {
            return Ok(());
        }
        let all = Timings::new();
        if let Some(aggregate) = self.aggregate.get() {
            for (label, took) in aggregate.timings.rows() {
                all.record(label, took);
            }
        }
        for i in members {
            if let Some(session) = self.sessions.borrow().get(i) {
                for (label, took) in session.timings.rows() {
                    all.record(format!("{}: {label}", session.manifest.name), took);
                }
            }
        }
        // Members that built at once: each one's wall time, beside the
        // phases, while the total is the command's.
        for (i, took) in self.member_times.borrow().iter() {
            if members.contains(i) {
                all.record(
                    format!("member {}", self.workspace.members[*i].manifest.name),
                    *took,
                );
            }
        }
        let rows = all.rows();
        let total = self.started.elapsed();
        self.ui.timings(&rows, total);
        let work_dir = self.workspace.root.join("target").join(".jrs");
        std::fs::create_dir_all(&work_dir).map_err(|e| JrsError::io(&work_dir, e))?;
        let path = work_dir.join(timings::FILE);
        std::fs::write(&path, timings::render_file(command, &rows, total))
            .map_err(|e| JrsError::io(&path, e))?;
        Ok(())
    }

    // ---- watching ---------------------------------------------------------

    /// What `--watch` keeps an eye on: the root manifest and every chosen
    /// member's and its upstream members' watched paths.
    fn watched(&self, tests: bool) -> Vec<PathBuf> {
        let mut paths = vec![self.workspace.path.clone()];
        let members = self.selected().map_or_else(
            |_| self.workspace.order.clone(),
            |s| self.workspace.with_upstream(&s),
        );
        for i in members {
            paths.extend(self.plain(i).watched_paths(tests));
        }
        paths
    }

    /// Run `once` now and again whenever a watched file changes, with a
    /// fresh workspace each time: a member's manifest may have changed.
    fn watch(self, tests: bool, once: impl Fn(&Driver<'a>) -> Result<i32>) -> Result<i32> {
        let worker = crate::resolve::cache::Cache::discover()
            .ok()
            .map(|cache| Arc::new(Worker::new(cache.root().join("worker"))));
        let (cli, ui, path) = (self.cli, self.ui, self.workspace.path.clone());
        let mut driver = Some(Driver {
            worker: worker.clone(),
            ..self
        });
        loop {
            let watched = match driver.take() {
                Some(driver) => {
                    if let Err(e) = once(&driver) {
                        report(ui, &e);
                    }
                    driver.watched(tests)
                }
                None => vec![path.clone()],
            };
            ui.phase("Watching", "for changes (ctrl-c to stop)");
            wait_for_change(ui, &watched, || {});
            driver = match reload(cli, ui, &path) {
                Ok((workspace, location)) => Config::load().ok().map(|config| Driver {
                    cli,
                    ui,
                    member_uis: &[],
                    workspace,
                    location,
                    config,
                    started: Instant::now(),
                    worker: worker.clone(),
                    aggregate: OnceCell::new(),
                    graph: OnceCell::new(),
                    sessions: RefCell::new(HashMap::new()),
                    member_times: RefCell::new(Vec::new()),
                    parallel: OnceCell::new(),
                    cyclic: OnceCell::new(),
                }),
                Err(e) => {
                    report(ui, &e);
                    None
                }
            };
        }
    }

    /// `jrs run --watch` in a workspace: build what the application needs,
    /// start it, and on a change stop it and do it again.
    fn run_watch(self, args: &[String], debug: Option<&runner::DebugAddress>) -> Result<i32> {
        let worker = crate::resolve::cache::Cache::discover()
            .ok()
            .map(|cache| Arc::new(Worker::new(cache.root().join("worker"))));
        let (cli, ui, path) = (self.cli, self.ui, self.workspace.path.clone());
        let mut driver = Some(Driver {
            worker: worker.clone(),
            ..self
        });
        loop {
            let Some(current) = driver.take() else {
                ui.phase("Watching", "for changes (ctrl-c to stop)");
                wait_for_change(ui, std::slice::from_ref(&path), || {});
                driver = reopen(cli, ui, &path, worker.as_ref());
                continue;
            };
            let watched = current.watched(false);
            let started = current.runnable().and_then(|target| {
                current.build_upstream(&[target])?;
                let launch = current.prepared(target, None)?.launch(args, debug)?;
                let child = toolchain::spawn_inherited_in(
                    ui,
                    &launch.java,
                    &launch.args,
                    &launch.environment,
                )?;
                Ok((launch.main_class, child))
            });
            let (main_class, mut child) = match started {
                Ok(started) => started,
                Err(e) => {
                    report(ui, &e);
                    ui.phase("Watching", "for changes (ctrl-c to stop)");
                    wait_for_change(ui, &watched, || {});
                    driver = reopen(cli, ui, &path, worker.as_ref());
                    continue;
                }
            };
            let mut exited = None;
            wait_for_change(ui, &watched, || {
                if exited.is_none() {
                    exited = child
                        .try_wait()
                        .ok()
                        .flatten()
                        .map(|s| s.code().unwrap_or(-1));
                    if let Some(code) = exited {
                        ui.phase("Finished", format!("{main_class} exited with {code}"));
                        ui.phase("Watching", "for changes (ctrl-c to stop)");
                    }
                }
            });
            if exited.is_none() {
                ui.phase("Stopping", format!("{main_class} to restart it"));
                toolchain::stop(&mut child, super::watch::RESTART_GRACE);
            }
            driver = reopen(cli, ui, &path, worker.as_ref());
        }
    }
}

/// The workspace at `path` again, after a change, with the member the
/// command was first run from inside.
/// For each of the members `upstream` lists the upstream members of, by
/// position, in build order: the most members still to build on a path
/// from it, itself counted. A ready member with more after it starts
/// first, and so takes the warmest worker
/// (`specs/BEATING_THE_DAEMON_4.md` §4).
fn remaining_paths(upstream: &[Vec<usize>]) -> Vec<usize> {
    let mut remaining = vec![1; upstream.len()];
    for k in (0..upstream.len()).rev() {
        for (d, ups) in upstream.iter().enumerate() {
            if ups.contains(&k) {
                remaining[k] = remaining[k].max(remaining[d] + 1);
            }
        }
    }
    remaining
}

fn reload(cli: &Cli, _ui: &Ui, path: &Path) -> Result<(Workspace, Option<usize>)> {
    let found = Workspace::find(&super::manifest_path(cli)?)?;
    match found {
        Some(found) => Ok(found),
        None => Err(JrsError::manifest(format!(
            "{} is no longer a workspace",
            path.display()
        ))),
    }
}

/// A driver over the workspace as it is now, or `None` having said why not.
fn reopen<'a>(
    cli: &'a Cli,
    ui: &'a Ui,
    path: &Path,
    worker: Option<&Arc<Worker>>,
) -> Option<Driver<'a>> {
    let opened = reload(cli, ui, path).and_then(|(workspace, location)| {
        Ok(Driver {
            cli,
            ui,
            member_uis: &[],
            workspace,
            location,
            config: Config::load()?,
            started: Instant::now(),
            worker: worker.cloned(),
            aggregate: OnceCell::new(),
            graph: OnceCell::new(),
            sessions: RefCell::new(HashMap::new()),
            member_times: RefCell::new(Vec::new()),
            parallel: OnceCell::new(),
            cyclic: OnceCell::new(),
        })
    });
    match opened {
        Ok(driver) => Some(driver),
        Err(e) => {
            report(ui, &e);
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::remaining_paths;

    #[test]
    fn a_member_with_more_to_build_after_it_starts_first() {
        // `gen-ws`: core; model and store on core; service on both; web on
        // service; app on web and service. Upstream lists are transitive.
        let upstream = vec![
            vec![],
            vec![0],
            vec![0],
            vec![1, 2, 0],
            vec![3, 1, 2, 0],
            vec![4, 3, 1, 2, 0],
        ];
        assert_eq!(remaining_paths(&upstream), [5, 4, 4, 3, 2, 1]);
        // A leaf beside a chain: the chain's head goes first.
        let upstream = vec![vec![], vec![], vec![1], vec![2, 1]];
        assert_eq!(remaining_paths(&upstream), [1, 3, 2, 1]);
        assert!(remaining_paths(&[]).is_empty());
    }
}
