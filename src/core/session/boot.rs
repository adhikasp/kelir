//! Boot: process options, the main run loop and preparation.
// These private loop modules expose crate-visible helpers to the feature modules.
#![allow(clippy::redundant_pub_crate)]

use super::types::*;
use super::*;

/// Run one session to its end and return the process's exit code.
pub async fn start(mut opts: Options) -> u8 {
    // One interrupt listener for the process, installed before *anything* observable: before `prepare`
    // (which records `session_started`) and so before any client can see the session and signal it.
    crate::sys::signals::install();
    match drive(&mut opts).await {
        Ok(code) => code,
        Err(failure) => {
            eprintln!("kelir: {}", failure.message());
            // A scripted caller reads the result line, even for a usage error.
            if opts.json {
                let (code, message) = (failure.code(), Some(failure.message()));
                println!("{}", result_line("error", code, "", 0, None, message));
            }
            failure.code()
        }
    }
}

/// `Err` is a session that never started; how a started one ended is its exit code.
async fn drive(opts: &mut Options) -> Result<u8, Failure> {
    let prepared = prepare(opts).await?;

    // One session is one writer.
    let _lock = ipc::lock(&prepared.dir).map_err(|message| {
        Failure::Run(format!(
            "session {} is already running ({message})",
            prepared.id
        ))
    })?;
    crate::features::names::write_owner(&prepared.dir);

    // Bind before `session_started` is written, so a client that sees the event
    // can connect.
    let listener = ipc::bind(&prepared.dir, &prepared.id).map_err(Failure::Run)?;
    // On Unix a session dir whose path does not fit in `sun_path` binds a shorter socket and
    // records it; take the address that was really bound for `KELIR_SOCK`.
    let sock = ipc::value(&prepared.dir, &prepared.id);

    // The trust boundary: a token for this session, and the registry of the jobs it may be told about.
    if let Err(error) = crate::features::bg::harden_process() {
        eprintln!("kelir: warning: {error}");
    }
    let trust = crate::ipc::trust::Trust::create(prepared.dir.clone())
        .map(Arc::new)
        .map_err(Failure::Run)?;
    let mut session = Session::open(prepared, opts, sock, trust.clone()).map_err(Failure::Run)?;

    let (tx, mut rx) = mpsc::unbounded_channel::<Incoming>();
    // Held until this function returns: dropping it stops the accept loop and
    // removes the socket file, so a session that has ended is resumable in the
    // same process (one `kelir channel` runs every turn of a conversation) and
    // leaves no bound socket for a later resume to trip over.
    let mut served = ipc::serve(
        &session.log.dir,
        &session.log.id,
        listener,
        trust.clone(),
        tx.clone(),
    );
    // Background jobs: `kelir bg run` reports itself over the socket, and this watcher is the safety net
    // that also catches a promoted call settling while the session runs.
    watch_bg(crate::paths::calls_dir(&session.log.dir), tx.clone());
    // MCP: broker tasks report back through the same channel, and channel
    // servers connect now.
    session.inbox = Some(tx.clone());
    session
        .features
        .mcp
        .as_mut()
        .expect("mcp feature")
        .attach(tx.clone());
    // The root looks for children whose process is gone once a second, so a
    // crashed one frees its slot and a killed subtree is recorded.
    if session.kids.is_root() {
        crate::core::features::children::watch_children(tx.clone(), session.kids.key().to_string());
    }
    // A child leaves with its parent: a hard-killed parent cannot signal it.
    if let Some(handoff) = opts.child.clone() {
        crate::core::features::children::watch_parent(
            handoff,
            tx.clone(),
            trust.token().to_string(),
        );
    }
    // The session's wall clock: at the deadline the turn is told to stop; if the loop
    // is still there after a grace period, the process is forced out.
    if let Some((after, owner)) = opts.deadline.take() {
        watch_deadline(after, tx.clone(), trust.token().to_string(), owner);
    }

    let front = match opts.front.take() {
        Some(front) => match session.attach_front(front, &tx) {
            Ok(running) => Some(running),
            Err(message) => {
                eprintln!("kelir: {message}");
                return Ok(1);
            }
        },
        None => None,
    };

    let exit = session.run(&mut rx).await;
    let code = exit.as_ref().copied().unwrap_or(1);
    if let Some(mcp) = session.features.mcp.as_ref() {
        mcp.shutdown().await;
    }
    let mut restart = false;
    if let Some(front) = front {
        // One last paint, then the terminal goes back to the shell.
        session.emit(View::Live(Live::Quit));
        restart = front.await.unwrap_or(false);
    }
    if let Err(message) = &exit {
        eprintln!("kelir: {message}");
    } else if opts.ask && !session.run.final_text.is_empty() {
        match &session.out.json {
            Some(lines) => lines.send(session.run.final_text.clone()),
            None => println!("{}", session.run.final_text),
        }
    }
    session.print_result(code, exit.as_ref().err().map(String::as_str));
    // The session has ended: stop listening and stop advertising an owner
    // before anything else so a resume of this id (a channel conversation's
    // next message, a named job's next run) cannot see a live socket or a live
    // owner pid and refuse to start. The pid is still alive when one process
    // serves many turns (a `kelir channel` daemon), so killing liveness
    // detection is not enough: the marker itself has to go.
    // What is still in the inbox gets no answer from the session, so its connection says so now.
    drop(rx);
    served.close().await;
    crate::features::names::release_owner(&session.log.dir);
    // Last, because a slow reader decides how long this takes (docs/reference/cli.md).
    if let Some(lines) = session.out.json.take() {
        lines
            .finish(
                session.run.told_to_end,
                crate::util::lines::PATIENCE,
                crate::sys::signals::interrupted(),
            )
            .await;
    }
    if restart && exit.is_ok() {
        return Ok(EXIT_RESTART);
    }
    Ok(code)
}

/// One verb the session sends itself, with its own token.
fn send_own(
    tx: &mpsc::UnboundedSender<Incoming>,
    token: &str,
    verb: &str,
    args: Value,
    from: &str,
) {
    let (reply, _answer) = oneshot::channel();
    let _ = tx.send(Incoming {
        request: Request::new(verb, args, from).with_token(Some(token.to_string())),
        reply,
        action: None,
    });
}

impl Session {
    /// Start the interactive front end. It runs as a task beside the loop, and all it can do is send
    /// verbs into the same channel the socket feeds. The task returned ends with it, and says whether
    /// the person asked for a fresh session.
    fn attach_front(
        &mut self,
        front: Front,
        tx: &mpsc::UnboundedSender<Incoming>,
    ) -> Result<tokio::task::JoinHandle<bool>, String> {
        let (to_views, views) = mpsc::unbounded_channel::<View>();
        // A resumed session's title was written when its first prompt arrived; show it from the
        // first frame instead of waiting for a new prompt (which may never come).
        let title = self
            .log
            .events
            .iter()
            .rev()
            .find_map(|event| match &event.body {
                EventBody::SessionTitle { title } => Some(title.clone()),
                _ => None,
            });
        let task = front(FrontStart {
            views,
            to_views: to_views.clone(),
            verbs: tx.clone(),
            token: self.ctx.token.clone(),
            id: self.log.id.clone(),
            dir: self.log.dir.clone(),
            cwd: self.ctx.cwd.clone(),
            provider: self.provider.provider_name.clone(),
            model: self.provider.model.clone(),
            window_note: self.features.models.banner_line(),
            max_steps: self.cfg.max_steps,
            resumed: self
                .run
                .resumed
                .then_some((u64::from(self.run.turn), self.run.in_flight)),
            title,
            // The list on disk stands in until the fetch lands; the session sends it again then.
            models: model_catalogue(&self.cfg, self.features.models.list()),
            skills: skill_catalogue(&self.cfg, &self.ctx.cwd),
        })?;
        self.out.ui = Some(to_views);
        // If the front end dies (a panic, a terminal error) the session ends the same way `/quit` ends
        // it, instead of running forever with nobody watching.
        let (tx, token) = (tx.clone(), self.ctx.token.clone());
        Ok(tokio::spawn(async move {
            let restart = task.await.unwrap_or(false);
            send_own(&tx, &token, "end", json!({}), "tui");
            restart
        }))
    }
}

/// How long a session past its deadline gets to end by itself before the process is forced out.
const FORCE_AFTER: Duration = Duration::from_secs(20);

/// Stop the turn at the deadline, then end the session, then force the process out if the loop is
/// still there.
fn watch_deadline(
    after: Duration,
    tx: mpsc::UnboundedSender<Incoming>,
    token: String,
    owner: Arc<dyn Deadline>,
) {
    tokio::spawn(async move {
        tokio::time::sleep(after).await;
        owner.passed();
        let reason = json!({"reason": "job timeout"});
        send_own(&tx, &token, "stop", reason, "job-timeout");
        // Then end the session: a stop only ends the turn.
        tokio::time::sleep(Duration::from_millis(500)).await;
        send_own(&tx, &token, "end", json!({}), "job-timeout");
        tokio::time::sleep(FORCE_AFTER).await;
        owner.force().await;
    });
}

/// Watch this session's `bg/` for jobs that start or settle, and push each change into the same channel
/// the socket feeds.
fn watch_bg(dir: PathBuf, tx: mpsc::UnboundedSender<Incoming>) {
    tokio::spawn(async move {
        let mut seen: std::collections::HashSet<(String, String)> =
            std::collections::HashSet::new();
        // Calls that have settled: their status never changes again, so they are not read again.
        let mut settled: std::collections::HashSet<String> = std::collections::HashSet::new();
        loop {
            tokio::time::sleep(crate::features::bg::WATCH).await;
            for status in crate::features::bg::list_except(&dir, &settled) {
                // `lost` is the watcher's own reading of a running record whose shim it cannot
                // vouch for, not something the shim wrote: that one keeps being read.
                if status.settled() && status.state != crate::features::bg::STATE_LOST {
                    settled.insert(status.id.clone());
                }
                if !status.is_job() {
                    continue;
                }
                if !seen.insert((status.id.clone(), status.state.clone())) {
                    continue;
                }
                let (reply, _answer) = oneshot::channel();
                let action = crate::ipc::Action::Note(status);
                let incoming = Incoming {
                    request: Request::new("bg-watch", serde_json::Value::Null, "job"),
                    reply,
                    action: Some(action),
                };
                if tx.send(incoming).is_err() {
                    return;
                }
            }
        }
    });
}

/// Everything a session needs before it can open its log: config, provider, model list, system prompt.
async fn prepare(opts: &Options) -> Result<Prepared, Failure> {
    let common = &opts.common;
    let mut cfg = config::load(common.config.as_deref())
        .map_err(|error| Failure::Usage(error.to_string()))?;
    for warning in &cfg.warnings {
        eprintln!("kelir: {warning}");
    }
    // `--max-steps N` overrides the file, and `0` there means "no cap" as it does in
    // `config.toml`: a stopgap config must never be able to cap a turn at zero steps.
    if let Some(steps) = common.max_steps {
        cfg.max_steps = (steps > 0).then_some(steps);
    }

    // A resume takes its id, cwd, model and tool list from the log; only the
    // config (windows, prompts, provider keys) comes from today's machine.
    let target = match &opts.resume {
        Some(spec) => reopen(spec, &cfg, opts).await?,
        None => fresh(&cfg, opts).await?,
    };

    // Model metadata from the provider, cached beside the session state and fetched beside the session
    // (never on the first request's critical path); a `[model_windows]`/`window` setting still wins over
    // what the provider says.
    let base_url = target.client.base_url();
    let (list, models_fetch) = begin_models(&target.client, &target.provider_name, &base_url).await;
    let over = cfg.override_window(&target.model);
    let (window, window_source) =
        crate::provider::models::resolve(over, list.cache.as_ref(), list.fetched, &target.model);
    let window_note = models::window_note(over, list.why.as_deref(), window_source);

    let system = match &target.reopened {
        Some(read) => crate::features::sources::source::Rendered {
            hash: crate::features::sources::source::hash_of(&read.system_text),
            text: read.system_text.clone(),
            sources: read.sources.clone(),
            // A resume renders nothing: the frozen prefix is the log's, and
            // what it says about its sources was recorded when it was made.
            warnings: Vec::new(),
        },
        None => first_system(&cfg, &target, opts.child.is_some()).await?,
    };
    // Only the root reports the Herdr status: a child never writes OSC.
    let herdr = if opts.child.is_some() {
        None
    } else {
        Herdr::detect(opts.json)
    };
    Ok(Prepared {
        cfg,
        provider_name: target.provider_name,
        model: target.model,
        client: target.client,
        governor: governor_for(&target.provider_cfg),
        provider_cfg: target.provider_cfg,
        key_origin: target.key_origin,
        id: target.id,
        dir: target.dir,
        task: target.task,
        cwd: target.cwd,
        system,
        herdr,
        resume: target.reopened,
        window,
        window_source,
        window_note,
        models: list.cache,
        models_fetch: Some(models_fetch),
    })
}

/// Which session this is and what it talks to, before anything is written for a new one.
struct Target {
    id: String,
    dir: PathBuf,
    cwd: PathBuf,
    task: String,
    provider_name: String,
    model: String,
    client: Client,
    /// The config the client was built from: the governor is built from it too.
    provider_cfg: crate::config::ProviderConfig,
    /// Where the key came from, never the key; a resume keeps what the log recorded.
    key_origin: Option<String>,
    reopened: Option<Reopened>,
}

/// A provider's config with its key, the client for it, and where the key came from.
fn connect(
    cfg: &Config,
    provider_name: &str,
    id: &str,
) -> Result<(crate::config::ProviderConfig, Client, String), Failure> {
    let mut provider_cfg = cfg
        .provider(provider_name)
        .map_err(|error| Failure::Usage(error.to_string()))?;
    // The key is resolved here, at session start, and held in memory only. `config::load` stays pure: reading opencode's store is a
    // process read, and a config load happens in tests and in `doctor` too.
    let credential = keys::resolve(&mut provider_cfg).map_err(Failure::Usage)?;
    let client = Client::new(provider_cfg.clone(), id, cfg.cache_ttl.clone())
        .map_err(|error| Failure::Usage(error.message))?;
    Ok((provider_cfg, client, credential.describe()))
}

/// A session that does not exist yet.
async fn fresh(cfg: &Config, opts: &Options) -> Result<Target, Failure> {
    let common = &opts.common;
    let (provider_name, model, target_note) =
        crate::core::models::start_target(cfg, common.provider.as_deref(), common.model.as_deref())
            .map_err(Failure::Usage)?;
    let here = || {
        std::env::current_dir()
            .map_err(|error| Failure::Run(format!("cannot read the current directory: {error}")))
    };
    let cwd = match &common.cwd {
        Some(path) if path.is_absolute() => path.clone(),
        Some(path) => here()?.join(path),
        None => here()?,
    };
    if !cwd.is_dir() {
        return Err(Failure::Usage(format!(
            "cwd is not a directory: {}",
            cwd.display()
        )));
    }
    // An interactive session has no task: the first turn starts when a person sends a message.
    let task = if opts.front.is_some() {
        String::new()
    } else {
        task_text(&opts.task).await.map_err(Failure::Usage)?
    };
    // A child's id was minted by the root, which already named it in its log.
    let id = match &opts.child {
        Some(child) => child.session.clone(),
        None => opts
            .id
            .clone()
            .or_else(crate::features::channel::next_id)
            .unwrap_or_else(new_session_id),
    };
    let (provider_cfg, client, key_origin) = connect(cfg, &provider_name, &id)?;
    if let Some(note) = target_note {
        // stdout is the TUI's in an interactive start and the task's answer in a run: a
        // start note goes to stderr, where it can never become part of either.
        eprintln!("{note}");
    }
    Ok(Target {
        dir: crate::paths::session_dir(&id),
        id,
        cwd,
        task,
        provider_name,
        model,
        client,
        provider_cfg,
        key_origin: Some(key_origin),
        reopened: None,
    })
}

/// Make a new session's directories and render the system prompt it keeps for life.
async fn first_system(
    cfg: &Config,
    target: &Target,
    child: bool,
) -> Result<crate::features::sources::source::Rendered, Failure> {
    let dir = &target.dir;
    crate::paths::create_private_dir(&crate::paths::calls_dir(dir)).map_err(|error| {
        Failure::Run(format!(
            "cannot create the session directory {}: {error}",
            dir.display()
        ))
    })?;
    ensure_scratch(dir)?;
    // The one Herdr line: asked once, here, with a deadline; a pane that cannot answer is a note, never a
    // failed start.
    let probe = if child {
        crate::features::herdr::ctx::Probe::default()
    } else {
        tokio::task::spawn_blocking(crate::features::herdr::ctx::probe)
            .await
            .unwrap_or_default()
    };
    let mut system = render_system(cfg, &target.cwd, probe.line.as_deref(), &target.id);
    system.warnings.extend(probe.note);
    Ok(system)
}

/// The scratch directory the system prompt names, created before the session starts
/// and again on a resume: a session made before it existed, or one whose scratch a
/// human deleted, still finds it there. A failure is reported by the caller's own
/// context, so both paths say what could not be made.
fn ensure_scratch(dir: &Path) -> Result<(), Failure> {
    let scratch = crate::paths::scratch_dir(dir);
    crate::paths::create_private_dir(&scratch).map_err(|error| {
        Failure::Run(format!(
            "cannot create the session's scratch directory {}: {error}",
            scratch.display()
        ))
    })
}

/// The opt-in governor for one provider config: `max_concurrent_requests` slots, advisory
/// file locks under the state root. `None` (the default) is no limit at all.
fn governor_for(
    provider: &crate::config::ProviderConfig,
) -> Option<crate::provider::governor::Governor> {
    provider
        .max_concurrent_requests
        .map(|slots| crate::provider::governor::Governor::new(&provider_base(provider), slots))
}

/// The governor's identity for a provider: its base URL, which is what "one provider" means
/// on the wire (two config names pointing at one endpoint share the endpoint's limit).
pub fn provider_base(provider: &crate::config::ProviderConfig) -> String {
    provider
        .base_url
        .split("://")
        .nth(1)
        .unwrap_or(&provider.base_url)
        .trim_end_matches('/')
        .to_string()
}

/// Read a session's log and prove it is not already running.
async fn reopen(spec: &str, cfg: &Config, opts: &Options) -> Result<Target, Failure> {
    let common = &opts.common;
    let id = crate::paths::resolve_session(spec).map_err(Failure::Run)?;
    let dir = crate::paths::session_dir(&id);
    let events_path = dir.join("events.jsonl");
    if !events_path.is_file() {
        return Err(Failure::Run(format!(
            "session {id} has no event log ({})",
            crate::util::path_string(&events_path)
        )));
    }
    // A resumed session's prompt names its scratch dir, so it exists here too: a
    // session started before the directory was made, or one whose scratch a human
    // cleaned out, gets it back rather than a path that is not there.
    ensure_scratch(&dir)?;
    let (read, append) = crate::log::event::read_for_append(&events_path).map_err(|error| {
        Failure::Run(format!(
            "cannot read {}: {error}",
            crate::util::path_string(&events_path)
        ))
    })?;
    // A live session owns its log; a second writer would fork the sequence.
    let closed = read
        .events
        .last()
        .map(|event| matches!(event.body, EventBody::SessionEnded { .. }))
        .unwrap_or(false);
    let deadline = Instant::now() + Duration::from_secs(2);
    while ipc::connect(&dir, &id).await.is_ok() {
        if !closed || Instant::now() >= deadline {
            return Err(Failure::Run(format!(
                "session {id} is already running ({}); use `kelir ctl` or stop it first",
                ipc::value(&dir, &id)
            )));
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // The damage report is all that is left to read off `read`; the events move on from here
    // instead of being cloned (on a long log they are most of the process's memory).
    let damage = resume::log_damage(&read);
    let events = read.events;
    let (mut provider_name, mut model, tools, cwd) = events
        .iter()
        .find_map(|event| match &event.body {
            EventBody::SessionStarted {
                format: 1,
                provider,
                model,
                tools,
                cwd,
                ..
            } => Some((
                provider.clone(),
                model.clone(),
                tools.clone(),
                PathBuf::from(cwd),
            )),
            _ => None,
        })
        .ok_or_else(|| {
            Failure::Run(format!(
                "session {id} has no session_started event; its log is not a kelir session"
            ))
        })?;
    // A `model` verb's swap is recorded by the next `step_started`; a compact tool's handoff is on
    // the `compacted` event itself, so a crash before the next step still resumes on the new model.
    for event in &events {
        match &event.body {
            EventBody::StepStarted {
                provider,
                model: step_model,
                ..
            } => {
                provider_name = provider.clone();
                model = step_model.clone();
            }
            EventBody::Compacted {
                provider: Some(handoff_provider),
                model: Some(handoff_model),
                ..
            } => {
                provider_name = handoff_provider.clone();
                model = handoff_model.clone();
            }
            _ => {}
        }
    }
    // `--model`/`--provider` on a resume override what the log recorded, for this process
    // only: the log keeps its history and the next `step_started` records the new target.
    let (provider_name, model) = crate::core::models::override_target(
        cfg,
        &provider_name,
        &model,
        common.provider.as_deref(),
        common.model.as_deref(),
    )
    .map_err(Failure::Usage)?;
    let (provider_cfg, client, _) = connect(cfg, &provider_name, &id)?;
    let system_text = events
        .iter()
        .find_map(|event| match &event.body {
            EventBody::SessionStarted { system, .. } => Some(system.text.resolve_text(&dir)),
            _ => None,
        })
        .unwrap_or_else(|| Ok(String::new()))
        .unwrap_or_default();
    // The sources `session_started` recorded: the watcher re-checks exactly
    // these, so a resumed session reports the same edits it would have live.
    let sources = events
        .iter()
        .find_map(|event| match &event.body {
            EventBody::SessionStarted { sources, .. } => Some(sources.clone()),
            _ => None,
        })
        .unwrap_or_default();

    let task = if opts.task.is_empty() {
        String::new()
    } else {
        task_text(&opts.task).await.map_err(Failure::Usage)?
    };
    let journal = resume::inspect(&events);
    Ok(Target {
        id,
        dir,
        cwd,
        task,
        provider_name,
        model,
        client,
        provider_cfg,
        key_origin: events.iter().rev().find_map(|event| match &event.body {
            EventBody::SessionStarted { key_origin, .. } => key_origin.clone(),
            _ => None,
        }),
        reopened: Some(Reopened {
            in_flight: journal.interrupted,
            unsettled: journal.unsettled,
            damage,
            step: journal.step,
            turns: journal.turns,
            tools: if tools.is_empty() {
                tools::names()
            } else {
                tools
            },
            system_text,
            sources,
            events,
            append: Some(append),
        }),
    })
}
