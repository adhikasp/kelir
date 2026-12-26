//! `kelir channel`: the driver that turns chat messages into turns of named sessions.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::core::session::{Options, start};

use crate::features::mcp::broker::Broker;

use crate::features::channel::*;

// ------------------------------------------------------------- channel run

/// The work item kept after handing a message to a session.
#[derive(Debug, Clone)]
struct Active {
    session: String,
    start_seq: u64,
}

/// The configured reply tool for a server, or the default.
fn reply_tool(broker: &Broker, server: &str) -> String {
    let value = broker.servers();
    value["servers"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|entry| entry["name"].as_str() == Some(server))
        .and_then(|entry| entry["reply_tool"].as_str())
        .unwrap_or(DEFAULT_REPLY_TOOL)
        .to_string()
}

/// Start a turn in the conversation's named session. A fresh session takes the envelope as
/// its task; a resumed one takes it as a new message.
async fn start_turn(
    common: &crate::cli::args::CommonArgs,
    message: Message,
) -> Result<Option<Active>, String> {
    let name = message.session_name();
    // A channel conversation is a named session, but its task is a remote user message, not a
    // job's: `from: channel` on the user event and `prompt_submit` gates on the envelope.
    let target = crate::features::names::resolve_for_run(&name)?;
    let (session, resume) = match target {
        crate::features::names::Target::Resume(id) => (id, true),
        crate::features::names::Target::New(id) => (id, false),
    };
    let dir = crate::paths::session_dir(&session);
    // `/stop` from chat maps to the `stop` verb (never a prompt): only the
    // session's own token, read from its dir, authorises it.
    if let Some(reason) = stop_command(&message.text) {
        let args = crate::core::verbs::cli_args(
            "stop",
            &[],
            &crate::core::verbs::CliFlags {
                reason: Some(reason),
                ..Default::default()
            },
        )?;
        let request = crate::ipc::Request::new("stop", args, "channel");
        let _ = crate::ipc::request_with_token_file_within(
            &dir,
            &session,
            &request,
            crate::features::children::FOREGROUND_WAIT,
        )
        .await;
        return Ok(None);
    }
    let start_seq = crate::log::event::read_events(&dir.join("events.jsonl"))
        .map(|read| read.events.len() as u64)
        .unwrap_or(0);
    let pointers = save_attachments(&message, &dir);
    // The trust and reply rules only need saying once, in the message that
    // opens the session; later messages carry just the header.
    let mut text = message.envelope(!resume);
    if !pointers.is_empty() {
        text.push_str(&format!("\n[attachments {}]\n", pointers.join(" ")));
    }
    let started = session.clone();
    let code = {
        let options = Options {
            common: common.clone().into(),
            task: vec![text],
            resume: resume.then(|| session.clone()),
            ..Options::default()
        };
        crate::features::channel::with_next_id(started, start(options)).await
    };
    if code != 0 {
        return Err(format!("session {session} exited {code}"));
    }
    Ok(Some(Active { session, start_seq }))
}

fn turn_events(active: &Active) -> Vec<crate::log::event::LogEvent> {
    let path = crate::paths::session_dir(&active.session).join("events.jsonl");
    let read = crate::log::event::read_events(&path).unwrap_or_default();
    read.events
        .into_iter()
        .skip(active.start_seq as usize)
        .collect()
}

/// Deliver a message to the turn that is already running for its conversation, as a `say`
/// (applied at the turn's next boundary, so the model sees it mid-turn and the call in flight is
/// not cut) or, for `/stop`, as the `stop` verb. Returns `false` when there is no live session to
/// take it (the turn just ended, or it has not started yet); the caller then queues it as before.
async fn steer_running(shared: &Shared, message: &Message) -> bool {
    let Ok(Some(entry)) = crate::features::names::read_lenient(&message.session_name()) else {
        return false;
    };
    let session = entry.session;
    let dir = crate::paths::session_dir(&session);
    if !dir.join("events.jsonl").is_file() {
        return false;
    }
    let request = if let Some(reason) = stop_command(&message.text) {
        let args = match crate::core::verbs::cli_args(
            "stop",
            &[],
            &crate::core::verbs::CliFlags {
                reason: Some(reason),
                ..Default::default()
            },
        ) {
            Ok(args) => args,
            Err(_) => return false,
        };
        crate::ipc::Request::new("stop", args, "channel")
    } else {
        let pointers = save_attachments(message, &dir);
        // A mid-turn message lands in an open session: header only.
        let mut text = message.envelope(false);
        if !pointers.is_empty() {
            text.push_str(&format!("\n[attachments {}]\n", pointers.join(" ")));
        }
        crate::ipc::Request::new("say", serde_json::json!({"text": text}), "channel")
    };
    let answered = crate::ipc::request_with_token_file_within(
        &dir,
        &session,
        &request,
        Duration::from_secs(5),
    )
    .await;
    if !matches!(answered, Ok(ref response) if response.ok) {
        return false;
    }
    let mut spools = shared.spools.borrow_mut();
    if let Some(spool) = spools.get_mut(&message.server) {
        // Handed to the running turn: its reply answers this message too.
        let _ = spool.claim(&message.id);
        let _ = spool.done(&message.id);
    }
    true
}

// ------------------------------------------------------------------ run

/// Live counters for the driver's `Status` snapshot.
#[derive(Debug, Default)]
struct Counters {
    replies: u64,
    fallbacks: u64,
}

/// Write the status snapshot. One small atomic file; `kelir ctl status` and
/// tests read it. Never holds a secret (server names and counts only).
fn write_status(state: &Path, key: &str, status: &Status) {
    let dir = state.join("spool");
    if crate::paths::create_private_dir(&dir).is_err() {
        return;
    }
    let bytes = serde_json::to_vec(status).unwrap_or_default();
    let _ =
        crate::sys::atomic::write_atomic(&crate::paths::channel_status_path_in(state, key), &bytes);
}

/// Everything the concurrent turns share. One thread (a `LocalSet`), so plain
/// `RefCell`s; no borrow is ever held across an `.await`.
struct Shared {
    common: crate::cli::args::CommonArgs,
    broker: Broker,
    cfg: Config,
    state: PathBuf,
    /// This driver's spool key, separating its files from other drivers of the same
    /// server (`--key`).
    key: String,
    spools: std::cell::RefCell<BTreeMap<String, Spool>>,
    counters: std::cell::RefCell<Counters>,
    herdr: std::cell::RefCell<Option<crate::features::herdr::Herdr>>,
    dispatcher: std::cell::RefCell<Dispatcher>,
    inflight: std::cell::Cell<usize>,
}

impl Shared {
    fn snapshot(&self) -> Status {
        let dispatcher = self.dispatcher.borrow();
        let counters = self.counters.borrow();
        Status {
            conversations: dispatcher.size(),
            queue_depth: dispatcher.queued(),
            active: dispatcher.active(),
            spool_backlog: self
                .spools
                .borrow()
                .iter()
                .map(|(server, spool)| (server.clone(), spool.replay().len()))
                .collect(),
            replies: counters.replies,
            fallbacks: counters.fallbacks,
            runtime: "channel".into(),
        }
    }

    fn report(&self, state: crate::features::herdr::State) {
        if let Some(writer) = self.herdr.borrow_mut().as_mut() {
            writer.report(state);
        }
    }
}

/// One inbound message: `claimed`, a turn, one reply, then `done` (always, including a handled
/// `/stop`).
async fn process(message: Message, shared: Rc<Shared>) {
    let conversation = message.conversation.clone();
    process_turn(message, &shared).await;
    shared.dispatcher.borrow_mut().finish(&conversation);
    if shared.dispatcher.borrow().active() == 0 {
        shared.report(crate::features::herdr::State::Idle);
    }
    write_status(&shared.state, &shared.key, &shared.snapshot());
}

async fn process_turn(message: Message, shared: &Shared) {
    let server = message.server.clone();
    let tool = reply_tool(&shared.broker, &server);
    {
        let mut spools = shared.spools.borrow_mut();
        let Some(spool) = spools.get_mut(&server) else {
            return;
        };
        if let Err(error) = spool.claim(&message.id) {
            eprintln!("kelir channel: spool claim: {error}");
            return;
        }
    }
    shared.report(crate::features::herdr::State::Working);
    let turn = start_turn(&shared.common, message.clone()).await;
    let mut answered = false;
    let final_outcome = match &turn {
        Err(error) => Outcome::Failed(error.clone()),
        Ok(None) => Outcome::Done("stopped".into()),
        Ok(Some(item)) => {
            let events = turn_events(item);
            answered = replied_last(&events, &server, &tool);
            outcome(&events)
        }
    };
    if answered {
        // The model's own reply is the answer; resending the turn's text would post it twice.
        shared.counters.borrow_mut().replies += 1;
    } else {
        let text = match &final_outcome {
            Outcome::Done(text) => text.clone(),
            other => fallback_text(&shared.cfg, other),
        };
        match reply(&shared.broker, &server, &tool, &message, &text).await {
            Ok(()) => shared.counters.borrow_mut().replies += 1,
            Err(error) => {
                shared.counters.borrow_mut().fallbacks += 1;
                eprintln!("kelir channel: {error}");
            }
        }
    }
    turn_done(&shared.broker, &server, &message.conversation).await;
    let mut spools = shared.spools.borrow_mut();
    let compacted = if let Some(spool) = spools.get_mut(&server) {
        if let Err(error) = spool.done(&message.id) {
            eprintln!("kelir channel: spool done: {error}");
        }
        spool
            .compact(shared.cfg.spool_limit, &crate::log::event::now_ts())
            .unwrap_or(false)
    } else {
        false
    };
    if compacted {
        // The compaction rewrite is durable; reopen so the handle follows the new
        // file. The old handle goes first: it also holds the spool's lock.
        let _ = spools.remove(&server);
        if let Ok(fresh) = Spool::open_with_key(&shared.state, &server, &shared.key) {
            spools.insert(server.clone(), fresh);
        }
    }
}

/// `kelir channel`: run all configured channel servers until interrupted.
pub async fn run(args: crate::cli::args::ChannelArgs) -> u8 {
    // Turns run concurrently on one thread (their futures are not `Send`), hence a `LocalSet`.
    let (tx, rx) = tokio::sync::oneshot::channel();
    let spawned = std::thread::Builder::new()
        .name("kelir-channel".into())
        .stack_size(256 * 1024 * 1024)
        .spawn(move || {
            let code = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .thread_stack_size(16 * 1024 * 1024)
                .build()
            {
                Ok(runtime) => {
                    runtime.block_on(tokio::task::LocalSet::new().run_until(drive(args)))
                }
                Err(error) => {
                    eprintln!("kelir channel: cannot start the runtime: {error}");
                    1
                }
            };
            let _ = tx.send(code);
        });
    if let Err(error) = spawned {
        eprintln!("kelir channel: cannot start the driver thread: {error}");
        return 1;
    }
    rx.await.unwrap_or(1)
}

async fn drive(args: crate::cli::args::ChannelArgs) -> u8 {
    crate::sys::signals::install();
    let cfg = match crate::config::load(args.common.config.as_deref()) {
        Ok(cfg) => cfg,
        Err(error) => {
            eprintln!("kelir channel: {error}");
            return 1;
        }
    };
    for warning in &cfg.warnings {
        eprintln!("kelir channel: {warning}");
    }
    let provider = args.common.provider.as_deref().unwrap_or(&cfg.provider);
    if provider == crate::config::PROVIDER_CHATGPT {
        eprintln!(
            "kelir channel: ChatGPT plan usage is for the signed-in user's requests, not channel traffic"
        );
        return 2;
    }
    let cwd = match args
        .common
        .cwd
        .clone()
        .or_else(|| std::env::current_dir().ok())
    {
        Some(cwd) => cwd,
        None => {
            eprintln!("kelir channel: cannot read the current directory");
            return 1;
        }
    };
    CHANNEL_MODE.store(true, std::sync::atomic::Ordering::SeqCst);
    let state = crate::paths::state_dir();
    let session_dir = state.join("channel");
    let _ = crate::paths::create_private_dir(&session_dir);
    let (servers, config_error) = crate::config::broker_servers(None, &cwd);
    let broker = Broker::new(servers, config_error, cwd, session_dir);
    let configured: Vec<String> = broker.servers()["servers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| entry["channel"].as_bool() == Some(true))
        .filter_map(|entry| entry["name"].as_str().map(str::to_string))
        .collect();
    let servers: Vec<String> = if args.server.is_empty() {
        configured
    } else {
        args.server
            .iter()
            .filter(|name| configured.contains(name))
            .cloned()
            .collect()
    };
    if servers.is_empty() {
        eprintln!("kelir channel: no channel servers configured (channel = true in config.toml)");
        return 1;
    }
    let mut spools = BTreeMap::new();
    for server in &servers {
        match Spool::open_with_key(&state, server, &args.key) {
            Ok(spool) => {
                spools.insert(server.clone(), spool);
            }
            Err(error) => {
                eprintln!("kelir channel: {error}");
                return 1;
            }
        }
    }
    let (tx, mut rx) =
        tokio::sync::mpsc::unbounded_channel::<crate::features::mcp::rpc::Notification>();
    broker.set_channel_sink(tx);
    let mut herdr = crate::features::herdr::Herdr::detect(false);
    if let Some(writer) = herdr.as_mut() {
        writer.report(crate::features::herdr::State::Idle);
    }
    // Connect each channel server now: capability negotiation is what makes a
    // bridge start sending. Failures are logged, never fatal for other servers.
    let mut unavailable: BTreeSet<String> = BTreeSet::new();
    for server in &servers {
        if let Err(error) = broker.ensure(server).await {
            eprintln!(
                "kelir channel: server `{server}` is unavailable: {}",
                error.message()
            );
            unavailable.insert(server.clone());
        }
    }
    let mut last_retry = Instant::now();
    let shared = Rc::new(Shared {
        common: args.common.clone(),
        broker: broker.clone(),
        dispatcher: std::cell::RefCell::new(Dispatcher::new(cfg.channel.max_active)),
        cfg: cfg.channel.clone(),
        state: state.clone(),
        key: args.key.clone(),
        spools: std::cell::RefCell::new(spools),
        counters: std::cell::RefCell::new(Counters::default()),
        herdr: std::cell::RefCell::new(herdr),
        inflight: std::cell::Cell::new(0),
    });
    let mut limits = RateLimits::new(
        cfg.channel.per_conversation_rpm,
        cfg.channel.global_rpm,
        Duration::from_secs(60),
    );
    let mut answered = 0u32;
    let mut logged_drops: BTreeSet<String> = BTreeSet::new();
    let mut checked = tokio::time::interval(Duration::from_millis(100));
    let status = Status {
        runtime: "channel".into(),
        ..Status::default()
    };
    write_status(&state, &args.key, &status);
    if args.status_once {
        println!("{}", serde_json::to_string(&status).unwrap_or_default());
    }
    loop {
        // A bridge that failed to start (or died) is reconnected every few
        // seconds; a failure is logged once until it comes back.
        if last_retry.elapsed() >= Duration::from_millis(500) {
            last_retry = Instant::now();
            for server in &servers {
                match broker.ensure(server).await {
                    Ok(_) => {
                        unavailable.remove(server);
                    }
                    Err(error) => {
                        if unavailable.insert(server.clone()) {
                            eprintln!(
                                "kelir channel: server `{server}` is unavailable: {}",
                                error.message()
                            );
                        }
                    }
                }
            }
        }
        tokio::select! {
            note = rx.recv() => {
                let Some(note) = note else { break };
                let message = match parse_notification(&note) {
                    Ok(message) => message,
                    Err(Drop::Other) => continue,
                    Err(reason) => {
                        // Once per dropped shape, never the payload: a bridge
                        // can send text containing secrets.
                        if logged_drops.insert(format!("{reason:?}")) {
                            eprintln!("kelir channel: {MALFORMED_NOTE} ({reason:?})");
                        }
                        continue;
                    }
                };
                let stored = {
                    let mut spools = shared.spools.borrow_mut();
                    match spools.get_mut(&message.server) {
                        None => false,
                        Some(spool) => match spool.inbound(message.clone()) {
                            Ok(fresh) => fresh,
                            Err(error) => {
                                eprintln!("kelir channel: spool append: {error}");
                                false
                            }
                        },
                    }
                };
                if !stored {
                    continue;
                }
                // Rate-limited messages stay in the spool and are retried by
                // the replay below, never answered in parallel.
                if limits.allow(&message.conversation) {
                    // A turn is already running for this conversation: steer it with
                    // the message instead of queueing a second turn behind it.
                    let running = shared
                        .dispatcher
                        .borrow()
                        .conversations
                        .get(&message.conversation)
                        .is_some_and(|entry| entry.running);
                    if running && steer_running(&shared, &message).await {
                        continue;
                    }
                    shared.dispatcher.borrow_mut().push(message);
                }
            }
            _ = checked.tick() => {}
            _ = crate::sys::signals::interrupted() => break,
        }
        // Replay unfinished messages, then start what the caps allow.
        let mut pending: Vec<Message> = shared
            .spools
            .borrow()
            .values()
            .flat_map(|spool| spool.replay().iter().cloned())
            .collect();
        pending.sort_by(|a, b| a.id.cmp(&b.id));
        {
            let mut dispatcher = shared.dispatcher.borrow_mut();
            for message in pending {
                let entry = dispatcher
                    .conversations
                    .entry(message.conversation.clone())
                    .or_default();
                if entry.running || entry.queue.contains(&message) {
                    continue;
                }
                if !limits.allow(&message.conversation) {
                    continue;
                }
                entry.queue.push_back(message);
            }
        }
        while !args.max_messages.is_some_and(|max| answered >= max) {
            let Some(message) = shared.dispatcher.borrow_mut().take_next() else {
                break;
            };
            answered += 1;
            shared.inflight.set(shared.inflight.get() + 1);
            let task_shared = shared.clone();
            tokio::task::spawn_local(async move {
                process(message, task_shared.clone()).await;
                task_shared
                    .inflight
                    .set(task_shared.inflight.get().saturating_sub(1));
            });
        }
        if args.max_messages.is_some_and(|max| answered >= max) && shared.inflight.get() == 0 {
            shared.broker.drain().await;
            return 0;
        }
    }
    shared.report(crate::features::herdr::State::Idle);
    0
}
